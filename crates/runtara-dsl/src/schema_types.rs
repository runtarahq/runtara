// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
// DSL Type Definitions - Single Source of Truth
//
// These types define the workflow DSL structure and are used by:
// 1. Runtime - for deserializing workflow JSON
// 2. Compiler - for type-safe access to workflow structure
// 3. build.rs - for auto-generating JSON Schema via schemars
//
// IMPORTANT: Changes to these types automatically update the JSON Schema.
// The schema is generated at build time and served at `GET /api/runtime/specs/dsl`.
//
// NOTE: This file is included by build.rs via include!() macro, so it cannot
// have `use` statements or `//!` doc comments. Imports are provided by the
// including module.
//
// Spelling conventions (DSL 3.6):
// - Field names and output keys are camelCase, and a millisecond field ends
//   in `Ms` (`timeoutMs`, `retryDelayMs`, `durationMs`).
// - Enum values are lowercase, camelCase when they are more than one word
//   (`valueType`, type hints, schema field types, `slidingWindow`).
// - Operators (condition `op`, Switch `matchType`) are SCREAMING_SNAKE_CASE,
//   as in SQL; `stepType` is PascalCase, as type names are.
// Deprecated spellings still read and warn (W093): `timeout`, `retryDelay`,
// `turnTimeout`, the `json` hint and GroupBy's `total_groups`. `memoryTier`
// (S, M, L, XL) also reads lowercase. DSL 4.0 removes the deprecated ones.

/// DSL version - bump when making breaking changes
pub const DSL_VERSION: &str = "3.9.0";

// ============================================================================
// Root Types
// ============================================================================

/// Complete workflow definition
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Workflow {
    /// The execution graph containing all steps
    pub execution_graph: ExecutionGraph,

    /// Memory allocation tier for workflow execution. Not read from this
    /// type: the server takes it from the update request's `memoryTier`
    /// and stores it on the workflow. To be removed in DSL 4.0.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_tier: Option<MemoryTier>,

    /// Enable step-level debug instrumentation. Not read from this type: the
    /// server takes it from the update request's `trackEvents` (stored per
    /// workflow) and `runtara-compile` from `--debug`. To be removed in DSL 4.0.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_events: Option<bool>,

    /// Disable durability for this workflow when `false`. Copied into
    /// `ExecutionGraph.durable` by `parse_workflow` when that is unset; see
    /// there for how nested graphs inherit it. Default: durable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub durable: Option<bool>,
}

/// Memory allocation tier for workflow execution
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum MemoryTier {
    // Written uppercase; lowercase input is accepted too.
    #[serde(alias = "s")]
    S,
    #[serde(alias = "m")]
    M,
    #[serde(alias = "l")]
    L,
    #[default]
    #[serde(alias = "xl")]
    XL,
}

// ============================================================================
// Execution Graph
// ============================================================================

/// Accept an explicit `null` as an absent entry point.
///
/// Newly created workflows are seeded with `"entryPoint": null` until a step is
/// added, and those definitions are persisted, so the runtime has to be able to
/// read them back.
fn deserialize_nullable_entry_point<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

/// The execution graph containing all steps and control flow
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ExecutionGraph {
    /// Human-readable name for the workflow
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// Detailed description of what the workflow does
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// Map of step IDs to step definitions
    #[cfg_attr(feature = "utoipa", schema(no_recursion))]
    pub steps: HashMap<String, Step>,

    /// ID of the entry point step (step with no incoming edges)
    ///
    /// A workflow that has not been authored yet carries no entry point, so an
    /// explicit `null` deserializes to an empty string. That lets a stepless
    /// graph parse and reach validation, which reports the real problem,
    /// instead of failing here with a type error. The field stays required so
    /// the published JSON Schema is unchanged.
    #[serde(deserialize_with = "deserialize_nullable_entry_point")]
    pub entry_point: String,

    /// Ordered list of step transitions defining control flow
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub execution_plan: Vec<ExecutionPlanEdge>,

    /// Variables available as `variables.<name>` during execution. Keys are
    /// variable names, values contain type and value.
    ///
    /// On the workflow's own graph these are defaults that a run's input
    /// `variables` can override. A nested graph (Split/While body, onWait)
    /// sees its parent's variables; its own declarations are added to them,
    /// replacing any with the same name, and the step's `config.variables`
    /// win over both.
    ///
    /// The runtime also binds `_`-prefixed variables of its own, such as
    /// `_instance_id` and, in a Split body, `_index` and `_item`
    /// ([`crate::PUBLIC_RUNTIME_VARIABLES`] lists the ones to read). Those
    /// names are reserved: declaring or overriding one is rejected (E137).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub variables: HashMap<String, Variable>,

    /// Schema defining expected input data structure for this workflow.
    /// Keys are field names, values define the field type and constraints.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub input_schema: HashMap<String, SchemaField>,

    /// Schema defining output data structure for this workflow.
    /// Keys are field names, values define the field type and constraints.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub output_schema: HashMap<String, SchemaField>,

    /// Schema declaring the typed state a run of this workflow exposes.
    /// Keys are state field names, values define the field type, label and
    /// display format. State starts empty and is written by `SetState`
    /// steps, so `required`, `default` and `visibleWhen` have no effect here.
    /// Only the root graph's declaration is used.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub state_schema: HashMap<String, SchemaField>,

    /// Visual annotations for UI (not used in compilation)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<Vec<Note>>,

    /// UI node positions for the visual workflow editor.
    /// This is opaque data managed by the UI - the runtime does not interpret this field.
    /// Typically contains an array of node objects with position coordinates.
    /// Not used in compilation or execution.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nodes: Option<serde_json::Value>,

    /// UI edge positions for the visual workflow editor.
    /// This is opaque data managed by the UI - the runtime does not interpret this field.
    /// Typically contains an array of edge objects connecting nodes.
    /// Not used in compilation or execution.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edges: Option<serde_json::Value>,

    /// Maximum cumulative time (in milliseconds) that rate-limited retries may
    /// durable-sleep before giving up.  Applies to every step of this
    /// workflow, including those in Split/While bodies and onWait; set it on
    /// the workflow's own graph, as a nested graph's value is ignored (W084).
    /// An embedded workflow uses its own setting.
    /// Default: 60 000 (1 minute).  Set higher for workflows that make many
    /// calls through a slow rate limit (e.g. 3 600 000 for 1 hour).
    #[serde(
        default = "default_rate_limit_budget_ms",
        skip_serializing_if = "is_default_rate_limit_budget"
    )]
    pub rate_limit_budget_ms: u64,

    /// Maximum wall-clock time (in seconds) an execution of this workflow may
    /// run before the server stops it. Written by the workflow editor
    /// (validated 1-3600 in the UI) and enforced server-side when scheduling
    /// the execution — the compiler does not interpret this field. Only the
    /// workflow's own graph is read; a nested graph's value is ignored (W084).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_timeout_seconds: Option<u32>,

    /// Durability of this graph's steps. `None` inherits: the workflow's own
    /// graph defaults to durable, and a nested graph (Split/While body, onWait)
    /// takes its parent's setting. An explicit value wins for this graph and
    /// everything nested in it, so a body can opt out with `false` inside a
    /// durable workflow (or opt in under a non-durable one). An embedded
    /// workflow follows its own definition, not the embedding run's.
    /// `parse_workflow` copies `Workflow.durable` here when this is `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable: Option<bool>,

    /// What happens when a run of this workflow starts with a run label that
    /// another of its runs holds. A run holds its label from its start until
    /// it ends, suspended time included. `None` is [`LabelConcurrency::Allow`].
    /// Only the workflow's own graph is read; a nested graph's value is
    /// ignored (W084). Read by the engine from the approved definition when
    /// it starts a run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_concurrency: Option<LabelConcurrency>,

    /// Refuse a start of this workflow that carries no run label. Only the
    /// workflow's own graph is read (W084).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_required: Option<bool>,

    /// Keep each run label's latest run past the retention that deletes
    /// finished runs: the label's current record, with its history up to it,
    /// stays until a newer run of the label takes its place. Only the
    /// workflow's own graph is read (W084).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_latest_per_label: Option<bool>,

    /// Start each run with its run label's latest state: the state the
    /// label's latest run left, copied when the run is admitted, or, for a
    /// run waiting for its label (`labelConcurrency: queue`), when it is
    /// let in. With `queue`, each run of a label carries its predecessor's
    /// state on. Only the workflow's own graph is read (W084).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub carry_state_forward: Option<bool>,
}

/// Read an empty edge label as no label, so `""` and an absent label are the
/// same normal edge everywhere (validation, compile, runtime).
fn deserialize_edge_label<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let label = Option::<String>::deserialize(deserializer)?;
    Ok(label.filter(|label| !label.is_empty()))
}

fn default_rate_limit_budget_ms() -> u64 {
    60_000
}
fn is_default_rate_limit_budget(v: &u64) -> bool {
    *v == 60_000
}

impl Default for ExecutionGraph {
    fn default() -> Self {
        Self {
            name: None,
            description: None,
            steps: HashMap::new(),
            entry_point: String::new(),
            execution_plan: Vec::new(),
            variables: HashMap::new(),
            input_schema: HashMap::new(),
            output_schema: HashMap::new(),
            state_schema: HashMap::new(),
            notes: None,
            nodes: None,
            edges: None,
            rate_limit_budget_ms: default_rate_limit_budget_ms(),
            execution_timeout_seconds: None,
            durable: None,
            label_concurrency: None,
            label_required: None,
            keep_latest_per_label: None,
            carry_state_forward: None,
        }
    }
}

/// An edge in the execution plan defining control flow between steps.
///
/// # Edge Selection Semantics
///
/// When multiple edges originate from the same step with the same label:
///
/// 1. **Conditional edges** (with `condition`): Evaluated in priority order (highest first).
///    The first condition that evaluates to true wins.
///
/// 2. **Default edge** (without `condition`): At most one is allowed per (from_step, label) pair.
///    Only taken if no conditional edge matches.
///
/// 3. **Parallel edges** (without conditions OR labels): Multiple unlabeled, condition-less
///    edges can exist - they execute in parallel (e.g., fan-out patterns).
///
/// 4. **Conditional step exception**: Outgoing edges from a Conditional step must use
///    `true`/`false` labels. The step's own `condition` chooses the branch; edge-level
///    `condition` and `priority` fields are not evaluated for Conditional branches.
///
/// # Validation Rules
///
/// - Multiple conditional edges from the same step with the same label must have unique priorities
/// - At most one default (condition-less) edge per (from_step, label) pair
/// - Conditional step outgoing edges must be unconditioned `true`/`false` branches
/// - If no condition matches and no default exists, the workflow fails (for onError) or continues normally
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ExecutionPlanEdge {
    /// Source step ID
    pub from_step: String,

    /// Target step ID
    pub to_step: String,

    /// Edge label for control flow:
    /// - `"true"`/`"false"` for Conditional step branches
    /// - `"onError"` for error handling transition (step failed after retries)
    /// - `None` or empty for normal sequential flow (an empty label is read
    ///   as no label)
    #[serde(
        default,
        deserialize_with = "deserialize_edge_label",
        skip_serializing_if = "Option::is_none"
    )]
    pub label: Option<String>,

    /// Optional condition expression for conditional transitions.
    ///
    /// Uses the same format as `Conditional` step conditions, supporting
    /// operators like EQ, AND, OR, STARTS_WITH, CONTAINS, etc.
    /// Do not set this on outgoing edges from a `Conditional` step; use the
    /// `Conditional.condition` field plus `true`/`false` edge labels instead.
    ///
    /// Available context for conditions:
    /// - `data.*` - Input data
    /// - `steps.<stepId>.outputs.*` - Previous step outputs
    /// - `variables.*` - Workflow variables
    /// - `steps.__error.*` - Error details (for `onError` edges): code, message, category, severity, attributes
    ///   (alias: `steps.error.*`). The bare `__error.*` root also resolves for
    ///   back-compat, but `steps.__error.*` is canonical and typo-checked.
    ///
    /// Example for onError routing:
    /// ```json
    /// {
    ///   "condition": {
    ///     "type": "operation",
    ///     "op": "EQ",
    ///     "arguments": [
    ///       { "valueType": "reference", "value": "steps.__error.category" },
    ///       { "valueType": "immediate", "value": "transient" }
    ///     ]
    ///   }
    /// }
    /// ```
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(no_recursion))]
    pub condition: Option<ConditionExpression>,

    /// Priority for conditional edge selection (higher = checked first, default = 0).
    ///
    /// When multiple edges with conditions exist for the same (from_step, label) pair:
    /// - Edges are evaluated in descending priority order
    /// - The first condition that evaluates to true wins
    /// - Priorities must be unique among conditional edges from the same step/label
    /// - Edges without conditions (default fallback) are always checked last
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i32>,
}

// ============================================================================
// Step Types
// ============================================================================

/// Union of all step types, discriminated by stepType field
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "stepType")]
pub enum Step {
    /// Exit point - defines workflow outputs
    Finish(FinishStep),

    /// Executes an agent capability
    Agent(AgentStep),

    /// Evaluates conditions and branches
    Conditional(ConditionalStep),

    /// Iterates over an array, executing subgraph for each item
    Split(SplitStep),

    /// Multi-way branch based on value matching
    Switch(SwitchStep),

    /// Executes a nested child workflow
    EmbedWorkflow(EmbedWorkflowStep),

    /// Conditional loop - repeat until condition is false
    While(WhileStep),

    /// Emit custom log/debug events
    Log(LogStep),

    /// Emit a structured error and terminate the workflow
    Error(ErrorStep),

    /// Filter an array using a condition expression
    Filter(FilterStep),

    /// Group array items by a key property
    GroupBy(GroupByStep),

    /// Pause workflow execution for a specified duration (durable)
    Delay(DelayStep),

    /// Wait for an external signal before continuing
    WaitForSignal(WaitForSignalStep),

    /// Park the run until direct child runs finish (durable)
    WaitForInstances(WaitForInstancesStep),

    /// Merge values into the run's queryable state
    SetState(SetStateStep),

    /// Read the run's queryable state
    GetState(GetStateStep),

    /// LLM-driven agent that selects and calls tools in a loop
    AiAgent(AiAgentStep),
}

/// Common fields shared by all step types
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct StepCommon {
    /// Unique step identifier
    pub id: String,

    /// Human-readable step name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Exit point step - defines workflow outputs.
///
/// The Finish step's `inputMapping` IS the workflow's (or, when nested in a
/// Split subgraph, the iteration's) output: each map key becomes a field on
/// the resulting object, and the values reference workflow data via the
/// standard mapping system (`data.*`, `steps.<id>.outputs.*`, `variables.*`).
///
/// There is no `outputMapping` field — Finish only takes `inputMapping`.
///
/// A mapping whose only key is `outputs` returns that value itself, not an
/// object holding it, so `{"outputs": <array>}` returns the array. This is the
/// one way to return a value that is not an object. An `outputSchema` that
/// declares just `outputs` therefore describes the mapping, not the caller's
/// fields, and references into the result are not checked against it.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FinishStep {
    /// Unique step identifier
    pub id: String,

    /// Human-readable step name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// Defines the workflow's final output (or a Split iteration's per-item
    /// result when nested in a Split subgraph). Each map key becomes a field
    /// on the resulting object; values reference workflow data via the
    /// standard mapping system (`data.*`, `steps.<id>.outputs.*`,
    /// `variables.*`). Finish has no `outputMapping` — `inputMapping` *is*
    /// the output.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_mapping: Option<InputMapping>,

    /// When true, execution pauses before this step in debug mode
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakpoint: Option<bool>,
}

/// Executes an agent capability
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentStep {
    /// Unique step identifier
    pub id: String,

    /// Human-readable step name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// Agent name (e.g., "utils", "transform", "http", "mcp")
    pub agent_id: String,

    /// Capability name (e.g., "http-request", "group-by", "http-request")
    pub capability_id: String,

    /// Connection ID for agents requiring authentication.
    ///
    /// A same-tenant literal id, pinned at author time (back-compat). Ignored
    /// when `connection_ref` is set — the ref then supplies the id at runtime.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,

    /// Resolvable connection binding, evaluated against the execution source at
    /// runtime to ONE concrete connection id.
    ///
    /// This is how a step binds to a caller-supplied connection (a `connection`
    /// input, `{"valueType": "reference", "value": "data.crm"}`), rotates
    /// connections (point the ref at a different value), or selects one
    /// dynamically per record (`data.chosenConnectionId`). When set, it takes
    /// precedence over the `connection_id` literal; the resolved value is an
    /// opaque per-tenant connection id (never a secret — the host resolves
    /// credentials by id at outbound-call time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_ref: Option<MappingValue>,

    /// Maps data to agent capability inputs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_mapping: Option<InputMapping>,

    /// Maximum retry attempts (default: 3). Rate-limited failures (an HTTP 429
    /// or a `*_RATE_LIMITED` code) retry within the workflow's
    /// `rateLimitBudgetMs` and may exceed this count; `0` disables all
    /// retries, rate-limited ones included.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,

    /// Base delay between retries in milliseconds (default: 1000)
    #[serde(
        rename = "retryDelayMs",
        alias = "retryDelay",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub retry_delay: Option<u64>,

    /// Cooperative guest deadline in milliseconds, including preparation,
    /// retries and durable suspension. Zero prevents invocation; absence leaves
    /// this step without its own deadline. Enclosing deadlines still apply.
    /// Cleanup can extend beyond the budget; uncooperative code may require
    /// emergency whole-workflow abort. External effects are not rolled back.
    /// A step whose capability suspends must set it above zero (E029): it is
    /// the step's hard deadline, parked time included.
    #[serde(
        rename = "timeoutMs",
        alias = "timeout",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub timeout: Option<u64>,

    /// When true, execution pauses before this step in debug mode
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakpoint: Option<bool>,

    /// Disable durability for this step when `Some(false)`. Skips checkpoint
    /// read/write around the capability call. Ignored when the enclosing
    /// workflow is already non-durable. Defaults to the workflow setting.
    /// A step whose capability suspends must stay durable (E028).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable: Option<bool>,
}

/// Evaluates a condition and branches execution.
///
/// Runtime stores the evaluated boolean as `steps.<id>.outputs.result` for
/// inspection and later mappings. Branch routing still uses executionPlan edges
/// labeled `"true"` and `"false"`; do not route Conditional branches with
/// edge-level conditions.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConditionalStep {
    /// Unique step identifier
    pub id: String,

    /// Human-readable step name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// The condition expression to evaluate
    pub condition: ConditionExpression,

    /// When true, execution pauses before this step in debug mode
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakpoint: Option<bool>,
}

/// Iterates over an array, executing subgraph for each item.
///
/// Each iteration's outer-array entry is whatever the subgraph's reachable
/// `Finish` step returns (via its `inputMapping`). If `output_schema` is
/// non-empty, the per-iteration result is checked for required fields before
/// being collected — extra fields are allowed, missing required fields fail
/// the iteration. Likewise `input_schema` validates each iteration's `data`
/// (the array element) before the subgraph runs.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "SplitStep"))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SplitStep {
    /// Unique step identifier
    pub id: String,

    /// Human-readable step name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// Nested execution graph for each iteration
    #[cfg_attr(feature = "utoipa", schema(no_recursion))]
    pub subgraph: Box<ExecutionGraph>,

    /// Split configuration: array to iterate, parallelism settings, error handling
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<SplitConfig>,

    /// Schema defining the expected shape of each item in the array.
    /// Keys are field names, values define the field type and constraints.
    ///
    /// Validation is permissive: required fields must be present and
    /// type-compatible; extra fields are allowed. A missing required field
    /// causes the iteration to fail (see `SplitConfig.dontStopOnFailed`).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub input_schema: HashMap<String, SchemaField>,

    /// Schema defining the expected output from each iteration.
    /// Keys are field names, values define the field type and constraints.
    ///
    /// Validation is permissive: required fields must be present and
    /// type-compatible in the iteration's result; extra fields are allowed.
    /// The result is whatever the subgraph's reachable Finish step returned.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub output_schema: HashMap<String, SchemaField>,

    /// When true, execution pauses before this step in debug mode
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakpoint: Option<bool>,

    /// Disable durability for this step when `Some(false)`. Skips checkpoint
    /// on the split's final result; iteration subgraph steps remain durable
    /// according to the enclosing workflow setting (step-level flag does not
    /// leak into the subgraph).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable: Option<bool>,
}

/// Multi-way branch based on value matching
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "SwitchStep"))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SwitchStep {
    /// Unique step identifier
    pub id: String,

    /// Human-readable step name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// Switch configuration: value to switch on, cases, and default
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<SwitchConfig>,

    /// When true, execution pauses before this step in debug mode
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakpoint: Option<bool>,
}

/// Executes a nested child workflow
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EmbedWorkflowStep {
    /// Unique step identifier
    pub id: String,

    /// Human-readable step name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// ID of the child workflow to execute
    pub child_workflow_id: String,

    /// Version of child workflow ("latest" or specific version number)
    pub child_version: ChildVersion,

    /// Maps parent data to child workflow inputs
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_mapping: Option<InputMapping>,

    /// Maximum retry attempts (default: 3)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,

    /// Base delay between retries in milliseconds (default: 1000)
    #[serde(
        rename = "retryDelayMs",
        alias = "retryDelay",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub retry_delay: Option<u64>,

    /// Cooperative guest deadline for the inline child, in milliseconds,
    /// including retries and durable suspension. Zero prevents child execution;
    /// absence leaves only enclosing deadlines. Cleanup can extend beyond the
    /// budget, and uncooperative code may require whole-workflow abort.
    #[serde(
        rename = "timeoutMs",
        alias = "timeout",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub timeout: Option<u64>,

    /// When true, execution pauses before this step in debug mode
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakpoint: Option<bool>,

    /// Disable durability for this step when `Some(false)`. Skips checkpoint
    /// on the child workflow's final result at this call site. The child
    /// workflow's internal steps still run according to the enclosing
    /// workflow setting (step-level flag does not leak into the child).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable: Option<bool>,
}

/// Child workflow version specification: `"latest"`, `"current"`, or a
/// version number. The keywords are case-insensitive and a numeric string
/// (`"3"`) is the version number, so every spelling resolves the same way.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(untagged)]
pub enum ChildVersion {
    /// Use latest version
    Latest(String),
    /// Use specific version number
    Specific(i32),
}

impl<'de> Deserialize<'de> for ChildVersion {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Raw {
            Number(i32),
            Text(String),
        }
        Ok(match Raw::deserialize(deserializer)? {
            Raw::Number(version) => ChildVersion::Specific(version),
            Raw::Text(text) => {
                let trimmed = text.trim();
                if let Ok(version) = trimmed.parse::<i32>() {
                    ChildVersion::Specific(version)
                } else if trimmed.eq_ignore_ascii_case("latest")
                    || trimmed.eq_ignore_ascii_case("current")
                {
                    ChildVersion::Latest(trimmed.to_ascii_lowercase())
                } else {
                    // Kept as written; validation reports it (E050).
                    ChildVersion::Latest(text)
                }
            }
        })
    }
}

/// Conditional loop - repeat subgraph until condition is false
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "WhileStep"))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WhileStep {
    /// Unique step identifier
    pub id: String,

    /// Human-readable step name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// The condition expression to evaluate before each iteration.
    /// Loop continues while condition is true.
    pub condition: ConditionExpression,

    /// Nested execution graph to execute on each iteration
    #[cfg_attr(feature = "utoipa", schema(no_recursion))]
    pub subgraph: Box<ExecutionGraph>,

    /// While loop configuration
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<WhileConfig>,

    /// When true, execution pauses before this step in debug mode
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakpoint: Option<bool>,
}

/// Configuration for a While step.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "WhileConfig"))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WhileConfig {
    /// Maximum number of iterations (default: 10).
    /// Prevents infinite loops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_iterations: Option<u32>,

    /// Additional variables to pass to every iteration's subgraph.
    /// Mappings are evaluated against the parent execution scope when the
    /// While step is entered, matching `SplitConfig.variables` semantics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variables: Option<InputMapping>,

    /// Step timeout in milliseconds. If exceeded, step fails. `0` means no
    /// timeout here (unlike an Agent's `timeoutMs`, where 0 fails the step;
    /// W091 flags both).
    #[serde(
        rename = "timeoutMs",
        alias = "timeout",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub timeout: Option<u64>,
}

impl Default for WhileConfig {
    fn default() -> Self {
        Self {
            max_iterations: Some(10),
            variables: None,
            timeout: None,
        }
    }
}

/// Emit custom log/debug events during workflow execution
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "LogStep"))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LogStep {
    /// Unique step identifier
    pub id: String,

    /// Human-readable step name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// Log level
    #[serde(default)]
    pub level: LogLevel,

    /// Log message
    pub message: String,

    /// Additional context data to include in the log event.
    /// Keys are field names, values specify how to obtain the data.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<InputMapping>,

    /// When true, execution pauses before this step in debug mode
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakpoint: Option<bool>,
}

/// Log level for Log steps
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    /// Debug level - verbose diagnostic information
    Debug,
    /// Info level - general informational messages
    #[default]
    Info,
    /// Warn level - warning conditions
    Warn,
    /// Error level - error conditions
    Error,
}

/// Emit a structured error and terminate the workflow.
///
/// The Error step allows workflows to explicitly emit categorized errors
/// with structured metadata. This is the primary mechanism for business
/// logic errors that should be distinguishable from technical errors.
///
/// `message` is a verbatim string — no interpolation is performed. Put
/// dynamic values in `context`, which is a regular input mapping:
///
/// Example:
/// ```json
/// {
///   "stepType": "Error",
///   "id": "credit_limit_error",
///   "category": "permanent",
///   "code": "CREDIT_LIMIT_EXCEEDED",
///   "message": "Order total exceeds credit limit",
///   "context": {
///     "total": { "valueType": "reference", "value": "data.total" },
///     "limit": { "valueType": "reference", "value": "data.limit" }
///   }
/// }
/// ```
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "ErrorStep"))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ErrorStep {
    /// Unique step identifier
    pub id: String,

    /// Human-readable step name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// Error category determines retry behavior:
    /// - "transient": Retry is likely to succeed (network, timeout, rate limit)
    /// - "permanent": Don't retry (validation, not found, authorization, business rules)
    ///
    /// Use `code` and `severity` to distinguish technical vs business errors.
    #[serde(default)]
    pub category: ErrorCategory,

    /// Machine-readable error code (e.g., "CREDIT_LIMIT_EXCEEDED", "INVALID_ACCOUNT")
    pub code: String,

    /// Human-readable error message (static string).
    /// For dynamic data, use the `context` field with mappings.
    pub message: String,

    /// Error severity for logging/alerting:
    /// - "info": Informational (expected errors)
    /// - "warning": Warning (degraded but functional)
    /// - "error": Error (operation failed) - default
    /// - "critical": Critical (system-level failure)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<ErrorSeverity>,

    /// Additional context data to include with the error.
    /// Keys are field names, values specify how to obtain the data.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<InputMapping>,

    /// When true, execution pauses before this step in debug mode
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakpoint: Option<bool>,
}

/// Error category for structured errors.
/// Filter step - filters an array using a condition expression
///
/// The condition is evaluated for each item in the array, with `item.*`
/// references resolving to the current element being evaluated.
///
/// Example:
/// ```json
/// {
///   "stepType": "Filter",
///   "id": "filter-active",
///   "config": {
///     "value": { "valueType": "reference", "value": "steps.get-users.outputs.items" },
///     "condition": {
///       "type": "operation",
///       "op": "EQ",
///       "arguments": [
///         { "valueType": "reference", "value": "item.status" },
///         { "valueType": "immediate", "value": "active" }
///       ]
///     }
///   }
/// }
/// ```
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "FilterStep"))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FilterStep {
    /// Unique step identifier
    pub id: String,

    /// Human-readable step name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// Filter configuration: array to filter and condition
    pub config: FilterConfig,

    /// When true, execution pauses before this step in debug mode
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakpoint: Option<bool>,
}

/// Configuration for a Filter step
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "FilterConfig"))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FilterConfig {
    /// Array to filter (MappingValue resolving to array).
    /// If null or non-array, treated as empty array. (A Split is stricter: it
    /// fails on `null` unless `allowNull` is set.)
    pub value: MappingValue,

    /// Condition expression evaluated for each item.
    /// Within the condition, `item.*` references resolve to the current element.
    #[cfg_attr(feature = "utoipa", schema(no_recursion))]
    pub condition: ConditionExpression,
}

/// GroupBy step - groups array items by a key property
///
/// Groups items in an array based on the value at a specified property path.
/// Returns grouped items as a map, counts per group, and total number of groups.
///
/// Example:
/// ```json
/// {
///   "stepType": "GroupBy",
///   "id": "group-by-status",
///   "config": {
///     "value": { "valueType": "reference", "value": "steps.get-orders.outputs.items" },
///     "key": "status"
///   }
/// }
/// ```
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "GroupByStep"))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GroupByStep {
    /// Unique step identifier
    pub id: String,

    /// Human-readable step name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// GroupBy configuration: array to group and key path
    pub config: GroupByConfig,

    /// When true, execution pauses before this step in debug mode
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakpoint: Option<bool>,
}

/// Configuration for a GroupBy step
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "GroupByConfig"))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GroupByConfig {
    /// Array to group (MappingValue resolving to array).
    /// If null or non-array, treated as empty array. (A Split is stricter: it
    /// fails on `null` unless `allowNull` is set.)
    pub value: MappingValue,

    /// Path, inside each item, of the value to group by (e.g. `"status"`,
    /// `"user.role"`). It is not a workflow reference: `"data.category"`
    /// reads `item.data.category`, not the workflow's `data.category`.
    ///
    /// The group name is the value as text: strings as-is, numbers and
    /// booleans in their JSON spelling, and other values as their JSON. An
    /// item without the key (or with `null` there) goes into the `"_null"`
    /// group.
    pub key: String,

    /// Optional list of expected key values.
    /// These keys are pre-initialized with count=0 and groups=[]
    /// before grouping, ensuring they always exist in output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_keys: Option<Vec<String>>,
}

/// Delay step - pause workflow execution for a specified duration.
///
/// This is a **durable** delay: the run parks with its wake time stored, so
/// it holds no runner while it waits and a crash or restart resumes it at the
/// same deadline rather than restarting the delay. It therefore requires a
/// durable workflow and step (E145).
///
/// Example:
/// ```json
/// {
///   "stepType": "Delay",
///   "id": "wait-for-cooldown",
///   "name": "Wait 5 seconds",
///   "durationMs": { "valueType": "immediate", "value": 5000 }
/// }
/// ```
///
/// Duration can also be dynamic:
/// ```json
/// {
///   "stepType": "Delay",
///   "id": "dynamic-wait",
///   "durationMs": { "valueType": "reference", "value": "data.waitTimeMs" }
/// }
/// ```
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "DelayStep"))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DelayStep {
    /// Unique step identifier
    pub id: String,

    /// Human-readable step name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// Duration to delay in milliseconds.
    /// Can be an immediate value or a reference to data/variables.
    pub duration_ms: MappingValue,

    /// When true, execution pauses before this step in debug mode
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakpoint: Option<bool>,

    /// A Delay parks the run (a durable sleep) instead of holding a runner,
    /// so it requires durability: `Some(false)` here, or a non-durable
    /// workflow or enclosing body, is rejected at save (E145).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable: Option<bool>,
}

/// Wait for an external signal before continuing execution.
///
/// This step pauses workflow execution until an external system sends a signal
/// with the matching signal_id. The signal_id is auto-generated based on the
/// step's position in the workflow (instance_id + workflow context + step_id + loop indices).
///
/// The `on_wait` subgraph executes immediately when the step starts waiting,
/// allowing the workflow to notify external systems of the signal_id they should
/// use to resume execution.
///
/// Example:
/// ```json
/// {
///   "stepType": "WaitForSignal",
///   "id": "approval",
///   "name": "Wait for manager approval",
///   "onWait": {
///     "name": "Notify approver",
///     "entryPoint": "send_notification",
///     "steps": {
///       "send_notification": {
///         "stepType": "Agent",
///         "id": "send_notification",
///         "agentId": "http",
///         "capabilityId": "http-request",
///         "inputMapping": {
///           "url": { "valueType": "immediate", "value": "https://approval-system/request" },
///           "body": {
///             "valueType": "composite",
///             "value": {
///               "signal_id": { "valueType": "reference", "value": "variables._signal_id" },
///               "instance_id": { "valueType": "reference", "value": "variables._instance_id" }
///             }
///           }
///         }
///       },
///       "finish": { "stepType": "Finish", "id": "finish" }
///     },
///     "executionPlan": [{ "fromStep": "send_notification", "toStep": "finish" }]
///   },
///   "timeoutMs": { "valueType": "immediate", "value": 86400000 }
/// }
/// ```
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "WaitForSignalStep"))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WaitForSignalStep {
    /// Unique step identifier
    pub id: String,

    /// Human-readable step name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// Subgraph to execute when starting to wait.
    /// This runs before suspending and is typically used to notify
    /// external systems of the signal_id they should use.
    /// The subgraph has access to `variables._signal_id` and `variables._instance_id`.
    ///
    /// It runs at this step's position, so a step in it that keeps checkpoints
    /// (any step except Finish, Log, Error, Conditional, Switch, Filter and
    /// GroupBy without a breakpoint) needs an id no such step of the graph
    /// around it, or of the other `onWait` graphs there, uses (E152): steps
    /// with one id at one position share their checkpoints.
    ///
    /// **Ignored when this step is used as an AiAgent tool** (reached via a
    /// tool-labelled edge): the tool lowering emits the durable wait but never
    /// runs `onWait` (validation warns with W072).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(no_recursion))]
    pub on_wait: Option<Box<ExecutionGraph>>,

    /// Optional timeout in milliseconds.
    /// If the signal is not received within this duration, the step fails.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<MappingValue>,

    /// Deprecated and ignored (W088): a waiting run resumes as soon as the
    /// signal arrives, so there is no polling to tune. Accepted so stored
    /// definitions keep parsing; to be removed in DSL 4.0.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub poll_interval_ms: Option<u64>,

    /// Schema describing the expected response from the human/external system.
    /// Uses the same flat-map format as workflow `inputSchema`.
    ///
    /// Examples:
    /// - Confirm: `{"approved": {"type": "boolean", "required": true}}`
    /// - Choice: `{"decision": {"type": "string", "required": true, "enum": ["approve", "reject"]}}`
    /// - Text: `{"response": {"type": "string", "required": true}}`
    ///
    /// When used as an AI Agent tool, this schema is exposed to the LLM as tool
    /// parameters and included in debug events so the frontend can render the
    /// appropriate input widget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_schema: Option<HashMap<String, SchemaField>>,

    /// Optional platform action metadata exposed to runtime
    /// action consumers. Correlation and context values are evaluated when the
    /// workflow reaches the wait step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<WaitForSignalActionConfig>,

    /// When true, execution pauses before this step in debug mode
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakpoint: Option<bool>,
}

/// Structured warning rule evaluated against action context facts.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ActionWarningRule {
    pub fact: String,
    pub op: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<serde_json::Value>,
    pub text: String,
}

/// Optional warning banner configuration on a wait-for-signal action.
///
/// Accepts either a runtime `MappingValue` (shown when it evaluates to non-empty
/// text) or a structured rule object (`{ fact, op, value?, text }`).
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(untagged)]
pub enum ActionWarningConfig {
    Mapping(MappingValue),
    Rule(ActionWarningRule),
}

/// Kind of assignee targeted by a wait-for-signal action.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum AssigneeKind {
    Person,
    Team,
}

/// Dynamic assignee resolved from a mapping expression at runtime.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DynamicAssignee {
    pub kind: AssigneeKind,
    pub id: MappingValue,
}

/// Static person assignee on a wait-for-signal action.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PersonAssignee {
    pub person_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Static team assignee on a wait-for-signal action.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TeamAssignee {
    pub team_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_name: Option<String>,
}

/// Static person or team assignee shape (`{ kind: "person", personId, name? }` or `{ kind: "team", teamId, teamName? }`).
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum StaticAssignee {
    Person(PersonAssignee),
    Team(TeamAssignee),
}

/// Assignee configuration on a wait-for-signal action.
///
/// Accepts both dynamic runtime mappings (`{ kind: "person" | "team", id: MappingValue }`)
/// and static assignee objects (`{ kind: "person", personId, name? }` / `{ kind: "team", teamId, teamName? }`).
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(untagged)]
pub enum ActionAssigneeConfig {
    Dynamic(DynamicAssignee),
    Static(StaticAssignee),
}

/// Behavior when `WaitForSignalStep.timeoutMs` elapses without a response.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ActionTimeoutBehavior {
    #[default]
    Fail,
    Remind,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WaitForSignalActionConfig {
    /// Stable action key for filtering open actions, e.g. case_review_decision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,

    /// Platform-level correlation fields carried with the open action,
    /// e.g. {"case_id": {"valueType": "reference", "value": "data.case_id"}}.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub correlation: HashMap<String, MappingValue>,

    /// Optional non-authoritative display/query context.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub context: HashMap<String, MappingValue>,

    /// Optional warning configuration (either a `MappingValue` or a structured rule).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<ActionWarningConfig>,

    /// Optional assignee (person or team; absent means anyone can answer).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<ActionAssigneeConfig>,

    /// Optional timeout behavior (`fail` | `remind`); defaults to `fail` when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_timeout: Option<ActionTimeoutBehavior>,
}

/// Park the run, without holding a runner, until direct child runs of this
/// run finish.
///
/// `mode: all` (the default) settles when every run in `instanceIds` has
/// finished, `any` when the first has. The optional `timeoutMs` is a business
/// deadline: when it passes, the step settles with resolution `deadline` and
/// what finished so far. It never cancels a child and is not an error. The
/// first registration's deadline stands on every replay.
///
/// The output is the settled wait:
/// `{mode, resolution: satisfied | deadline | empty, finished: [{instanceId,
/// status, finishedAtMs, output, outputBytes, outputOmitted, error,
/// errorOmitted}], remaining: [ids], deadlineMs}`. An empty `instanceIds`
/// settles at once with resolution `empty`. Finished runs' outputs are inlined
/// up to 256 KiB each (errors 16 KiB, 3 MiB per wait); larger values are
/// omitted and flagged.
///
/// The workflow must be durable. Targets must be direct children of the run
/// (started by it with control `start`), at most 1000 distinct ones.
///
/// Example:
/// ```json
/// {
///   "stepType": "WaitForInstances",
///   "id": "waitApprovals",
///   "instanceIds": { "valueType": "reference", "value": "steps.startAll.outputs" },
///   "mode": "all",
///   "timeoutMs": { "valueType": "immediate", "value": 86400000 }
/// }
/// ```
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "WaitForInstancesStep"))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WaitForInstancesStep {
    /// Unique step identifier
    pub id: String,

    /// Human-readable step name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// The runs to wait for: an array of instance ids, each a direct child of
    /// this run, at most 1000 distinct ones.
    pub instance_ids: MappingValue,

    /// `all` (default): settle when every run has finished. `any`: settle when
    /// the first has.
    #[serde(default)]
    pub mode: WaitForInstancesMode,

    /// Optional business deadline in milliseconds from the first time the
    /// step runs. When it passes, the step settles with resolution `deadline`;
    /// children keep running.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<MappingValue>,

    /// When true, execution pauses before this step in debug mode
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakpoint: Option<bool>,
}

/// Merge values into the run's state, declared by the workflow's
/// `stateSchema`.
///
/// The merge is shallow: each given field replaces its value, a field set to
/// `null` is cleared and arrays are replaced; fields not given are kept. Every
/// field must be declared in `stateSchema`, and each value must match its
/// declaration. Other workflows read the state with the control agent
/// (`get-state`, or `query` filtered by state) without waking the run.
///
/// A write applies once: a replayed step changes nothing. Only the outer run
/// publishes state. When the workflow runs embedded in another or as a
/// published workflow-agent, and in a non-durable workflow, its state is
/// local: SetState and GetState work the same, but readers never see it. The
/// step's output is the values it wrote, in canonical form.
///
/// Example:
/// ```json
/// {
///   "stepType": "SetState",
///   "id": "markApproved",
///   "values": {
///     "stage": { "valueType": "immediate", "value": "approved" },
///     "decidedAt": { "valueType": "reference", "value": "steps.now.outputs" }
///   }
/// }
/// ```
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "SetStateStep"))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetStateStep {
    /// Unique step identifier
    pub id: String,

    /// Human-readable step name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// The state fields to write, each declared in `stateSchema`. A `null`
    /// value clears the field.
    pub values: InputMapping,

    /// When true, execution pauses before this step in debug mode
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakpoint: Option<bool>,
}

/// Read the run's state as of this point in the run.
///
/// The output is the state object, so its fields are
/// `steps.<id>.outputs.<field>` (a field never written is absent). The read
/// is checkpointed: a replay gets back what the first execution read, so a
/// read-modify-write loop takes the same path. A workflow running embedded,
/// as a published workflow-agent or non-durably reads its local state.
///
/// Example:
/// ```json
/// { "stepType": "GetState", "id": "current" }
/// ```
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "GetStateStep"))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GetStateStep {
    /// Unique step identifier
    pub id: String,

    /// Human-readable step name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// When true, execution pauses before this step in debug mode
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakpoint: Option<bool>,
}

/// LLM-driven agent that selects and calls tools in a loop.
///
/// The AI Agent step uses an LLM to autonomously decide which tools to call.
/// Tools are defined as labeled edges in the execution plan, each pointing to
/// a concrete step (Agent, EmbedWorkflow, WaitForSignal). The LLM picks which
/// tool/branch to execute, collects the result, and loops until it produces a
/// final text response or reaches max_iterations.
///
/// Each tool is shown to the LLM as the edge label (its name), the target
/// step's `name` (its description; else the capability's or child
/// workflow's), and the JSON Schema of its arguments: the target Agent
/// capability's inputs, or the target EmbedWorkflow's child input schema. A
/// `connection` input and what the host fills (`_connection`, `timeout_ms`
/// when the step sets a timeout) are not shown. The LLM's arguments become
/// that input. A WaitForSignal tool takes no arguments.
///
/// A tool step's `inputMapping` holds fixed arguments: evaluated when the
/// tool is called and merged over the LLM's (objects deeply, the mapped value
/// winning), and an input mapped as a whole is not shown to the LLM (W094
/// names them). A tool's required inputs need no mapping, except a
/// connection, which the LLM cannot give.
///
/// Without tool edges, it acts as a simple LLM completion step.
///
/// # Reserved edge labels
///
/// Some outgoing edge labels carry special meaning to the AI Agent step and
/// are NOT exposed as tools to the LLM:
///
/// - `next` — the default continuation edge taken after the LLM finishes.
/// - `memory` — points to a memory-provider Agent step. The codegen emits
///   `load_memory` / `save_memory` calls against that target's `agent_id`,
///   so the Agent step's own `capability_id` is effectively ignored for
///   this edge.
/// - `mcp.<toolset>` — points to an Agent step with `agent_id == "mcp"`
///   carrying an `McpConnection`. The codegen emits two synthetic tools
///   per such edge — `<toolset>_search` and `<toolset>_invoke` — that the
///   LLM uses to dynamically discover and call tools on an external MCP
///   server. Each `<toolset>` suffix must be unique within one AI Agent.
///
/// Example:
/// ```json
/// {
///   "stepType": "AiAgent",
///   "id": "assistant",
///   "name": "Inventory Assistant",
///   "connectionId": "conn-openai",
///   "config": {
///     "systemPrompt": { "valueType": "immediate", "value": "You are an inventory manager" },
///     "userPrompt": { "valueType": "reference", "value": "data.userRequest" },
///     "model": { "valueType": "immediate", "value": "gpt-4o" },
///     "maxIterations": 10,
///     "temperature": { "valueType": "immediate", "value": 0.7 }
///   }
/// }
/// ```
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiAgentStep {
    /// Unique step identifier
    pub id: String,

    /// Human-readable step name
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,

    /// Connection ID for the LLM provider (e.g., OpenAI, Bedrock).
    ///
    /// A same-tenant literal id, pinned at author time (back-compat). Ignored
    /// when `connection_ref` is set — the ref then supplies the id at runtime.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,

    /// Resolvable connection binding, evaluated against the execution source at
    /// runtime to ONE concrete connection id (see `AgentStep::connection_ref`).
    ///
    /// Lets an AI step bind to a caller-supplied `connection` input, rotate LLM
    /// provider connections, or select one dynamically. When set, it takes
    /// precedence over the `connection_id` literal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_ref: Option<MappingValue>,

    /// AI Agent configuration
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<AiAgentConfig>,

    /// When true, execution pauses before this step in debug mode
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakpoint: Option<bool>,

    /// Disable durability for this step when `Some(false)`. Skips the
    /// checkpoints of the tool loop (the latest turn — LLM response plus
    /// dispatched tool results — so a crash never re-runs finished turns,
    /// and the finished step's result, so a replay runs no turn, memory call
    /// or summary again) and the invoke checkpoint on the single-shot path.
    /// Ignored when the enclosing workflow is already non-durable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub durable: Option<bool>,
}

/// Configuration for the AI Agent step.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiAgentConfig {
    /// System prompt / instructions for the LLM
    pub system_prompt: MappingValue,

    /// User message / request to process
    pub user_prompt: MappingValue,

    /// Legacy provider selector. Accepted so stored workflows still parse, but
    /// ignored at runtime and omitted from generated schemas/serialization.
    /// The selected connection's authoritative metadata chooses the AI driver.
    #[serde(default, rename = "provider", skip_serializing)]
    #[cfg_attr(feature = "json-schema", schemars(skip))]
    #[cfg_attr(feature = "utoipa", schema(ignore))]
    pub legacy_provider: Option<Box<MappingValue>>,

    /// LLM model identifier, resolved when the step starts (e.g., "gpt-4o").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<Box<MappingValue>>,

    /// Maximum number of tool-call iterations before stopping (default: 10)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_iterations: Option<u32>,

    /// Temperature for LLM sampling, resolved when the step starts (default: 0.7).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<Box<MappingValue>>,

    /// Maximum tokens per LLM call, resolved when the step starts.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<Box<MappingValue>>,

    /// Maximum retry attempts for the LLM call (default: 0 — no retries).
    ///
    /// Retries are opt-in for AiAgent (unlike Agent steps' default of 3)
    /// because every retry re-bills the model call. Applies to every LLM
    /// call: the single-shot call and each turn of a tool loop, where a
    /// failed turn is retried in place before routing to onError.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,

    /// Base delay between retries in milliseconds (default: 1000).
    #[serde(
        rename = "retryDelayMs",
        alias = "retryDelay",
        skip_serializing_if = "Option::is_none"
    )]
    pub retry_delay: Option<u64>,

    /// Maximum duration of a single LLM "brain" turn, per attempt, in
    /// milliseconds (default: 180000).
    ///
    /// A turn is one iteration of the tool loop (or the single-shot
    /// completion), NOT a graph step — hence its own field alongside
    /// `maxIterations` (which bounds the *number* of turns). Enforced at the
    /// outbound-HTTP layer: the emitter injects it into the LLM invoke and the
    /// server proxy honors it, so it bounds the model call rather than
    /// preempting in-guest compute. Agent tools use their own cooperative
    /// per-step `timeoutMs` budget. A capability's documented transport timeout
    /// input remains separate from that guest deadline.
    #[serde(
        rename = "turnTimeoutMs",
        alias = "turnTimeout",
        skip_serializing_if = "Option::is_none"
    )]
    pub turn_timeout: Option<u64>,

    /// Conversation memory configuration.
    /// Requires a "memory" labeled edge pointing to a memory provider Agent step.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<AiAgentMemory>,

    /// Output schema for structured responses (DSL flat-map format).
    ///
    /// When set, the LLM is instructed to return JSON matching this schema
    /// via the provider's structured output feature (e.g., OpenAI `response_format`,
    /// Bedrock `outputConfig`).
    ///
    /// Uses the same `SchemaField` format as workflow `inputSchema`/`outputSchema`.
    ///
    /// Example:
    /// ```json
    /// {
    ///   "sentiment": { "type": "string", "required": true, "enum": ["positive", "negative", "neutral"] },
    ///   "confidence": { "type": "number", "required": true },
    ///   "reasoning": { "type": "string", "required": false }
    /// }
    /// ```
    ///
    /// The step output `response` will be a parsed JSON object instead of a string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<HashMap<String, SchemaField>>,
}

/// Conversation memory configuration for the AI Agent step.
///
/// Memory allows conversation history to persist across:
/// - Multiple iterations within one execution
/// - Multiple AI Agent steps in the same execution (shared by conversation_id)
/// - Multiple executions (cross-execution memory via an external conversation key)
///
/// The actual storage is delegated to a memory provider agent connected via
/// a "memory" labeled edge. The provider must implement `load_memory` and
/// `save_memory` capabilities.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiAgentMemory {
    /// Identifier for the conversation thread.
    /// Can be a reference (e.g., `data.sessionId`) or an immediate value.
    /// All AI Agent steps sharing the same conversation_id share memory.
    pub conversation_id: MappingValue,

    /// Compaction configuration — controls how old messages are handled
    /// when the conversation grows beyond a threshold.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compaction: Option<CompactionConfig>,
}

/// Controls how conversation memory is compacted when it grows too large.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompactionConfig {
    /// Maximum number of messages before compaction triggers.
    /// Default: 50
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_messages: Option<u32>,

    /// Strategy for compacting old messages.
    /// Default: SlidingWindow
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strategy: Option<CompactionStrategy>,
}

/// Strategy for compacting conversation memory.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum CompactionStrategy {
    /// Summarize older messages via an LLM call and replace them with
    /// a single summary message. Preserves context but costs one extra LLM call.
    Summarize,
    /// Drop the oldest messages beyond max_messages, keeping only the most
    /// recent ones. Simple and free but loses context.
    SlidingWindow,
}

// ============================================================================
// Input Mapping Types
// ============================================================================

/// Maps data from various sources to step inputs.
/// Keys are destination field names, values specify how to obtain the data.
///
/// Example:
/// ```json
/// {
///   "name": { "valueType": "reference", "value": "data.user.name" },
///   "count": { "valueType": "immediate", "value": 5 },
///   "items": { "valueType": "reference", "value": "steps.fetch.outputs.items" }
/// }
/// ```
pub type InputMapping = HashMap<String, MappingValue>;

/// A mapping value specifies how to obtain data for a field.
///
/// Uses explicit `valueType` discriminator:
/// - `reference`: Value is a path to data (e.g., "data.name", "steps.step1.outputs.result")
/// - `immediate`: Value is a literal (string, number, boolean, object, array)
/// - `composite`: Value is a structured object or array with nested MappingValues
/// - `template`: Value is a minijinja template rendered against the execution
///   context (`data`, `variables`, `steps`, ...) into a string
///
/// Example reference: `{ "valueType": "reference", "value": "data.user.name" }`
/// Example immediate: `{ "valueType": "immediate", "value": "Hello World" }`
/// Example composite: `{ "valueType": "composite", "value": { "name": {...}, "id": {...} } }`
/// Example template: `{ "valueType": "template", "value": "Order {{ data.orderId }}" }`
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "valueType", rename_all = "lowercase")]
pub enum MappingValue {
    /// Reference to data at a path (e.g., "data.user.name", "variables.count")
    Reference(ReferenceValue),

    /// Immediate/literal value (string, number, boolean, object, array)
    Immediate(ImmediateValue),

    /// Composite value - structured object or array with nested MappingValues
    #[cfg_attr(feature = "utoipa", schema(no_recursion))]
    Composite(CompositeValue),

    /// Template string rendered with minijinja using the full execution context
    Template(TemplateValue),
}

/// A reference to data at a specific path.
///
/// Paths use dot notation: "data.user.name", "steps.step1.outputs.items", "variables.counter"
///
/// Available root contexts:
/// - `data` - Current iteration data (in Split) or workflow input data
/// - `variables` - Workflow variables (user-defined + built-in)
/// - `steps.<stepId>.outputs` - Outputs from a previous step
/// - `workflow.inputs` - Original workflow inputs
///
/// Built-in variables (available in all steps, including subgraphs):
/// - `variables._workflow_id` - The workflow's id (the same for every execution)
/// - `variables._instance_id` - Execution instance UUID (unique per execution)
/// - `variables._tenant_id` - Tenant identifier
///
/// Example: `{ "valueType": "reference", "value": "data.user.name" }`
/// With type hint: `{ "valueType": "reference", "value": "steps.http.outputs.body.count", "type": "integer" }`
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReferenceValue {
    /// Path to the data using dot notation (e.g., "data.user.name")
    pub value: String,

    /// Expected type hint for the referenced value.
    /// Used when the source type is unknown (e.g., HTTP response body).
    /// If omitted, the value is passed through as-is (typically as JSON).
    ///
    /// The hint must be a known [`ValueType`] — an unrecognized name is rejected
    /// when the workflow is parsed. At runtime an `integer`/`number` hint coerces
    /// the resolved value; a `null` passes through, but a present value that
    /// cannot be parsed as the requested type fails the step rather than
    /// silently becoming `0`. Declare a `default` to supply an explicit fallback
    /// for such values.
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub type_hint: Option<ValueType>,

    /// Default value to use when the reference path is null/absent, when its
    /// shape does not match, or when a `type` hint cannot coerce the resolved
    /// value. This allows graceful handling of optional or malformed fields
    /// while providing an explicit fallback. The default is itself coerced
    /// through the `type` hint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<serde_json::Value>,
}

/// An immediate (literal) value.
///
/// For non-string types (number, boolean, object, array), the type is unambiguous.
/// For strings, this is always treated as a literal string, never as a reference.
///
/// Example: `{ "valueType": "immediate", "value": "Hello World" }`
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImmediateValue {
    /// The literal value (string, number, boolean, object, or array).
    ///
    /// In an Agent or AiAgent `inputMapping`, `{valueType: "reference", ...}`
    /// envelopes nested inside the value are resolved before the call: that
    /// is how a condition held in an immediate (an Object Model query) reads
    /// workflow data. Every other mapping passes the value on literally
    /// (W090 flags a nested reference there).
    pub value: serde_json::Value,
}

/// A composite value that builds structured objects or arrays from nested MappingValues.
///
/// Two forms are supported:
/// - Object: `{ "valueType": "composite", "value": { "field": {...} } }`
/// - Array: `{ "valueType": "composite", "value": [{...}, {...}] }`
///
/// Example object composite:
/// ```json
/// {
///   "valueType": "composite",
///   "value": {
///     "name": {"valueType": "immediate", "value": "John"},
///     "userId": {"valueType": "reference", "value": "data.user.id"}
///   }
/// }
/// ```
///
/// Example array composite:
/// ```json
/// {
///   "valueType": "composite",
///   "value": [
///     {"valueType": "reference", "value": "data.firstItem"},
///     {"valueType": "immediate", "value": "static-value"}
///   ]
/// }
/// ```
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompositeValue {
    /// Either an object (HashMap) or array (Vec) of nested MappingValues.
    #[cfg_attr(feature = "utoipa", schema(no_recursion))]
    pub value: CompositeInner,
}

/// Inner value for CompositeValue - either an object or array of MappingValues.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(untagged)]
pub enum CompositeInner {
    /// Object composite: each field maps to a MappingValue
    #[cfg_attr(feature = "utoipa", schema(no_recursion))]
    Object(HashMap<String, MappingValue>),
    /// Array composite: each element is a MappingValue
    #[cfg_attr(feature = "utoipa", schema(no_recursion))]
    Array(Vec<MappingValue>),
}

/// A template value rendered with minijinja using the full execution context.
///
/// Templates support full minijinja syntax: variable interpolation, filters, conditionals, loops.
///
/// Available context variables (same as reference resolution):
/// - `data.*` — workflow input data
/// - `variables.*` — workflow variables
/// - `steps.<id>.outputs.*` — previous step outputs
/// - `workflow.inputs.*` — original workflow inputs
///
/// Example: `{ "valueType": "template", "value": "Hello {{ data.user.name }}, order {{ steps.fetch.outputs.id }}" }`
/// With filter: `{ "valueType": "template", "value": "{{ data.name | upper }}" }`
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TemplateValue {
    /// Minijinja template string
    pub value: String,
}

/// Type hints for reference values.
/// Used to interpret data from unknown sources (e.g., HTTP responses).
///
/// Note: Type names are aligned with VariableType for consistency:
/// - `integer` for whole numbers
/// - `number` for floating point
/// - `boolean` for true/false
/// - `json` for pass-through JSON (distinct from `object`/`array` in VariableType)
///
/// Coercion policy: `string`/`boolean` are total (any value has a
/// representation), and `json`/`file` pass through untouched. `integer`/`number`
/// are partial — `null` stays `null`, but a present value that cannot be parsed
/// as the requested type fails the step rather than silently coercing to `0`.
/// The reference's `default` (see [`ReferenceValue`]) supplies an explicit
/// fallback for such values.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "ValueType"))]
#[serde(rename_all = "lowercase")]
pub enum ValueType {
    /// String value
    String,
    /// Integer number
    Integer,
    /// Floating point number
    Number,
    /// Boolean value
    Boolean,
    /// JSON object; a JSON string holding an object is parsed
    Object,
    /// JSON array; a JSON string holding an array is parsed
    Array,
    /// Deprecated: passes the value through unchanged, the same as no hint.
    /// Use `object` or `array` (W093); DSL 4.0 removes it.
    Json,
    /// Base64-encoded file data (FileData structure with content, filename, mimeType)
    File,
}

/// Base64-encoded file data structure.
/// Used for file inputs/outputs in workflows and operators.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct FileData {
    /// Base64-encoded file content
    pub content: String,

    /// Original filename (optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,

    /// MIME type, e.g., "text/csv", "application/pdf" (optional)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

// ============================================================================
// Variable Types
// ============================================================================

/// Data types for variables.
/// Matches the operator field types for consistency.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "VariableType"))]
#[serde(rename_all = "lowercase")]
pub enum VariableType {
    /// String value
    String,
    /// Numeric value (floating point)
    Number,
    /// Integer value
    Integer,
    /// Boolean value
    Boolean,
    /// Array of values
    Array,
    /// JSON object
    Object,
    /// Base64-encoded file data (FileData structure)
    File,
    /// A connection id (a string), as a `connection` schema field holds
    Connection,
}

/// Data types for schema fields.
/// Used in input/output schema definitions.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "SchemaFieldType"))]
#[serde(rename_all = "lowercase")]
pub enum SchemaFieldType {
    /// String value
    String,
    /// Integer number
    Integer,
    /// Floating point number
    Number,
    /// Boolean value
    Boolean,
    /// Array of values (use `items` to specify element type)
    Array,
    /// JSON object
    Object,
    /// Base64-encoded file data (FileData structure with content, filename, mimeType)
    File,
    /// A connection binding: the field value is a connection id (an opaque,
    /// per-tenant handle the host resolves to credentials at outbound-call
    /// time — never a secret). Use `integration` to constrain which integration
    /// the bound connection must belong to. This is how a workflow declares the
    /// connections a CALLER must supply — including a workflow compiled as an
    /// agent, whose `connection`-typed inputs ARE its capability's connection
    /// requirements.
    Connection,
}

/// A typed variable definition with its value.
///
/// Variables are static values available during workflow execution
/// via the `variables.*` path in mappings.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Variable {
    /// Variable type
    #[serde(rename = "type")]
    pub var_type: VariableType,

    /// The actual value (must match the declared type)
    pub value: serde_json::Value,

    /// Human-readable description
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Named option with optional effect description for an enum/boolean schema field.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EnumOption {
    /// Raw enum/boolean value matching an entry in `SchemaField.enum_values` (or boolean).
    pub value: serde_json::Value,
    /// Human-readable display label shown on decision/form option cards.
    pub label: String,
    /// Optional description / side-effect hint shown beneath the label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// A field definition for input/output schemas.
///
/// Used to define the structure of workflow inputs and outputs.
/// The field name is the key in the HashMap.
///
/// ## Form rendering extensions
///
/// The optional fields `label`, `placeholder`, `order`, `format`, `min`, `max`,
/// `pattern`, `properties`, `visible_when`, and `nullable` enable clients to
/// render rich forms from WaitForSignal response schemas. All are
/// backward-compatible — existing schemas without these fields continue to
/// work unchanged.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "SchemaField"))]
#[serde(rename_all = "camelCase")]
pub struct SchemaField {
    /// Field type (string, integer, number, boolean, array, object)
    #[serde(rename = "type")]
    pub field_type: SchemaFieldType,

    /// Human-readable description
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// Whether this field is required
    #[serde(default)]
    pub required: bool,

    /// Value used when the field is omitted. Workflow start inputs are filled
    /// from it before the `required` check, so the run sees it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<serde_json::Value>,

    /// Example value for documentation
    #[serde(skip_serializing_if = "Option::is_none")]
    pub example: Option<serde_json::Value>,

    /// For array types, the type of items in the array
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(no_recursion))]
    pub items: Option<Box<SchemaField>>,

    /// Allowed values (enum)
    #[serde(rename = "enum", skip_serializing_if = "Option::is_none")]
    pub enum_values: Option<Vec<serde_json::Value>>,

    /// Optional display labels and descriptions for enum/boolean values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enum_options: Option<Vec<EnumOption>>,

    /// For `type: "connection"` — the integration id the bound connection must
    /// belong to (e.g. `hubspot`, `s3`). Drives the connection-picker filter in
    /// the editor and tenant-ownership + integration validation at bind time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integration: Option<String>,

    // -- Form rendering extensions (all optional, backward-compatible) --
    /// Short display label for form rendering.
    /// Falls back to the humanized field key name if not provided.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,

    /// Placeholder text shown in empty inputs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,

    /// Sort order for rendering fields in forms.
    /// Lower values appear first. Falls back to alphabetical order if not set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<i32>,

    /// Display format hint for the field type.
    ///
    /// For `string` type: `textarea`, `date`, `datetime`, `email`, `url`,
    /// `tel`, `color`, `password`, `markdown`.
    /// For `number` and `integer` types: `currency` (display as a currency
    /// amount).
    /// Unknown formats fall back to the default input for the type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,

    /// Minimum value (for numbers) or minimum length (for strings).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,

    /// Maximum value (for numbers) or maximum length (for strings).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,

    /// Regex validation pattern (for string fields).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,

    /// Sub-fields for `type: "object"`.
    /// Uses the same flat-map format recursively.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(no_recursion))]
    pub properties: Option<HashMap<String, SchemaField>>,

    /// Conditional visibility — show this field only when a sibling field
    /// matches a specific value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visible_when: Option<VisibleWhen>,

    /// Require this field when a sibling field matches the condition.
    /// Enforced on submitted inputs as well as in schema-driven forms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_when: Option<VisibleWhen>,

    /// Whether the field value may be `null`: input validation accepts an
    /// explicit `null` in place of the declared type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nullable: Option<bool>,
}

/// Conditional visibility rule for a schema field.
///
/// When attached to a field, the field is only shown in forms if the
/// referenced sibling field matches the condition. Only single-level
/// comparisons are supported — no complex boolean logic.
///
/// Example:
/// ```json
/// { "field": "approved", "equals": false }
/// ```
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct VisibleWhen {
    /// The sibling field name to check.
    pub field: String,

    /// Show this field when the sibling equals this value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub equals: Option<serde_json::Value>,

    /// Show this field when the sibling does NOT equal this value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_equals: Option<serde_json::Value>,
}

impl VisibleWhen {
    /// Whether the condition holds for the sibling's value, an absent sibling
    /// counting as `null`. Both `equals` and `notEquals` must hold when both
    /// are set; with neither it always holds. Equality is condition equality
    /// ([`crate::condition_eval::values_equal`]), as in a workflow condition,
    /// so `5.0` equals `5`.
    pub fn matches(&self, sibling: Option<&serde_json::Value>) -> bool {
        let sibling = sibling.unwrap_or(&serde_json::Value::Null);
        self.equals
            .as_ref()
            .is_none_or(|expected| crate::condition_eval::values_equal(sibling, expected))
            && self
                .not_equals
                .as_ref()
                .is_none_or(|excluded| !crate::condition_eval::values_equal(sibling, excluded))
    }
}

// ============================================================================
// Condition Types (for Conditional steps)
// ============================================================================

/// Condition expression operators
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ConditionOperator {
    // Logical operators
    And,
    Or,
    Not,

    // Comparison operators
    Gt,
    Gte,
    Lt,
    Lte,
    Eq,
    Ne,

    // String operators
    StartsWith,
    EndsWith,

    // Array operators
    Contains,
    In,
    NotIn,

    // Utility operators
    Length,
    IsDefined,
    IsEmpty,
    IsNotEmpty,

    // Similarity (server-side only; valid inside object-model query conditions)
    SimilarityGte,

    // Full-text search (server-side only; valid on tsvector columns inside
    // object-model query conditions). Maps to `field @@ plainto_tsquery(...)`.
    Match,

    // pgvector distance thresholds (server-side only; valid on `vector(N)`
    // columns inside object-model query conditions). Use these when you
    // want all neighbors within a fixed distance, no Top-K limit. For
    // ranked Top-K, use the `COSINE_DISTANCE` / `L2_DISTANCE` ExprFns in
    // a `score_expression` and `order_by` instead.
    CosineDistanceLte,
    L2DistanceLte,
}

/// A condition expression for conditional branching.
/// Can be either an operation (with operator and arguments) or a simple value check.
///
/// The `type` tag is optional: an object with `op` is an operation, and any
/// other object is a value. A value condition may therefore use `type` for a
/// reference's type hint instead of the tag, which a tagged value can't carry
/// (both are the `type` key). A value with a hint is written without the tag:
///
/// ```json
/// {"condition": {"valueType": "reference", "value": "data.count", "type": "integer"}}
/// ```
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(
    any(feature = "json-schema", feature = "utoipa"),
    serde(tag = "type", rename_all = "lowercase")
)]
pub enum ConditionExpression {
    /// A comparison or logical operation
    Operation(ConditionOperation),

    /// A direct value (reference or immediate) - evaluated as truthy/falsy
    Value(MappingValue),
}

/// Whether a condition object is an operation: it has `op`, or the
/// `"operation"` tag.
fn is_operation_object(object: &serde_json::Map<String, serde_json::Value>) -> bool {
    object.contains_key("op")
        || object.get("type").and_then(serde_json::Value::as_str) == Some("operation")
}

/// Parse a condition object, tagged or not (see [`ConditionExpression`]).
fn condition_from_object(
    mut object: serde_json::Map<String, serde_json::Value>,
) -> Result<ConditionExpression, String> {
    if is_operation_object(&object) {
        match object.remove("type") {
            None => {}
            Some(serde_json::Value::String(tag)) if tag == "operation" => {}
            Some(other) => {
                return Err(format!(
                    "a condition with `op` is an operation, so its `type` must be \"operation\", got {other}"
                ));
            }
        }
        return serde_json::from_value(serde_json::Value::Object(object))
            .map(ConditionExpression::Operation)
            .map_err(|e| e.to_string());
    }
    if object.get("type").and_then(serde_json::Value::as_str) == Some("value") {
        object.remove("type");
    }
    if !object.contains_key("valueType") {
        return Err("a condition needs `op` (an operation) or `valueType` (a value)".to_string());
    }
    serde_json::from_value(serde_json::Value::Object(object))
        .map(ConditionExpression::Value)
        .map_err(|e| e.to_string())
}

impl Serialize for ConditionExpression {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::Error;
        let (tag, body) = match self {
            ConditionExpression::Operation(operation) => (
                Some("operation"),
                serde_json::to_value(operation).map_err(S::Error::custom)?,
            ),
            // A hinted reference keeps its hint in `type`, so it goes untagged.
            ConditionExpression::Value(
                value @ MappingValue::Reference(ReferenceValue {
                    type_hint: Some(_), ..
                }),
            ) => (None, serde_json::to_value(value).map_err(S::Error::custom)?),
            ConditionExpression::Value(value) => (
                Some("value"),
                serde_json::to_value(value).map_err(S::Error::custom)?,
            ),
        };
        let mut object = match body {
            serde_json::Value::Object(object) => object,
            _ => return Err(S::Error::custom("condition must serialize to an object")),
        };
        if let Some(tag) = tag {
            object.insert(
                "type".to_string(),
                serde_json::Value::String(tag.to_string()),
            );
        }
        object.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ConditionExpression {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error;
        match serde_json::Value::deserialize(deserializer)? {
            serde_json::Value::Object(object) => {
                condition_from_object(object).map_err(D::Error::custom)
            }
            other => Err(D::Error::custom(format!(
                "a condition must be an object, got {other}"
            ))),
        }
    }
}

/// An operation in a condition expression
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConditionOperation {
    /// The operator (AND, OR, GT, EQ, STARTS_WITH, etc.)
    pub op: ConditionOperator,

    /// The arguments to the operator (1+ depending on operator).
    /// Each argument can be a nested expression or a value (reference/immediate).
    pub arguments: Vec<ConditionArgument>,
}

/// An argument to a condition operation.
/// Can be a nested expression or a mapping value (reference or immediate).
///
/// Uses untagged serialization to avoid duplicate "type" fields when nesting
/// expressions (since both ConditionExpression and MappingValue use internally-tagged enums).
/// The deserializer distinguishes variants by structure:
/// - Expression: has `op` (the `"operation"` tag is optional), or carries the
///   `"value"` tag
/// - Value: any other object, read as a mapping value (its `type` is a hint)
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(untagged)]
pub enum ConditionArgument {
    /// Nested expression (for AND, OR, NOT, or any operator that takes expressions)
    #[cfg_attr(feature = "utoipa", schema(no_recursion))]
    Expression(Box<ConditionExpression>),

    /// A mapping value - either reference (data path) or immediate (literal)
    Value(MappingValue),
}

impl<'de> Deserialize<'de> for ConditionArgument {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error;
        let raw = serde_json::Value::deserialize(deserializer)?;
        let tagged_value = raw.get("type").and_then(serde_json::Value::as_str) == Some("value");
        match raw {
            serde_json::Value::Object(object) if is_operation_object(&object) || tagged_value => {
                condition_from_object(object)
                    .map(|expression| ConditionArgument::Expression(Box::new(expression)))
                    .map_err(D::Error::custom)
            }
            other => serde_json::from_value(other)
                .map(ConditionArgument::Value)
                .map_err(D::Error::custom),
        }
    }
}

// ============================================================================
// Switch Case Types
// ============================================================================

/// Match type for switch cases.
///
/// The comparison (`GT`, `GTE`, `LT`, `LTE`, `EQ`, `NE`), string, array and
/// emptiness operators of [`ConditionOperator`], plus the Switch-only `BETWEEN`
/// and `RANGE`. The logical operators (`AND`, `OR`, `NOT`), `LENGTH` and the
/// search operators (`MATCH`, `SIMILARITY_GTE`, the distance operators) are not
/// match types: a case compares the switch value with its `match`.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "SwitchMatchType"))]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SwitchMatchType {
    // Comparison operators (same as ConditionOperator)
    /// Greater than
    Gt,
    /// Greater than or equal
    Gte,
    /// Less than
    Lt,
    /// Less than or equal
    Lte,
    /// Equality check
    Eq,
    /// Not equal
    Ne,

    // String operators (same as ConditionOperator)
    /// String starts with prefix
    StartsWith,
    /// String ends with suffix
    EndsWith,

    // Array operators (same as ConditionOperator)
    /// Array contains value
    Contains,
    /// Value in array
    In,
    /// Value not in array
    NotIn,

    // Utility operators (same as ConditionOperator)
    /// Check if value is defined (not null)
    IsDefined,
    /// Check if value is empty
    IsEmpty,
    /// Check if value is not empty
    IsNotEmpty,

    // Compound match types (Switch-specific)
    /// Range check [min, max] - shorthand for GTE min AND LTE max
    Between,
    /// Object with optional {gte, gt, lte, lt} bounds
    Range,
}

/// Configuration for a Switch step.
/// Defines the value to switch on, the cases to match, and the default output.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "SwitchConfig"))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SwitchConfig {
    /// The value to switch on (evaluated at runtime)
    pub value: MappingValue,

    /// Array of cases to match against the value
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cases: Vec<SwitchCase>,

    /// Default output if no case matches. A routing switch then takes the
    /// `default` edge.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<serde_json::Value>,
}

impl SwitchConfig {
    /// Returns true if any case has a `route` field set,
    /// meaning this switch routes to different branches.
    pub fn is_routing(&self) -> bool {
        self.cases.iter().any(|c| c.route.is_some())
    }

    /// Collect all unique route labels from cases (excluding "default").
    pub fn route_labels(&self) -> Vec<&str> {
        let mut labels: Vec<&str> = self
            .cases
            .iter()
            .filter_map(|c| c.route.as_deref())
            .collect();
        labels.sort_unstable();
        labels.dedup();
        labels
    }
}

/// A single case in a Switch step.
/// Defines a match condition and the output to produce if matched.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "SwitchCase"))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SwitchCase {
    /// The type of match to perform
    pub match_type: SwitchMatchType,

    /// The value to match against (interpretation depends on match_type)
    #[serde(rename = "match")]
    pub match_value: serde_json::Value,

    /// The output to produce if this case matches
    pub output: serde_json::Value,

    /// Route label for routing switches. When present, the switch acts as a
    /// branching control flow step. The label corresponds to edge labels in
    /// the execution plan.
    ///
    /// In a routing switch, a matching case without a route outputs its own
    /// `output` and takes the `default` edge (W092 warns). Write
    /// `"route": "default"` to say so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
}

// ============================================================================
// Split Config Types
// ============================================================================

/// Configuration for a Split step.
/// Defines the array to iterate over and execution options.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "SplitConfig"))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SplitConfig {
    /// The array to iterate over
    pub value: MappingValue,

    /// Maximum concurrent iterations (0 = unlimited, capped by the runtime's
    /// per-agent instance pool).
    ///
    /// When > 1 and the Split body is an eligible single-Agent subgraph (no
    /// breakpoints, no split-level retries, not a workflow-agent
    /// child, no operation-scoped (suspending or control) step), iterations
    /// run as CONCURRENT windows: agent calls are launched
    /// as component-model-async subtasks and their I/O overlaps. Ineligible
    /// shapes keep the strictly sequential execution (advisory W073).
    /// Results, error routing, and `dontStopOnFailed` semantics are identical
    /// to sequential execution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallelism: Option<u32>,

    /// Run iterations one at a time. `true` overrides `parallelism` (W087
    /// when both are set); the default already runs sequentially unless
    /// `parallelism` asks for a window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequential: Option<bool>,

    /// Continue execution even if some iterations fail
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dont_stop_on_failed: Option<bool>,

    /// Additional variables to pass to each iteration's subgraph
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variables: Option<InputMapping>,

    /// Maximum retry attempts for the split operation (default: 0 - no retries)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,

    /// Base delay between retries in milliseconds (default: 1000)
    #[serde(
        rename = "retryDelayMs",
        alias = "retryDelay",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub retry_delay: Option<u64>,

    /// Step timeout in milliseconds. If exceeded, step fails. `0` means no
    /// timeout here (unlike an Agent's `timeoutMs`, where 0 fails the step;
    /// W091 flags both).
    #[serde(
        rename = "timeoutMs",
        alias = "timeout",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub timeout: Option<u64>,

    /// Allow null values as input (default: false).
    /// When true, null input is treated as an empty array (zero iterations).
    /// When false, null input raises an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_null: Option<bool>,

    /// Convert single values to a single-element array (default: false).
    /// When true, non-array values are wrapped in an array.
    /// When false, non-array values raise an error.
    /// `null` is not a single value here: it still fails unless `allowNull`
    /// is set (unlike Filter and GroupBy, which read `null` as an empty array).
    /// Use `transform/ensure-array` agent for explicit conversion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub convert_single_value: Option<bool>,

    /// Batch size for grouping array elements into sub-arrays before iteration.
    ///
    /// When 0 or unset (the default), the array is split element-by-element —
    /// `[1,2,3,4,5]` yields five iterations with items `1, 2, 3, 4, 5`.
    ///
    /// When > 0, elements are grouped into chunks of `batch_size` (last chunk
    /// may be shorter). For example with `batch_size: 2`, `[1,2,3,4,5]` yields
    /// three iterations with items `[1,2]`, `[3,4]`, `[5]`. Each iteration's
    /// subgraph receives an array value instead of an individual element.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_size: Option<u32>,
}

#[cfg(test)]
mod connection_field_tests {
    use super::*;

    #[test]
    fn connection_field_parses_with_integration() {
        let field: SchemaField = serde_json::from_str(
            r#"{ "type": "connection", "integration": "hubspot", "required": true }"#,
        )
        .expect("connection field parses");
        assert!(matches!(field.field_type, SchemaFieldType::Connection));
        assert_eq!(field.integration.as_deref(), Some("hubspot"));
        assert!(field.required);
    }

    #[test]
    fn connection_field_round_trips_and_type_name_is_connection() {
        let field = SchemaField {
            field_type: SchemaFieldType::Connection,
            integration: Some("s3".to_string()),
            required: true,
            description: None,
            default: None,
            example: None,
            items: None,
            enum_values: None,
            enum_options: None,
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
        };
        let json = serde_json::to_value(&field).expect("serializes");
        assert_eq!(json["type"], "connection");
        assert_eq!(json["integration"], "s3");
        assert_eq!(SchemaFieldType::Connection.as_str(), "connection");
        // A non-connection field omits `integration`.
        assert!(
            serde_json::to_value(SchemaField {
                field_type: SchemaFieldType::String,
                integration: None,
                required: false,
                description: None,
                default: None,
                example: None,
                items: None,
                enum_values: None,
                enum_options: None,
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
            })
            .expect("serializes")
            .get("integration")
            .is_none()
        );
    }

    #[test]
    fn schema_field_enum_options_round_trips_and_omits_when_none() {
        let with_options: SchemaField = serde_json::from_value(serde_json::json!({
            "type": "string",
            "required": true,
            "enum": ["approve", "reject"],
            "enumOptions": [
                { "value": "approve", "label": "Approve", "description": "Pays the invoice" },
                { "value": "reject", "label": "Reject" }
            ]
        }))
        .expect("enumOptions parses");
        let opts = with_options.enum_options.as_ref().expect("enumOptions set");
        assert_eq!(opts.len(), 2);
        assert_eq!(opts[0].label, "Approve");
        assert_eq!(opts[0].description.as_deref(), Some("Pays the invoice"));
        assert_eq!(opts[1].description, None);

        let serialized = serde_json::to_value(&with_options).unwrap();
        assert_eq!(serialized["enumOptions"][0]["label"], "Approve");
        assert!(serialized["enumOptions"][1].get("description").is_none());

        let without_options: SchemaField =
            serde_json::from_value(serde_json::json!({ "type": "boolean" })).unwrap();
        assert!(without_options.enum_options.is_none());
        let serialized_min = serde_json::to_value(&without_options).unwrap();
        assert!(serialized_min.get("enumOptions").is_none());
    }

    #[test]
    fn wait_for_signal_action_config_parses_warning_assignee_and_on_timeout() {
        // Backward compatibility: existing minimal config still parses.
        let minimal: WaitForSignalActionConfig = serde_json::from_value(serde_json::json!({
            "key": "review",
            "correlation": {},
            "context": {}
        }))
        .expect("minimal action parses");
        assert!(minimal.warning.is_none());
        assert!(minimal.assignee.is_none());
        assert!(minimal.on_timeout.is_none());

        // MappingValue warning + dynamic person assignee + onTimeout=remind
        let dynamic: WaitForSignalActionConfig = serde_json::from_value(serde_json::json!({
            "key": "review",
            "warning": { "valueType": "template", "value": "Over {{ data.limit }}" },
            "assignee": {
                "kind": "person",
                "id": { "valueType": "reference", "value": "data.ownerId" }
            },
            "onTimeout": "remind"
        }))
        .expect("dynamic warning and assignee parse");
        assert!(matches!(
            dynamic.warning,
            Some(ActionWarningConfig::Mapping(_))
        ));
        assert!(matches!(
            dynamic.assignee,
            Some(ActionAssigneeConfig::Dynamic(DynamicAssignee {
                kind: AssigneeKind::Person,
                ..
            }))
        ));
        assert_eq!(dynamic.on_timeout, Some(ActionTimeoutBehavior::Remind));

        // Structured warning rule + static team assignee + onTimeout=fail
        let static_cfg: WaitForSignalActionConfig = serde_json::from_value(serde_json::json!({
            "warning": {
                "fact": "amount",
                "op": "gt",
                "value": 1000,
                "text": "High value order"
            },
            "assignee": {
                "kind": "team",
                "teamId": "team_finance",
                "teamName": "Finance"
            },
            "onTimeout": "fail"
        }))
        .expect("rule warning and static team assignee parse");
        assert!(matches!(
            static_cfg.warning,
            Some(ActionWarningConfig::Rule(_))
        ));
        assert!(matches!(
            static_cfg.assignee,
            Some(ActionAssigneeConfig::Static(StaticAssignee::Team(_)))
        ));
        assert_eq!(static_cfg.on_timeout, Some(ActionTimeoutBehavior::Fail));

        // Null values deserialize to None.
        let nulls: WaitForSignalActionConfig = serde_json::from_value(serde_json::json!({
            "warning": null,
            "assignee": null,
            "onTimeout": null
        }))
        .expect("null fields parse");
        assert!(nulls.warning.is_none());
        assert!(nulls.assignee.is_none());
        assert!(nulls.on_timeout.is_none());

        // Unknown fields remain rejected on config and nested structs.
        assert!(
            serde_json::from_value::<WaitForSignalActionConfig>(serde_json::json!({
                "unknown": true
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<WaitForSignalActionConfig>(serde_json::json!({
                "warning": { "fact": "a", "op": "gt", "text": "x", "extra": 1 }
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<WaitForSignalActionConfig>(serde_json::json!({
                "assignee": { "kind": "person", "personId": "u1", "extra": 1 }
            }))
            .is_err()
        );
    }
}

#[cfg(test)]
mod connection_ref_tests {
    use super::*;

    #[test]
    fn agent_step_parses_connection_ref_reference() {
        let step: AgentStep = serde_json::from_str(
            r#"{
                "id": "call-crm",
                "agentId": "hubspot",
                "capabilityId": "create-contact",
                "connectionRef": { "valueType": "reference", "value": "data.crm" }
            }"#,
        )
        .expect("agent step with connectionRef parses");
        assert!(step.connection_id.is_none());
        match step.connection_ref {
            Some(MappingValue::Reference(ref r)) => assert_eq!(r.value, "data.crm"),
            other => panic!("expected a reference connectionRef, got {other:?}"),
        }
    }

    #[test]
    fn connection_ref_absent_by_default_and_omitted_when_none() {
        // Back-compat: an existing step with only a literal connection_id and no
        // connectionRef parses, and re-serializes without a connectionRef key.
        let step: AgentStep = serde_json::from_str(
            r#"{
                "id": "call-crm",
                "agentId": "hubspot",
                "capabilityId": "create-contact",
                "connectionId": "conn-123"
            }"#,
        )
        .expect("literal-only agent step parses");
        assert_eq!(step.connection_id.as_deref(), Some("conn-123"));
        assert!(step.connection_ref.is_none());
        let json = serde_json::to_value(&step).expect("serializes");
        assert!(json.get("connectionRef").is_none());
        assert_eq!(json["connectionId"], "conn-123");
    }

    #[test]
    fn ai_agent_step_round_trips_connection_ref() {
        let step: AiAgentStep = serde_json::from_str(
            r#"{
                "id": "assist",
                "connectionRef": { "valueType": "reference", "value": "data.llm" }
            }"#,
        )
        .expect("ai-agent step with connectionRef parses");
        let json = serde_json::to_value(&step).expect("serializes");
        assert_eq!(json["connectionRef"]["valueType"], "reference");
        assert_eq!(json["connectionRef"]["value"], "data.llm");
    }
}

#[cfg(test)]
mod ai_agent_dynamic_config_tests {
    use super::*;

    fn base_config() -> serde_json::Value {
        serde_json::json!({
            "systemPrompt": {"valueType": "immediate", "value": "You are helpful"},
            "userPrompt": {"valueType": "reference", "value": "data.prompt"},
            "provider": {"valueType": "reference", "value": "steps.route.outputs.provider", "type": "string"},
            "model": {"valueType": "reference", "value": "steps.route.outputs.model", "type": "string"},
            "temperature": {"valueType": "reference", "value": "steps.route.outputs.temperature", "type": "number"},
            "maxTokens": {"valueType": "reference", "value": "steps.route.outputs.maxTokens", "type": "integer"}
        })
    }

    #[test]
    fn ai_agent_runtime_parameters_are_mapping_values() {
        let config: AiAgentConfig =
            serde_json::from_value(base_config()).expect("dynamic config parses");
        let json = serde_json::to_value(config).expect("dynamic config serializes");

        for field in ["model", "temperature", "maxTokens"] {
            assert_eq!(json[field]["valueType"], "reference", "{field}");
        }
        assert!(json.get("provider").is_none());
        assert_eq!(json["temperature"]["type"], "number");
        assert_eq!(json["maxTokens"]["type"], "integer");
    }

    #[test]
    fn ai_agent_runtime_parameters_reject_legacy_literals() {
        let mut config = base_config();
        config["model"] = serde_json::json!("gpt-4o");
        config["temperature"] = serde_json::json!(0.7);
        config["maxTokens"] = serde_json::json!(2048);

        let error = serde_json::from_value::<AiAgentConfig>(config)
            .expect_err("literal runtime parameters are intentionally unsupported");
        assert!(
            error.to_string().contains("MappingValue")
                || error.to_string().contains("internally tagged"),
            "{error}"
        );
    }

    #[test]
    fn ai_agent_legacy_provider_is_accepted_but_not_serialized() {
        let config: AiAgentConfig =
            serde_json::from_value(base_config()).expect("legacy provider parses");
        assert!(config.legacy_provider.is_some());
        let json = serde_json::to_value(config).expect("config serializes");
        assert!(json.get("provider").is_none());
    }
}

#[cfg(test)]
mod note_metadata_tests {
    use super::*;

    #[test]
    fn anchor_step_id_round_trips_in_camel_case() {
        let note: Note = serde_json::from_value(serde_json::json!({
            "id": "n1",
            "text": "Why we retry",
            "position": { "x": 24.0, "y": -96.0 },
            "metadata": { "width": 240.0, "height": 120.0, "anchorStepId": "fetch" }
        }))
        .unwrap();
        assert_eq!(
            note.metadata.as_ref().unwrap().anchor_step_id.as_deref(),
            Some("fetch")
        );
        let back = serde_json::to_value(&note).unwrap();
        assert_eq!(back["metadata"]["anchorStepId"], "fetch");
    }

    #[test]
    fn notes_without_an_anchor_still_load_and_omit_it() {
        let note: Note = serde_json::from_value(serde_json::json!({
            "id": "n1",
            "metadata": { "width": 240.0 }
        }))
        .unwrap();
        assert!(note.metadata.as_ref().unwrap().anchor_step_id.is_none());
        let back = serde_json::to_value(&note).unwrap();
        assert!(back["metadata"].get("anchorStepId").is_none());
    }
}

#[cfg(test)]
mod edge_label_tests {
    use super::ExecutionPlanEdge;

    #[test]
    fn an_empty_edge_label_is_no_label() {
        let edge: ExecutionPlanEdge = serde_json::from_value(
            serde_json::json!({"fromStep": "a", "toStep": "b", "label": ""}),
        )
        .unwrap();
        assert_eq!(edge.label, None);
        let edge: ExecutionPlanEdge = serde_json::from_value(
            serde_json::json!({"fromStep": "a", "toStep": "b", "label": "onError"}),
        )
        .unwrap();
        assert_eq!(edge.label.as_deref(), Some("onError"));
    }
}

#[cfg(test)]
mod child_version_tests {
    use super::ChildVersion;

    fn parse(value: serde_json::Value) -> ChildVersion {
        serde_json::from_value(value).expect("child version parses")
    }

    #[test]
    fn every_spelling_of_a_child_version_resolves_the_same_way() {
        assert!(matches!(
            parse(serde_json::json!(3)),
            ChildVersion::Specific(3)
        ));
        assert!(matches!(
            parse(serde_json::json!("3")),
            ChildVersion::Specific(3)
        ));
        assert!(
            matches!(parse(serde_json::json!("LATEST")), ChildVersion::Latest(v) if v == "latest")
        );
        assert!(
            matches!(parse(serde_json::json!(" Current ")), ChildVersion::Latest(v) if v == "current")
        );
        assert!(
            matches!(parse(serde_json::json!("newest")), ChildVersion::Latest(v) if v == "newest")
        );
    }
}

#[cfg(test)]
mod condition_tag_tests {
    use super::*;
    use serde_json::json;

    fn parse(value: serde_json::Value) -> Result<ConditionExpression, String> {
        serde_json::from_value(value).map_err(|e| e.to_string())
    }

    #[test]
    fn a_value_condition_can_carry_a_type_hint() {
        let condition = parse(json!({
            "valueType": "reference", "value": "data.count", "type": "integer"
        }))
        .unwrap();
        let ConditionExpression::Value(MappingValue::Reference(reference)) = &condition else {
            panic!("expected a reference value, got {condition:?}");
        };
        assert_eq!(reference.type_hint, Some(ValueType::Integer));
        // The hint survives a round trip, untagged.
        let written = serde_json::to_value(&condition).unwrap();
        assert_eq!(
            written,
            json!({"valueType": "reference", "value": "data.count", "type": "integer"})
        );
        assert!(matches!(
            parse(written).unwrap(),
            ConditionExpression::Value(MappingValue::Reference(ReferenceValue {
                type_hint: Some(ValueType::Integer),
                ..
            }))
        ));
    }

    #[test]
    fn the_tag_is_optional_and_still_written() {
        for (input, tag) in [
            (
                json!({"op": "IS_DEFINED", "arguments": [{"valueType": "reference", "value": "data.x"}]}),
                "operation",
            ),
            (
                json!({"type": "operation", "op": "IS_DEFINED", "arguments": [{"valueType": "reference", "value": "data.x"}]}),
                "operation",
            ),
            (json!({"valueType": "immediate", "value": true}), "value"),
            (
                json!({"type": "value", "valueType": "immediate", "value": true}),
                "value",
            ),
        ] {
            let condition = parse(input.clone()).unwrap_or_else(|e| panic!("{input}: {e}"));
            assert_eq!(
                serde_json::to_value(&condition).unwrap()["type"],
                tag,
                "{input}"
            );
        }
    }

    #[test]
    fn a_nested_operation_needs_no_tag() {
        let condition = parse(json!({
            "op": "AND",
            "arguments": [
                {"op": "GT", "arguments": [
                    {"valueType": "reference", "value": "data.n", "type": "integer"},
                    {"valueType": "immediate", "value": 1}
                ]},
                {"type": "value", "valueType": "immediate", "value": true}
            ]
        }))
        .unwrap();
        let ConditionExpression::Operation(and) = condition else {
            panic!("expected an operation");
        };
        let ConditionArgument::Expression(inner) = &and.arguments[0] else {
            panic!("expected a nested expression");
        };
        let ConditionExpression::Operation(gt) = inner.as_ref() else {
            panic!("expected a nested operation");
        };
        assert!(matches!(
            &gt.arguments[0],
            ConditionArgument::Value(MappingValue::Reference(ReferenceValue {
                type_hint: Some(ValueType::Integer),
                ..
            }))
        ));
        assert!(matches!(
            &and.arguments[1],
            ConditionArgument::Expression(value) if matches!(value.as_ref(), ConditionExpression::Value(_))
        ));
    }

    #[test]
    fn malformed_conditions_say_what_is_missing() {
        let error = parse(json!({"value": "data.x"})).unwrap_err();
        assert!(
            error.contains("`op` (an operation) or `valueType`"),
            "{error}"
        );
        let error = parse(json!({"op": "EQ", "type": "value", "arguments": []})).unwrap_err();
        assert!(
            error.contains("its `type` must be \"operation\""),
            "{error}"
        );
        let error = parse(json!({"op": "NOPE", "arguments": []})).unwrap_err();
        assert!(error.contains("NOPE"), "{error}");
        let error = parse(json!(true)).unwrap_err();
        assert!(error.contains("must be an object"), "{error}");
    }
}

#[cfg(test)]
mod switch_match_type_tests {
    use super::*;

    /// The match types are the comparison operators plus BETWEEN and RANGE,
    /// not every ConditionOperator (D).
    #[test]
    fn logical_and_length_operators_are_not_match_types() {
        for op in ["AND", "LENGTH", "MATCH"] {
            let error = serde_json::from_value::<SwitchMatchType>(serde_json::json!(op))
                .unwrap_err()
                .to_string();
            assert!(error.contains("BETWEEN"), "{op}: {error}");
        }
        for op in ["EQ", "STARTS_WITH", "IS_NOT_EMPTY", "BETWEEN", "RANGE"] {
            serde_json::from_value::<SwitchMatchType>(serde_json::json!(op)).unwrap();
        }
    }
}

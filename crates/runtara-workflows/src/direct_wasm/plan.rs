// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Direct core run-plan model and construction used by the Wasm emitter.
//!
//! Turns the flat manifest into the `DirectRunPlan` — a structured, tree-shaped
//! execution model (one variant per lowerable concern) that captures what runs in
//! what order. A tree, not an arbitrary CFG, because core Wasm offers only
//! structured control flow (`block`/`loop`/`if`/`br`): every diamond must
//! re-converge at exactly one point. Branching steps (Conditional / routing Switch
//! / conditioned edges) lower to if/else carrying per-branch sub-plans plus a
//! single `merge_plan` — the shared continuation, emitted once rather than
//! duplicated into every branch (which would be exponential); each branch recurses
//! with the merge as its stop point and reaches it as a `Join` no-op.
//! Unconditional fan-out is topologically linearised (Kahn's algorithm) into one
//! sequential chain per *region* — the unconditional DAG rooted at the graph entry,
//! a branch target, a merge continuation, or an onError handler — so every step
//! runs exactly once, after all of its predecessors, even when branches cross-link
//! (a shape per-fan-out merge recursion cannot represent without duplicating or
//! dropping steps). `direct_find_merge_point` locates where exclusive branches
//! re-converge. `Split`/`While`/`WaitForSignal`/`EmbedWorkflow` get dedicated
//! lowerings, and `DirectFailureTarget`/`DirectHandledTarget` track how many
//! enclosing Wasm blocks a failure must `Br` out through. The traversal
//! deliberately mirrors the generated compiler so both accept the same graphs and
//! execute them identically (A/B parity).

use super::manifest::{
    DirectSplitManifest, DirectStateMode, DirectStepManifest, DirectWorkflowManifest,
};

#[derive(Debug, Clone)]
pub(super) enum DirectRunPlan {
    Finish {
        step_id: String,
        mapping_id: u32,
        breakpoint: bool,
    },
    /// Evaluate a manifest mapping (e.g. a `PureExprIr` branch result) and
    /// record it under `steps.<step_id>`, then continue into `next_plan`.
    BindExpr {
        step_id: String,
        mapping_id: u32,
        breakpoint: bool,
        next_plan: Box<DirectRunPlan>,
    },
    Split {
        step_id: String,
        split_id: u32,
        durable: bool,
        breakpoint: bool,
        max_retries: u32,
        retry_delay_ms: u64,
        dont_stop_on_failed: bool,
        /// Requested concurrency window from the Split's `parallelism` config
        /// (None / Some(0|1) = sequential). Whether the window actually runs
        /// concurrently is decided at emission time by the eligibility rules
        /// in `split.rs` (Phase 3); ineligible
        /// bodies degrade to the sequential lowering.
        parallel_window: Option<u32>,
        nested_plan: Box<DirectRunPlan>,
        next_plan: Box<DirectRunPlan>,
        error_plan: Option<DirectErrorRoutePlan>,
        timeout_ms: Option<u64>,
    },
    While {
        step_id: String,
        while_id: u32,
        /// Whether the loop checkpoints its result: its graph is durable.
        durable: bool,
        breakpoint: bool,
        nested_plan: Box<DirectRunPlan>,
        next_plan: Box<DirectRunPlan>,
        error_plan: Option<DirectErrorRoutePlan>,
        timeout_ms: Option<u64>,
    },
    EmbedWorkflow {
        step_id: String,
        input_mapping_id: u32,
        durable: bool,
        breakpoint: bool,
        max_retries: u32,
        retry_delay_ms: u64,
        timeout_ms: Option<u64>,
        child_plan: Box<DirectRunPlan>,
        next_plan: Box<DirectRunPlan>,
        error_plan: Option<DirectErrorRoutePlan>,
    },
    Delay {
        step_id: String,
        delay_id: u32,
        durable: bool,
        breakpoint: bool,
        next_plan: Box<DirectRunPlan>,
    },
    WaitForSignal {
        step_id: String,
        breakpoint: bool,
        on_wait_plan: Option<Box<DirectRunPlan>>,
        next_plan: Box<DirectRunPlan>,
        /// Timeout-expiry routing (GAP-14): when the wait deadline passes, the
        /// WAIT_TIMEOUT error dispatches here instead of failing the workflow.
        error_plan: Option<DirectErrorRoutePlan>,
    },
    /// Park on a durable wait for direct child runs; the settled wait is the
    /// step's output. Always operation-scoped and suspending.
    WaitForInstances {
        step_id: String,
        breakpoint: bool,
        next_plan: Box<DirectRunPlan>,
        /// A failed registration or read (not a deadline, which settles the
        /// wait) dispatches here instead of failing the workflow.
        error_plan: Option<DirectErrorRoutePlan>,
    },
    Log {
        step_id: String,
        log_id: u32,
        breakpoint: bool,
        next_plan: Box<DirectRunPlan>,
    },
    /// Merge values into the run's state: published through the host, or
    /// local to the invocation (see [`DirectStateMode`]).
    SetState {
        step_id: String,
        breakpoint: bool,
        mode: DirectStateMode,
        next_plan: Box<DirectRunPlan>,
        /// A value that does not match `stateSchema`, or a refused write,
        /// dispatches here instead of failing the workflow.
        error_plan: Option<DirectErrorRoutePlan>,
    },
    /// `wf/now` / `wf/rand*`: record a value that differs between
    /// evaluations (the persistence clock's epoch ms, or 128 random bits as
    /// a 32-hex-digit string) once, checkpointed wherever the run can replay,
    /// and store it as the step's outputs.
    Journal {
        step_id: String,
        /// Random bits (`true`) or the clock.
        random: bool,
        checkpoint: bool,
        breakpoint: bool,
        next_plan: Box<DirectRunPlan>,
    },
    /// Read the run's state; checkpointed wherever the run can replay.
    GetState {
        step_id: String,
        breakpoint: bool,
        mode: DirectStateMode,
        next_plan: Box<DirectRunPlan>,
        error_plan: Option<DirectErrorRoutePlan>,
    },
    Agent {
        step_id: String,
        agent_id: u32,
        agent_component_id: String,
        input_mapping_id: u32,
        durable_checkpoint: bool,
        breakpoint: bool,
        /// Operation-scoped (suspending or control) call: never launched in a
        /// parallel window (see [`plan_contains_operation_scoped`]).
        operation_scoped: bool,
        max_retries: u32,
        retry_delay_ms: u64,
        rate_limit_budget_ms: u64,
        next_plan: Box<DirectRunPlan>,
        error_plan: Option<DirectErrorRoutePlan>,
    },
    /// Single-shot AiAgent: lowered as an invoke of the `ai_tools`
    /// `chat-completion` capability, with the output transformed into the
    /// `{response, iterations, toolCalls}` envelope via `ai-agent-output`.
    AiAgent {
        step_id: String,
        agent_id: u32,
        agent_component_id: String,
        input_mapping_id: u32,
        durable_checkpoint: bool,
        breakpoint: bool,
        /// Opt-in LLM-call retries (DSL default 0 — retries re-bill the
        /// model call, unlike Agent steps' default of 3).
        max_retries: u32,
        retry_delay_ms: u64,
        /// The workflow's rate-limit wait budget, as for Agent steps.
        rate_limit_budget_ms: u64,
        next_plan: Box<DirectRunPlan>,
        error_plan: Option<DirectErrorRoutePlan>,
    },
    /// AiAgent with a tool loop: drive the `ai_tools` `chat-turn` capability,
    /// dispatching the returned tool calls back through the tool agent until the
    /// turn reports `complete`.
    AiAgentLoop {
        step_id: String,
        agent_id: u32,
        agent_component_id: String,
        input_mapping_id: u32,
        /// Per-turn durable checkpoints: each completed turn (LLM response +
        /// dispatched tool results + tool-call counter) is snapshotted under
        /// `{step}.turn.{n}` so a crash never re-runs (and re-bills) finished
        /// turns. Honors AiAgentStep.durable / the workflow durable flag.
        durable_checkpoint: bool,
        breakpoint: bool,
        max_iterations: u32,
        /// Tools in the same order as the advertised `tools` (so the capability's
        /// resolved tool index selects the right entry). Dispatched by index.
        tools: Vec<DirectAiToolPlan>,
        /// Conversation memory: load history before the loop, save it after.
        memory: Option<DirectAiMemoryPlan>,
        /// Per-turn LLM-call retries, with the same opt-in default and
        /// budget as the single-shot path.
        max_retries: u32,
        retry_delay_ms: u64,
        rate_limit_budget_ms: u64,
        next_plan: Box<DirectRunPlan>,
        /// Loop-level failure routing (GAP-05): chat-turn (provider) and
        /// memory load/save failures dispatch here. Individual TOOL failures
        /// never route — they feed back to the LLM as the tool result.
        error_plan: Option<DirectErrorRoutePlan>,
    },
    Error {
        step_id: String,
        error_id: u32,
        breakpoint: bool,
        /// Where the error goes inside a `wf/try`: its handler, as for a failed agent.
        error_plan: Option<DirectErrorRoutePlan>,
    },
    Conditional {
        step_id: String,
        condition_id: u32,
        breakpoint: bool,
        true_plan: Box<DirectRunPlan>,
        false_plan: Box<DirectRunPlan>,
        /// When the two branches re-converge (a diamond), the shared continuation
        /// from the merge point onward, emitted ONCE after the `if/else` so the
        /// merge is not duplicated in each branch (which would be exponential).
        /// `None` when the branches are terminal (no merge).
        merge_plan: Option<Box<DirectRunPlan>>,
    },
    /// An unconditional fan-out whose branches run CONCURRENTLY, then
    /// re-converge. Unlike the linearised default,
    /// every branch's agent invoke is launched into the same waitable-set and the
    /// window drains them together before assembling each branch's result into the
    /// `steps` context in order — sequential-identical by construction (assemble IS
    /// the per-branch lowering, with the invoke memoized), because independent DAG
    /// branches never reference one another. Phase 4a: each branch is a single
    /// Agent (`Agent { next_plan: Join, .. }`); the shared continuation runs once
    /// as `merge_plan`, mirroring `Conditional`/`SwitchRoute`.
    ParallelBranches {
        branches: Vec<DirectRunPlan>,
        merge_plan: Box<DirectRunPlan>,
    },
    /// A branch that has reached its enclosing branching step's merge point. The
    /// merge (and everything after it) is emitted once by the parent as the shared
    /// continuation, so this terminal emits nothing — control falls through to it.
    Join,
}

/// A tool the AiAgent loop can dispatch, by the capability-resolved tool index
/// (the tool's position in this list). Either an Agent-capability invoke or a
/// composed child workflow run (EmbedWorkflow tool).
#[derive(Debug, Clone)]
pub(super) enum DirectAiToolPlan {
    /// Invoke the target Agent step's capability with the LLM-provided
    /// arguments, the step's fixed arguments merged over them.
    Agent {
        agent_id: u32,
        agent_component_id: String,
        step_id: String,
        durable: bool,
        /// The advertised tool name (the edge label; the synthetic
        /// `<toolset>_search`/`_invoke` name for MCP meta-tools). Names the
        /// per-CALL checkpoint scope `{ai_step}.tool.{label}.{call}` when the
        /// target is a workflow-agent.
        label: String,
        /// Guest-owned budget for one replay-stable model tool call.
        timeout_ms: Option<u64>,
        /// The tool step's input mapping, when it maps anything: its fixed
        /// arguments, evaluated at the call and merged over the model's.
        fixed_mapping_id: Option<u32>,
    },
    /// Run a composed child workflow with the LLM-provided arguments as its input
    /// data and feed the child's final output back as the tool result. Mirrors the
    /// generated `emit_embed_workflow_tool_arm` (child run → result, else error).
    Embed {
        /// The EmbedWorkflow step id that owns the preloaded child graph; used to
        /// build the child variables/scope and debug events.
        step_id: String,
        input_mapping_id: u32,
        label: String,
        durable: bool,
        timeout_ms: Option<u64>,
        /// `input_mapping_id`, when the step maps anything: its fixed
        /// arguments, evaluated at the call and merged over the model's.
        fixed_mapping_id: Option<u32>,
        /// The composed child workflow run plan (built from the preloaded graph).
        child_plan: Box<DirectRunPlan>,
    },
    /// Suspend the loop on a durable human-in-the-loop signal: emit an
    /// external-input request, durably poll until the signal arrives, and feed the
    /// payload back as the tool result. Mirrors the generated
    /// `emit_wait_for_signal_tool_arm`.
    Wait {
        /// The WaitForSignal step id that owns the signal config (event payload,
        /// poll interval). Reached via the tool edge, not the normal flow.
        step_id: String,
        /// The advertised tool name (edge label), folded into the per-call signal
        /// id `…/{ai_step}.tool.{label}.{call}`.
        label: String,
    },
}

/// Conversation-memory provider for an AiAgent loop: the memory agent's
/// load/save manifest agent ids, its component id, and the conversation-id
/// mapping used to build the load/save inputs.
#[derive(Debug, Clone)]
pub(super) struct DirectAiMemoryPlan {
    pub(super) step_id: String,
    pub(super) durable: bool,
    pub(super) timeout_ms: Option<u64>,
    pub(super) load_agent_id: u32,
    pub(super) save_agent_id: u32,
    pub(super) agent_component_id: String,
    pub(super) conversation_mapping_id: u32,
    /// Compaction threshold: at most `max_messages` messages are kept before the
    /// conversation is saved (generated default 50; runs whenever memory is
    /// configured).
    pub(super) max_messages: u32,
    /// Summarize-strategy compaction provider. `None` → sliding window (drop the
    /// oldest); `Some` → invoke the `ai-tools` `summarize-memory` capability,
    /// which LLM-summarizes the oldest messages into a single message.
    pub(super) summarize: Option<DirectAiSummarizePlan>,
}

/// Summarize-strategy compaction provider for an AiAgent loop: the `ai-tools`
/// `summarize-memory` capability's manifest agent id and component id.
#[derive(Debug, Clone)]
pub(super) struct DirectAiSummarizePlan {
    pub(super) agent_id: u32,
    pub(super) agent_component_id: String,
}

#[derive(Debug, Clone)]
pub(super) struct DirectEdgeConditionPlan {
    pub(super) condition_id: u32,
    pub(super) plan: Box<DirectRunPlan>,
}

#[derive(Debug, Clone)]
pub(super) struct DirectErrorRoutePlan {
    pub(super) branches: Vec<DirectEdgeConditionPlan>,
    pub(super) default_plan: Option<Box<DirectRunPlan>>,
    /// Whether the route already runs what follows the step it catches for (a `let`-bound
    /// `wf/try`'s handler runs the rest of the `let`). One that does not ends in `Join`, and
    /// what follows is appended to it as to the step's own success path.
    pub(super) complete: bool,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum DirectFailureTarget {
    Split {
        split_id: u32,
        branch_depth: u32,
    },
    SplitRetry {
        branch_depth: u32,
    },
    WaitOnWait {
        step_id_offset: i32,
        step_id_len: i32,
    },
    EmbedWorkflow {
        branch_depth: u32,
    },
    StepError {
        branch_depth: u32,
    },
}

#[derive(Debug, Clone, Copy)]
pub(super) struct DirectHandledTarget {
    pub(super) branch_depth: u32,
}

impl DirectHandledTarget {
    pub(super) fn nested(self, extra_depth: u32) -> Self {
        Self {
            branch_depth: self.branch_depth + extra_depth,
        }
    }
}

impl DirectFailureTarget {
    pub(super) fn nested(self, extra_depth: u32) -> Self {
        match self {
            Self::Split {
                split_id,
                branch_depth,
            } => Self::Split {
                split_id,
                branch_depth: branch_depth + extra_depth,
            },
            Self::SplitRetry { branch_depth } => Self::SplitRetry {
                branch_depth: branch_depth + extra_depth,
            },
            Self::WaitOnWait {
                step_id_offset,
                step_id_len,
            } => Self::WaitOnWait {
                step_id_offset,
                step_id_len,
            },
            Self::EmbedWorkflow { branch_depth } => Self::EmbedWorkflow {
                branch_depth: branch_depth + extra_depth,
            },
            Self::StepError { branch_depth } => Self::StepError {
                branch_depth: branch_depth + extra_depth,
            },
        }
    }
}

/// Whether a plan subtree contains a SUSPENSION point (`WaitForSignal` or `Delay`).
/// A composite chain node (Conditional/…) may only run BLOCKING in the wavefront
/// (§4.0.1) when its arms are suspension-free — otherwise the dispatcher would
/// suspend the instance mid-assemble, before sibling branches at that depth
/// checkpoint, risking a replay double-fire.
fn error_route_suspends(e: &Option<DirectErrorRoutePlan>) -> bool {
    e.as_ref().is_some_and(|route| {
        route
            .branches
            .iter()
            .any(|b| plan_contains_suspension(&b.plan))
            || route
                .default_plan
                .as_ref()
                .is_some_and(|d| plan_contains_suspension(d))
    })
}

/// Whether an AiAgent-loop tool suspends the instance when the LLM dispatches it:
/// a `Wait` tool is a durable human-in-the-loop suspend; an `Embed` tool suspends
/// if its composed child workflow does. Agent / MCP tools never suspend.
pub(super) fn ai_tool_suspends(tool: &DirectAiToolPlan) -> bool {
    match tool {
        DirectAiToolPlan::Wait { .. } => true,
        DirectAiToolPlan::Embed { child_plan, .. } => plan_contains_suspension(child_plan),
        DirectAiToolPlan::Agent { .. } => false,
    }
}

/// Whether `plan` holds an operation-scoped (suspending or control) Agent call
/// anywhere: continuations, arms, loop bodies, error routes and embedded
/// children. Such a region never runs in a parallel window, so a Split body or
/// branch group holding one runs sequentially. AiAgent tools and memory never
/// hold one: `agent_suspend::check_sites` refuses them before planning.
pub(super) fn plan_contains_operation_scoped(plan: &DirectRunPlan) -> bool {
    use DirectRunPlan as P;
    let error_route = |error_plan: &Option<DirectErrorRoutePlan>| {
        error_plan.as_ref().is_some_and(|route| {
            route
                .branches
                .iter()
                .any(|branch| plan_contains_operation_scoped(&branch.plan))
                || route
                    .default_plan
                    .as_ref()
                    .is_some_and(|plan| plan_contains_operation_scoped(plan))
        })
    };
    let merge = |merge_plan: &Option<Box<DirectRunPlan>>| {
        merge_plan
            .as_ref()
            .is_some_and(|plan| plan_contains_operation_scoped(plan))
    };
    match plan {
        P::Agent {
            operation_scoped,
            next_plan,
            error_plan,
            ..
        } => {
            *operation_scoped
                || plan_contains_operation_scoped(next_plan)
                || error_route(error_plan)
        }
        P::AiAgent {
            next_plan,
            error_plan,
            ..
        }
        | P::AiAgentLoop {
            next_plan,
            error_plan,
            ..
        }
        | P::SetState {
            next_plan,
            error_plan,
            ..
        }
        | P::GetState {
            next_plan,
            error_plan,
            ..
        } => plan_contains_operation_scoped(next_plan) || error_route(error_plan),
        P::Error { error_plan, .. } => error_route(error_plan),
        P::Finish { .. } | P::Join => false,
        P::BindExpr { next_plan, .. } | P::Log { next_plan, .. } | P::Journal { next_plan, .. } => {
            plan_contains_operation_scoped(next_plan)
        }
        P::Delay { next_plan, .. } => plan_contains_operation_scoped(next_plan),
        // Its wait is keyed by the step's own identity.
        P::WaitForInstances { .. } => true,
        P::WaitForSignal {
            next_plan,
            error_plan,
            on_wait_plan,
            ..
        } => {
            plan_contains_operation_scoped(next_plan)
                || error_route(error_plan)
                || on_wait_plan
                    .as_ref()
                    .is_some_and(|plan| plan_contains_operation_scoped(plan))
        }
        P::Conditional {
            true_plan,
            false_plan,
            merge_plan,
            ..
        } => {
            plan_contains_operation_scoped(true_plan)
                || plan_contains_operation_scoped(false_plan)
                || merge(merge_plan)
        }
        P::While {
            nested_plan,
            next_plan,
            error_plan,
            ..
        }
        | P::Split {
            nested_plan,
            next_plan,
            error_plan,
            ..
        } => {
            plan_contains_operation_scoped(nested_plan)
                || plan_contains_operation_scoped(next_plan)
                || error_route(error_plan)
        }
        P::EmbedWorkflow {
            child_plan,
            next_plan,
            error_plan,
            ..
        } => {
            plan_contains_operation_scoped(child_plan)
                || plan_contains_operation_scoped(next_plan)
                || error_route(error_plan)
        }
        P::ParallelBranches {
            branches,
            merge_plan,
        } => {
            branches.iter().any(plan_contains_operation_scoped)
                || plan_contains_operation_scoped(merge_plan)
        }
    }
}

/// Whether THIS node carries a breakpoint (a debug-mode pause point). A breakpoint
/// is only emitted for a durable graph (`step_breakpoint_enabled` gates on
/// `graph.durable`), so a breakpointed node in the plan implies durability. It is
/// treated as a conditional SUSPENSION (the pause suspends the instance, once,
/// checkpoint-guarded) so a breakpointed branch routes to the wavefront's
/// assemble-last pass and is durability-gated exactly like an in-branch Wait/Delay.
pub(super) fn node_has_breakpoint(node: &DirectRunPlan) -> bool {
    use DirectRunPlan as P;
    match node {
        P::Finish { breakpoint, .. }
        | P::BindExpr { breakpoint, .. }
        | P::Split { breakpoint, .. }
        | P::While { breakpoint, .. }
        | P::EmbedWorkflow { breakpoint, .. }
        | P::Delay { breakpoint, .. }
        | P::WaitForSignal { breakpoint, .. }
        | P::WaitForInstances { breakpoint, .. }
        | P::SetState { breakpoint, .. }
        | P::GetState { breakpoint, .. }
        | P::Log { breakpoint, .. }
        | P::Journal { breakpoint, .. }
        | P::Agent { breakpoint, .. }
        | P::AiAgent { breakpoint, .. }
        | P::AiAgentLoop { breakpoint, .. }
        | P::Error { breakpoint, .. }
        | P::Conditional { breakpoint, .. } => *breakpoint,
        P::ParallelBranches { .. } | P::Join => false,
    }
}

pub(super) fn plan_contains_suspension(plan: &DirectRunPlan) -> bool {
    use DirectRunPlan as P;
    // A breakpoint is a conditional suspension point (it pauses + suspends the
    // instance in debug mode). Treat any breakpointed node as suspending so a
    // breakpointed branch routes to the wavefront's assemble-last pass and is
    // durability-gated (`plan_branch_diamond`) like any other in-branch suspension.
    if node_has_breakpoint(plan) {
        return true;
    }
    let err = error_route_suspends;
    match plan {
        P::WaitForSignal { .. } | P::WaitForInstances { .. } | P::Delay { .. } => true,
        P::Error { error_plan, .. } => err(error_plan),
        P::Finish { .. } | P::Join => false,
        P::Agent {
            next_plan,
            error_plan,
            ..
        }
        | P::AiAgent {
            next_plan,
            error_plan,
            ..
        }
        | P::SetState {
            next_plan,
            error_plan,
            ..
        }
        | P::GetState {
            next_plan,
            error_plan,
            ..
        } => plan_contains_suspension(next_plan) || err(error_plan),
        // An AiAgent LOOP additionally suspends if any dispatchable tool does (a
        // Wait tool, or an Embed tool whose child suspends) — the loop yields to
        // the tool mid-turn.
        P::AiAgentLoop {
            next_plan,
            error_plan,
            tools,
            ..
        } => {
            plan_contains_suspension(next_plan)
                || err(error_plan)
                || tools.iter().any(ai_tool_suspends)
        }
        P::BindExpr { next_plan, .. } | P::Log { next_plan, .. } | P::Journal { next_plan, .. } => {
            plan_contains_suspension(next_plan)
        }
        P::Conditional {
            true_plan,
            false_plan,
            merge_plan,
            ..
        } => {
            plan_contains_suspension(true_plan)
                || plan_contains_suspension(false_plan)
                || merge_plan
                    .as_ref()
                    .is_some_and(|m| plan_contains_suspension(m))
        }
        P::While {
            nested_plan,
            next_plan,
            error_plan,
            ..
        }
        | P::Split {
            nested_plan,
            next_plan,
            error_plan,
            ..
        } => {
            plan_contains_suspension(nested_plan)
                || plan_contains_suspension(next_plan)
                || err(error_plan)
        }
        P::EmbedWorkflow {
            child_plan,
            next_plan,
            error_plan,
            ..
        } => {
            plan_contains_suspension(child_plan)
                || plan_contains_suspension(next_plan)
                || err(error_plan)
        }
        P::ParallelBranches {
            branches,
            merge_plan,
        } => branches.iter().any(plan_contains_suspension) || plan_contains_suspension(merge_plan),
    }
}

/// Whether THIS node suspends on its OWN account, IGNORING its continuation
/// (`next_plan` / `merge_plan` — that is the next wavefront depth, classified on
/// its own). Routes a suspending composite / AiAgentLoop-with-Wait-tool / top-level
/// Wait|Delay into the wavefront's pass-2 (assemble-last, `branch_parallel::
/// is_suspending_node`) so every sibling at the depth checkpoints before this
/// node's inline suspend exits the instance. A non-suspending composite returns
/// false and runs blocking in pass-1, exactly as before.
pub(super) fn node_body_suspends(node: &DirectRunPlan) -> bool {
    use DirectRunPlan as P;
    // A breakpoint suspends this node on its own account (see
    // `plan_contains_suspension`) — route it to the wavefront's assemble-last pass
    // so every sibling checkpoints before the inline breakpoint-pause exits.
    if node_has_breakpoint(node) {
        return true;
    }
    match node {
        P::WaitForSignal { .. } | P::WaitForInstances { .. } | P::Delay { .. } => true,
        P::Conditional {
            true_plan,
            false_plan,
            ..
        } => plan_contains_suspension(true_plan) || plan_contains_suspension(false_plan),
        P::While {
            nested_plan,
            error_plan,
            ..
        }
        | P::Split {
            nested_plan,
            error_plan,
            ..
        } => plan_contains_suspension(nested_plan) || error_route_suspends(error_plan),
        P::EmbedWorkflow {
            child_plan,
            error_plan,
            ..
        } => plan_contains_suspension(child_plan) || error_route_suspends(error_plan),
        P::AiAgent { error_plan, .. } => error_route_suspends(error_plan),
        P::AiAgentLoop {
            tools, error_plan, ..
        } => tools.iter().any(ai_tool_suspends) || error_route_suspends(error_plan),
        _ => false,
    }
}

/// Derive timer imports from the manifest, including inline children and every
/// nested graph. Keep retry defaults shared with plan lowering. This is an
/// artifact requirement, not a selectable cancellation mode.
pub(super) fn needs_cooperative_timers(manifest: &DirectWorkflowManifest) -> bool {
    if !manifest.feature_summary.agent_ids.is_empty()
        || super::manifest::needs_monotonic_clock(&manifest.graph, &manifest.child_workflows)
    {
        return true;
    }
    let mut graphs = vec![&manifest.graph];
    graphs.extend(manifest.child_workflows.iter().map(|child| &child.graph));
    while let Some(graph) = graphs.pop() {
        if graph
            .splits
            .iter()
            .any(|split| !split.durable && split_effective_max_retries(split) > 0)
        {
            return true;
        }
        for step in &graph.steps {
            if step.step_type == "EmbedWorkflow"
                && !(graph.durable
                    && step
                        .body
                        .get("durable")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(true))
                && embed_workflow_effective_max_retries(step) > 0
            {
                return true;
            }
            graphs.extend(
                step.nested_graphs
                    .iter()
                    .map(|nested| nested.graph.as_ref()),
            );
        }
    }
    false
}

fn embed_workflow_effective_max_retries(step: &DirectStepManifest) -> u32 {
    step.body
        .get("maxRetries")
        .and_then(serde_json::Value::as_u64)
        .and_then(|max_retries| u32::try_from(max_retries).ok())
        .unwrap_or(3)
}

fn split_effective_max_retries(split: &DirectSplitManifest) -> u32 {
    split
        .value
        .get("maxRetries")
        .and_then(serde_json::Value::as_u64)
        .and_then(|max_retries| u32::try_from(max_retries).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// T2.0: an AiAgent tool LOOP suspends when the LLM can dispatch a Wait tool
    /// (durable human-in-the-loop) or an Embed tool whose child suspends. Regression
    /// for the latent gap where `plan_contains_suspension` walked only `next_plan` /
    /// `error_plan` and NOT the loop's `tools` — misclassifying such a loop as
    /// suspension-free, which would run it blocking and risk a replay double-fire.
    #[test]
    fn ai_agent_loop_wait_tool_is_detected_as_suspension() {
        use DirectRunPlan as P;
        let wait_tool = DirectAiToolPlan::Wait {
            step_id: "w".into(),
            label: "ask-human".into(),
        };
        let agent_tool = DirectAiToolPlan::Agent {
            agent_id: 1,
            agent_component_id: "utils".into(),
            step_id: "lookup".into(),
            durable: true,
            label: "lookup".into(),
            timeout_ms: None,
            fixed_mapping_id: None,
        };
        assert!(ai_tool_suspends(&wait_tool), "a Wait tool suspends");
        assert!(!ai_tool_suspends(&agent_tool), "an Agent tool does not");

        let make_loop = |tools: Vec<DirectAiToolPlan>| P::AiAgentLoop {
            step_id: "ai".into(),
            agent_id: 0,
            agent_component_id: "ai-tools".into(),
            input_mapping_id: 0,
            durable_checkpoint: true,
            breakpoint: false,
            max_iterations: 10,
            tools,
            memory: None,
            max_retries: 0,
            retry_delay_ms: 1_000,
            rate_limit_budget_ms: 60_000,
            next_plan: Box::new(P::Join),
            error_plan: None,
        };

        let with_wait = make_loop(vec![agent_tool.clone(), wait_tool]);
        assert!(
            plan_contains_suspension(&with_wait),
            "an AiAgentLoop whose tools include a Wait suspends"
        );
        assert!(
            node_body_suspends(&with_wait),
            "…and is routed to the wavefront's pass-2 (assemble-last)"
        );

        let no_wait = make_loop(vec![agent_tool]);
        assert!(
            !plan_contains_suspension(&no_wait),
            "an AiAgentLoop with only Agent tools does not suspend"
        );
        assert!(!node_body_suspends(&no_wait));
    }
}

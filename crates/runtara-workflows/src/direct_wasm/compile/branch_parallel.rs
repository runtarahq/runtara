// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Concurrent parallel-branch lowering (Phases 4a + 4b).
//!
//! An unconditional fan-out `A → {branch, branch, …} → M` runs the branches
//! CONCURRENTLY instead of linearising them. A branch is a linear Agent chain
//! (4a: length 1; 4b: length N), run as a DEPTH-WAVEFRONT — at each depth the
//! depth-d step of every branch launches together, drains, and assembles into the
//! shared `steps` context that depth d+1 reads (§4.0). Per depth:
//!
//!   launch:   per branch, best-effort input preparation + an ASYNC-LOWERED
//!             `invoke` whose result lands in a per-branch SLOT; the subtask joins
//!             one waitable-set. Any preparation failure just skips the launch
//!             (the slot stays EMPTY).
//!   drain:    `waitable-set.wait` until every launched subtask has RETURNED.
//!   assemble: the EXACT sequential per-branch Agent lowering, in declaration
//!             order, with the agent invoke MEMOIZED — a filled slot is copied to
//!             the retptr scratch instead of re-invoking; an empty slot falls back
//!             to the synchronous invoke. Each branch's output is appended to the
//!             `steps` context, so the shared `merge_plan` (emitted once, after)
//!             sees every branch's result.
//!
//! Correctness is sequential-identical by construction (assemble IS the sequential
//! lowering); launch/drain is a pure overlap optimization. This holds because
//! independent DAG branches never reference one another — a branch's mapping
//! resolves only against its predecessors, so re-applying it during assemble (with
//! the `steps` context now carrying earlier siblings) yields the same agent input,
//! and the invoke is memoized regardless. Blocking in `waitable-set.wait` is legal
//! because the invoke export's task is async-TYPED (ABI v2).
//!
//! A workflow-agent branch (which shares the parent runtime host and checkpoint
//! scope) degrades to emitting the branches sequentially — no window, no memo — which is the same instruction stream the
//! linearised path would have produced.
//!
//! **T2.1 (docs §4.3.1):** when every branch is a chain of async Agents and/or SYNC
//! steps (`schedulable_branches`), `emit_branch_scheduler` replaces the depth-
//! wavefront with a per-branch SEGMENT SCHEDULER — each branch carries its own chain
//! CURSOR + drive STATE in its slot and advances independently as its subtask settles
//! (`waitable-set.wait` for ANY, not drain-all), so a fast branch races ahead of a
//! slow sibling instead of lock-stepping by depth. Agent nodes launch async (T2.1a);
//! sync steps (Log/Filter/SwitchValue/GroupBy) run inline in the drive loop (T2.1b).
//! Assemble is the same memoized Agent lowering, so it stays sequential-identical.
//! Composites (which may open a nested window) and suspensions still use the
//! wavefront (T2.1c/T2.2 widen the scheduler to them).

use wasm_encoder::{BlockType, Function as WasmFunction, Instruction};

use super::abi::{
    emit_get_checkpoint_has_value, load_retptr_list, load_retptr_tag, push_retptr_arg,
    push_retptr_i64_load, push_segment_args,
};
use std::collections::BTreeMap;

use super::agent::emit_agent_plan;
use super::dispatcher::emit_run_plan_mapping;
use super::split_parallel::{
    emit_drain_pending, emit_join_if_pending, pool_member_component_id, pool_size_for_window,
};
use super::{
    DIRECT_PSPLIT_CHUNK_START_LOCAL, DIRECT_PSPLIT_EVENT_OFFSET, DIRECT_PSPLIT_LAUNCH_LOCAL,
    DIRECT_PSPLIT_PENDING_LOCAL, DIRECT_PSPLIT_ROUND_CURSOR_LOCAL,
    DIRECT_PSPLIT_SLOT_CURSOR_OFFSET, DIRECT_PSPLIT_SLOT_LAUNCH_TS_OFFSET,
    DIRECT_PSPLIT_SLOT_RESULT_OFFSET, DIRECT_PSPLIT_SLOT_SCHED_OFFSET,
    DIRECT_PSPLIT_SLOT_SETTLE_TS_OFFSET, DIRECT_PSPLIT_SLOT_STRIDE,
    DIRECT_PSPLIT_SLOT_SUBTASK_OFFSET, DIRECT_PSPLIT_SLOTS_LOCAL, DIRECT_PSPLIT_TIMERS_FIRED_LOCAL,
    DIRECT_PSPLIT_WS_LOCAL, DIRECT_RET_U64_OK_OFFSET, DirectCoreFunctionIndices,
    DirectCoreStaticData, DirectDataSegment, DirectErrorRoutePlan, DirectFailureTarget,
    DirectHandledTarget, DirectRunPlan, DirectVariables, node_body_suspends, node_has_breakpoint,
};

/// The waitable-set event code for a settled subtask (mirrors
/// `split_parallel::SUBTASK_RETURNED`, packed low nibble == 2).
const SUBTASK_RETURNED: i32 = 2;

/// T2.1 branch-scheduler drive states, stored at `slot + SCHED_OFFSET`. Zero-filled
/// slots start at NEEDS_LAUNCH / cursor 0.
const SCHED_NEEDS_LAUNCH: i32 = 0;
const SCHED_PENDING: i32 = 1;
const SCHED_NEEDS_ASSEMBLE: i32 = 2;
const SCHED_DONE: i32 = 3;

/// Slot state: an agent result has been launched into this slot (non-zero, so the
/// memoized invoke in assemble copies it instead of re-invoking).
const SLOT_AGENT_READY: i32 = 1;

fn mem32() -> wasm_encoder::MemArg {
    wasm_encoder::MemArg {
        offset: 0,
        align: 2,
        memory_index: 0,
    }
}

/// A `MemArg` for a fixed byte offset within a slot record (the caller pushes the
/// slot base pointer as the address operand). T2.1 scheduler slot fields.
fn slot_mem(offset: i32) -> wasm_encoder::MemArg {
    wasm_encoder::MemArg {
        offset: offset as u64,
        align: 2,
        memory_index: 0,
    }
}

/// Like [`slot_mem`] but 8-byte aligned, for the i64 launch/settle timestamps.
fn slot_mem64(offset: i32) -> wasm_encoder::MemArg {
    wasm_encoder::MemArg {
        offset: offset as u64,
        align: 3,
        memory_index: 0,
    }
}

/// Observational: stamp `slot + offset` (i64) with the current `runtime.now-ms`
/// wall clock. No-op under `omit_runtime` (the import is poisoned in that build),
/// leaving the field 0 (== absent) so the recorded interval falls back to the
/// assemble timestamp. `now-ms` returns via the retptr, so the value is loaded
/// and stored before any following host call can clobber the retptr.
fn emit_stamp_slot_ts(
    body: &mut WasmFunction,
    indices: &DirectCoreFunctionIndices,
    slot_ptr_local: u32,
    offset: i32,
) {
    if indices.omit_runtime {
        return;
    }
    body.instruction(&Instruction::LocalGet(slot_ptr_local));
    push_retptr_arg(body);
    body.instruction(&Instruction::Call(indices.runtime_now_ms));
    push_retptr_i64_load(body, DIRECT_RET_U64_OK_OFFSET);
    body.instruction(&Instruction::I64Store(slot_mem64(offset)));
}

/// Borrowed fields of an Agent chain node. The wavefront supplies `next_plan`
/// explicitly (`Join`), so it is not carried here.
struct BranchAgent<'a> {
    step_id: &'a str,
    agent_id: u32,
    agent_component_id: &'a str,
    input_mapping_id: u32,
    durable_checkpoint: bool,
    breakpoint: bool,
    max_retries: u32,
    retry_delay_ms: u64,
    rate_limit_budget_ms: u64,
    error_plan: Option<&'a DirectErrorRoutePlan>,
}

/// Extract an Agent chain node's fields. Only called for `Agent` nodes (the
/// wavefront dispatches sync nodes elsewhere).
fn branch_agent(plan: &DirectRunPlan) -> BranchAgent<'_> {
    let DirectRunPlan::Agent {
        step_id,
        agent_id,
        agent_component_id,
        input_mapping_id,
        durable_checkpoint,
        breakpoint,
        max_retries,
        retry_delay_ms,
        rate_limit_budget_ms,
        error_plan,
        ..
    } = plan
    else {
        unreachable!("branch_agent called on a non-Agent chain node");
    };
    BranchAgent {
        step_id,
        agent_id: *agent_id,
        agent_component_id,
        input_mapping_id: *input_mapping_id,
        durable_checkpoint: *durable_checkpoint,
        breakpoint: *breakpoint,
        max_retries: *max_retries,
        retry_delay_ms: *retry_delay_ms,
        rate_limit_budget_ms: *rate_limit_budget_ms,
        error_plan: error_plan.as_ref(),
    }
}

/// Walk a branch plan into its linear chain of nodes `[s0, s1, …]` — Agents (4a/4b)
/// interleaved with SYNC non-Agent steps (4c.1: Log/Filter/SwitchValue/GroupBy) —
/// stopping before `Join`. `plan.rs::is_linear_chain_branch` guarantees each node
/// is a supported linear type.
fn branch_chain(plan: &DirectRunPlan) -> Vec<&DirectRunPlan> {
    let mut chain = Vec::new();
    let mut node = plan;
    loop {
        chain.push(node);
        match chain_next(node) {
            Some(next) if !matches!(next, DirectRunPlan::Join) => node = next,
            _ => break,
        }
    }
    chain
}

/// The continuation of a chain node — `next_plan` for linear nodes, `merge_plan`
/// for an in-branch Conditional composite (4c.3) — else `None`.
fn chain_next(node: &DirectRunPlan) -> Option<&DirectRunPlan> {
    match node {
        DirectRunPlan::Agent { next_plan, .. }
        | DirectRunPlan::Log { next_plan, .. }
        | DirectRunPlan::Filter { next_plan, .. }
        | DirectRunPlan::SwitchValue { next_plan, .. }
        | DirectRunPlan::BindExpr { next_plan, .. }
        | DirectRunPlan::GroupBy { next_plan, .. } => Some(next_plan),
        DirectRunPlan::Conditional { merge_plan, .. }
        | DirectRunPlan::SwitchRoute { merge_plan, .. }
        | DirectRunPlan::EdgeRoute { merge_plan, .. } => merge_plan.as_deref(),
        DirectRunPlan::While { next_plan, .. }
        | DirectRunPlan::Split { next_plan, .. }
        | DirectRunPlan::EmbedWorkflow { next_plan, .. }
        | DirectRunPlan::AiAgent { next_plan, .. }
        | DirectRunPlan::AiAgentLoop { next_plan, .. }
        | DirectRunPlan::WaitForSignal { next_plan, .. }
        | DirectRunPlan::WaitForInstances { next_plan, .. }
        | DirectRunPlan::Delay { next_plan, .. }
        | DirectRunPlan::Journal { next_plan, .. } => Some(next_plan),
        _ => None,
    }
}

/// A chain node that SUSPENDS the instance on its OWN account — a top-level
/// WaitForSignal / durable Delay, OR a composite whose body nests a suspension (a
/// Conditional arm with a Wait, a While/Split body or Embed child that suspends, an
/// AiAgentLoop with a Wait / suspending-Embed tool). The wavefront assembles these
/// LAST at each depth (pass-2) so every sibling checkpoints before the inline
/// suspend exits the instance; `plan_branch_diamond` gates such branches on
/// `graph.durable` so the resume replay HITs instead of re-firing.
fn is_suspending_node(node: &DirectRunPlan) -> bool {
    node_body_suspends(node)
}

/// A sync chain node has no async op, so the wavefront runs it in assemble via
/// the standard dispatcher — but with its `next_plan` replaced by `Join`, so ONLY
/// this step emits (its successor runs at the next depth). Agents go through
/// `emit_branch_agent` (memoized) instead and never reach here.
fn with_next_join(node: &DirectRunPlan) -> DirectRunPlan {
    let next_plan = Box::new(DirectRunPlan::Join);
    match node {
        DirectRunPlan::Log {
            step_id,
            log_id,
            breakpoint,
            ..
        } => DirectRunPlan::Log {
            step_id: step_id.clone(),
            log_id: *log_id,
            breakpoint: *breakpoint,
            next_plan,
        },
        DirectRunPlan::Filter {
            step_id,
            filter_id,
            breakpoint,
            ..
        } => DirectRunPlan::Filter {
            step_id: step_id.clone(),
            filter_id: *filter_id,
            breakpoint: *breakpoint,
            next_plan,
        },
        DirectRunPlan::SwitchValue {
            step_id,
            switch_id,
            breakpoint,
            ..
        } => DirectRunPlan::SwitchValue {
            step_id: step_id.clone(),
            switch_id: *switch_id,
            breakpoint: *breakpoint,
            next_plan,
        },
        DirectRunPlan::BindExpr {
            step_id,
            mapping_id,
            breakpoint,
            ..
        } => DirectRunPlan::BindExpr {
            step_id: step_id.clone(),
            mapping_id: *mapping_id,
            breakpoint: *breakpoint,
            next_plan,
        },
        DirectRunPlan::GroupBy {
            step_id,
            group_id,
            breakpoint,
            ..
        } => DirectRunPlan::GroupBy {
            step_id: step_id.clone(),
            group_id: *group_id,
            breakpoint: *breakpoint,
            next_plan,
        },
        // Composite: run the whole conditional blocking (its arms end in Join at
        // the internal merge); its post-merge continuation becomes Join so only
        // this composite emits — the real continuation runs at the next depth.
        DirectRunPlan::Conditional {
            step_id,
            condition_id,
            breakpoint,
            true_plan,
            false_plan,
            ..
        } => DirectRunPlan::Conditional {
            step_id: step_id.clone(),
            condition_id: *condition_id,
            breakpoint: *breakpoint,
            true_plan: true_plan.clone(),
            false_plan: false_plan.clone(),
            merge_plan: Some(next_plan),
        },
        DirectRunPlan::SwitchRoute {
            step_id,
            switch_id,
            breakpoint,
            branches,
            default_plan,
            ..
        } => DirectRunPlan::SwitchRoute {
            step_id: step_id.clone(),
            switch_id: *switch_id,
            breakpoint: *breakpoint,
            branches: branches.clone(),
            default_plan: default_plan.clone(),
            merge_plan: Some(next_plan),
        },
        DirectRunPlan::EdgeRoute {
            branches,
            default_plan,
            ..
        } => DirectRunPlan::EdgeRoute {
            branches: branches.clone(),
            default_plan: default_plan.clone(),
            merge_plan: Some(next_plan),
        },
        // next_plan composites — run the loop body / child graph blocking; its
        // `next_plan` becomes Join so only this composite emits.
        DirectRunPlan::While {
            step_id,
            while_id,
            durable,
            breakpoint,
            nested_plan,
            error_plan,
            timeout_ms,
            ..
        } => DirectRunPlan::While {
            step_id: step_id.clone(),
            while_id: *while_id,
            durable: *durable,
            breakpoint: *breakpoint,
            nested_plan: nested_plan.clone(),
            next_plan,
            error_plan: error_plan.clone(),
            timeout_ms: *timeout_ms,
        },
        DirectRunPlan::Split {
            step_id,
            split_id,
            durable,
            breakpoint,
            max_retries,
            retry_delay_ms,
            dont_stop_on_failed,
            parallel_window,
            nested_plan,
            error_plan,
            timeout_ms,
            ..
        } => DirectRunPlan::Split {
            step_id: step_id.clone(),
            split_id: *split_id,
            durable: *durable,
            breakpoint: *breakpoint,
            max_retries: *max_retries,
            retry_delay_ms: *retry_delay_ms,
            dont_stop_on_failed: *dont_stop_on_failed,
            parallel_window: *parallel_window,
            nested_plan: nested_plan.clone(),
            next_plan,
            error_plan: error_plan.clone(),
            timeout_ms: *timeout_ms,
        },
        DirectRunPlan::EmbedWorkflow {
            step_id,
            input_mapping_id,
            durable,
            breakpoint,
            max_retries,
            retry_delay_ms,
            timeout_ms,
            child_plan,
            error_plan,
            ..
        } => DirectRunPlan::EmbedWorkflow {
            step_id: step_id.clone(),
            input_mapping_id: *input_mapping_id,
            durable: *durable,
            breakpoint: *breakpoint,
            max_retries: *max_retries,
            retry_delay_ms: *retry_delay_ms,
            timeout_ms: *timeout_ms,
            child_plan: child_plan.clone(),
            next_plan,
            error_plan: error_plan.clone(),
        },
        DirectRunPlan::AiAgent {
            step_id,
            agent_id,
            agent_component_id,
            input_mapping_id,
            durable_checkpoint,
            breakpoint,
            max_retries,
            retry_delay_ms,
            rate_limit_budget_ms,
            error_plan,
            ..
        } => DirectRunPlan::AiAgent {
            step_id: step_id.clone(),
            agent_id: *agent_id,
            agent_component_id: agent_component_id.clone(),
            input_mapping_id: *input_mapping_id,
            durable_checkpoint: *durable_checkpoint,
            breakpoint: *breakpoint,
            max_retries: *max_retries,
            retry_delay_ms: *retry_delay_ms,
            rate_limit_budget_ms: *rate_limit_budget_ms,
            next_plan,
            error_plan: error_plan.clone(),
        },
        // AiAgent tool LOOP: run the whole loop blocking (each turn's tool calls on
        // the sync invoke); its post-loop continuation becomes Join so only this
        // composite emits. A Wait / suspending-Embed tool suspends inline (pass-2).
        DirectRunPlan::AiAgentLoop {
            step_id,
            agent_id,
            agent_component_id,
            input_mapping_id,
            durable_checkpoint,
            breakpoint,
            max_iterations,
            tools,
            memory,
            max_retries,
            retry_delay_ms,
            rate_limit_budget_ms,
            error_plan,
            ..
        } => DirectRunPlan::AiAgentLoop {
            step_id: step_id.clone(),
            agent_id: *agent_id,
            agent_component_id: agent_component_id.clone(),
            input_mapping_id: *input_mapping_id,
            durable_checkpoint: *durable_checkpoint,
            breakpoint: *breakpoint,
            max_iterations: *max_iterations,
            tools: tools.clone(),
            memory: memory.clone(),
            max_retries: *max_retries,
            retry_delay_ms: *retry_delay_ms,
            rate_limit_budget_ms: *rate_limit_budget_ms,
            next_plan,
            error_plan: error_plan.clone(),
        },
        DirectRunPlan::WaitForSignal {
            step_id,
            breakpoint,
            on_wait_plan,
            error_plan,
            ..
        } => DirectRunPlan::WaitForSignal {
            step_id: step_id.clone(),
            breakpoint: *breakpoint,
            on_wait_plan: on_wait_plan.clone(),
            next_plan,
            error_plan: error_plan.clone(),
        },
        DirectRunPlan::Delay {
            step_id,
            delay_id,
            durable,
            breakpoint,
            ..
        } => DirectRunPlan::Delay {
            step_id: step_id.clone(),
            delay_id: *delay_id,
            durable: *durable,
            breakpoint: *breakpoint,
            next_plan,
        },
        DirectRunPlan::WaitForInstances {
            step_id,
            breakpoint,
            error_plan,
            ..
        } => DirectRunPlan::WaitForInstances {
            step_id: step_id.clone(),
            breakpoint: *breakpoint,
            next_plan,
            error_plan: error_plan.clone(),
        },
        DirectRunPlan::Journal {
            step_id,
            random,
            checkpoint,
            breakpoint,
            ..
        } => DirectRunPlan::Journal {
            step_id: step_id.clone(),
            random: *random,
            checkpoint: *checkpoint,
            breakpoint: *breakpoint,
            next_plan,
        },
        other => other.clone(),
    }
}

/// `Some(pool_sizes)` when the whole fan-out may run concurrently — no chain
/// step targets a workflow-agent (shared runtime host / checkpoint scope, a
/// Phase-4c question) — else `None` (sequential fallback). Returned pool sizes drive BOTH the emitter's member assignment and
/// the `[async-lower]invoke` imports the composer emits, so they cannot disagree.
pub(super) fn concurrent_branch_pools(
    static_data: &DirectCoreStaticData,
    branches: &[DirectRunPlan],
) -> Option<BTreeMap<String, u32>> {
    // An operation-scoped (suspending or control) call anywhere in a branch,
    // composites included, never shares a concurrent window: the whole group
    // serializes (advisory W075).
    if branches
        .iter()
        .any(crate::direct_wasm::plan::plan_contains_operation_scoped)
    {
        return None;
    }
    let chains: Vec<Vec<&DirectRunPlan>> = branches.iter().map(branch_chain).collect();
    let ok = chains.iter().flatten().all(|node| match node {
        DirectRunPlan::Agent {
            agent_id,
            max_retries,
            ..
        } => !static_data.agent_is_workflow_agent(*agent_id) && *max_retries == 0,
        _ => true, // sync steps have no invoke
    });
    if !ok {
        return None;
    }
    let (_, pool_sizes) = plan_branch_pools(&chains);
    Some(pool_sizes)
}

/// Whether a branch GROUP runs on the concurrent machinery (the T2.1 scheduler or
/// the depth-wavefront) rather than linearising. True iff the group is async-eligible
/// AND carries at least one agent to overlap — i.e. `concurrent_branch_pools` yields a
/// NON-EMPTY pool map. That is exactly the condition under which `parallel_agent_pools`
/// imports the CM-async waitable builtins, so gating the emit paths on it keeps the two
/// in lockstep. A pure-SYNC group (Log/Filter/Delay/…, no agent) or a workflow-agent
/// branch has nothing to overlap and imports no builtins → it linearises. Without this a zero-agent fan-out reached the concurrent path and
/// panicked asking for builtins the compile never imported.
pub(super) fn branch_group_runs_concurrently(
    static_data: &DirectCoreStaticData,
    branches: &[DirectRunPlan],
) -> bool {
    concurrent_branch_pools(static_data, branches).is_some_and(|pools| !pools.is_empty())
}

/// Per-branch, per-depth pool member indices + the pool size per component. In
/// the depth-wavefront only steps invoked at the SAME depth run concurrently, so
/// a component contends only with same-depth peers: its pool = the max number of
/// branches invoking it at any single depth (clamped to PARALLEL_POOL_MAX). A
/// component reused across depths (sequential rounds) needs no extra instance.
#[allow(clippy::needless_range_loop)] // depth indexes chains, raw, and members in parallel
fn plan_branch_pools(chains: &[Vec<&DirectRunPlan>]) -> (Vec<Vec<u32>>, BTreeMap<String, u32>) {
    // Only Agent nodes invoke; sync steps get member 0 (unused).
    let component_of = |node: &DirectRunPlan| -> Option<String> {
        match node {
            DirectRunPlan::Agent {
                agent_component_id, ..
            } => Some(agent_component_id.clone()),
            _ => None,
        }
    };
    let max_depth = chains.iter().map(Vec::len).max().unwrap_or(0);
    let mut raw: Vec<Vec<u32>> = chains.iter().map(|c| vec![0u32; c.len()]).collect();
    let mut pool_max: BTreeMap<String, u32> = BTreeMap::new();
    for depth in 0..max_depth {
        let mut per_depth: BTreeMap<String, u32> = BTreeMap::new();
        for (branch, chain) in chains.iter().enumerate() {
            if let Some(component) = chain.get(depth).and_then(|node| component_of(node)) {
                let count = per_depth.entry(component).or_insert(0);
                raw[branch][depth] = *count;
                *count += 1;
            }
        }
        for (component, count) in per_depth {
            let entry = pool_max.entry(component).or_insert(0);
            *entry = (*entry).max(count);
        }
    }
    let pool_sizes: BTreeMap<String, u32> = pool_max
        .iter()
        .map(|(component, count)| (component.clone(), pool_size_for_window(*count)))
        .collect();
    let members: Vec<Vec<u32>> = chains
        .iter()
        .enumerate()
        .map(|(branch, chain)| {
            (0..chain.len())
                .map(
                    |depth| match chain.get(depth).and_then(|node| component_of(node)) {
                        Some(component) => {
                            let size = pool_sizes.get(&component).copied().unwrap_or(1);
                            raw[branch][depth] % size
                        }
                        None => 0,
                    },
                )
                .collect()
        })
        .collect();
    (members, pool_sizes)
}

/// Emit one branch STEP's Agent lowering in the assemble pass, with the invoke
/// memoized from `memo_slot`. `next_plan` is `Join` in the wavefront (the next
/// chain step is handled at the next depth; the merge runs once at the end).
#[allow(clippy::too_many_arguments)]
fn emit_branch_agent(
    body: &mut WasmFunction,
    indices: &DirectCoreFunctionIndices,
    static_data: &DirectCoreStaticData,
    track_events: bool,
    variables: DirectVariables<'_>,
    branch: &BranchAgent<'_>,
    next_plan: &DirectRunPlan,
    memo_slot: Option<u32>,
    data_ptr_local: u32,
    data_len_local: u32,
    steps_ptr_local: u32,
    steps_len_local: u32,
    source_ptr_local: u32,
    source_len_local: u32,
    output_ptr_local: u32,
    output_len_local: u32,
    route_ptr_local: u32,
    route_len_local: u32,
    workflow_log_kind: &DirectDataSegment,
    workflow_error_kind: &DirectDataSegment,
    failure_target: Option<DirectFailureTarget>,
    handled_target: Option<DirectHandledTarget>,
) {
    // A branch agent's error route (a future's, a `wf/try`'s) ends where the agent's own
    // success does: the route's handler runs, then leaves this block, and the branch is done.
    let routed = branch.error_plan.is_some();
    let (failure_target, handled_target) = if routed {
        body.instruction(&Instruction::Block(BlockType::Empty));
        (
            failure_target.map(|target| target.nested(1)),
            Some(DirectHandledTarget { branch_depth: 0 }),
        )
    } else {
        (failure_target, handled_target)
    };
    emit_agent_plan(
        body,
        indices,
        static_data,
        track_events,
        variables,
        branch.step_id,
        branch.agent_id,
        branch.agent_component_id,
        branch.input_mapping_id,
        // Durable branches replay via the standard durable block; the launch gate
        // (below) prevents a replay double-fire. The durable key ignores
        // source.steps, so it matches across launch (fan-out source) and assemble
        // (sibling-accumulating source).
        branch.durable_checkpoint,
        // A breakpointed branch agent is routed to the suspending assemble pass and
        // its pass-1 async launch is skipped (`emit_concurrent_branches`), so the
        // slot is empty here and `emit_agent_plan` runs a BLOCKING invoke with the
        // breakpoint emitted first — pause-before-run semantics, no resume double-fire.
        branch.breakpoint,
        // Concurrent branch eligibility requires zero retries: a retrying
        // branch is excluded from the pool above and runs on the sequential
        // lowering, which parks its backoff durably.
        branch.max_retries,
        branch.retry_delay_ms,
        branch.rate_limit_budget_ms,
        next_plan,
        branch.error_plan,
        data_ptr_local,
        data_len_local,
        steps_ptr_local,
        steps_len_local,
        source_ptr_local,
        source_len_local,
        output_ptr_local,
        output_len_local,
        route_ptr_local,
        route_len_local,
        workflow_log_kind,
        workflow_error_kind,
        failure_target,
        handled_target,
        indices.stdlib_agent_output,
        memo_slot,
    );
    if routed {
        body.instruction(&Instruction::End);
    }
}

/// T2.1 gate: every branch is a chain of async Agent nodes (which interleave) and/or
/// SYNC steps (Log/Filter/SwitchValue/GroupBy, which run inline in the drive loop) —
/// the shapes the intra-invocation scheduler handles. Composites (which may open a
/// NESTED parallel window that would clobber the scheduler's live SLOTS/PENDING/WS
/// locals) and suspending nodes stay on the depth-wavefront; T2.1c/T2.2 widen to
/// them. Requires non-workflow-agent targets.
fn schedulable_branches(static_data: &DirectCoreStaticData, branches: &[DirectRunPlan]) -> bool {
    branches
        .iter()
        .all(|b| is_schedulable_branch(static_data, b))
}

/// Whether a SINGLE branch is a schedulable chain — async Agents (which interleave)
/// and/or sync steps (Log/Filter/SwitchValue/GroupBy, run inline in the drive loop),
/// with no composite (which may open a nested window) or suspension. Used to PARTITION
/// a mixed fan-out (T2.2a): the schedulable branches run through the scheduler to
/// completion first, then the rest (composites/suspensions) run through the wavefront —
/// so a schedulable sibling finishes before any suspending branch hard-returns.
fn is_schedulable_branch(static_data: &DirectCoreStaticData, branch: &DirectRunPlan) -> bool {
    let chain = branch_chain(branch);
    !chain.is_empty()
        && chain.iter().all(|node| {
            // A breakpointed node is a suspension point; the scheduler can't suspend
            // mid-drive-loop, so exclude the branch → it runs through the wavefront
            // (assemble-last), which handles the inline breakpoint-pause.
            !node_has_breakpoint(node)
                && match node {
                    DirectRunPlan::Agent {
                        agent_id,
                        operation_scoped,
                        ..
                    } => !static_data.agent_is_workflow_agent(*agent_id) && !operation_scoped,
                    DirectRunPlan::Log { .. }
                    | DirectRunPlan::Filter { .. }
                    | DirectRunPlan::SwitchValue { .. }
                    | DirectRunPlan::BindExpr { .. }
                    | DirectRunPlan::GroupBy { .. } => true,
                    _ => false,
                }
        })
}

/// Whether a chain node is an async Agent (launched into a slot) vs a sync step
/// (run inline in the drive loop). Composites/suspensions never reach the scheduler
/// (`schedulable_branches`).
fn is_async_agent_node(node: &DirectRunPlan) -> bool {
    matches!(node, DirectRunPlan::Agent { .. })
}

/// T2.1 intra-invocation per-branch segment scheduler (docs §4.3.1). Each branch is
/// a pure async-Agent chain driven by its own CURSOR + drive STATE
/// (NEEDS_LAUNCH → PENDING → NEEDS_ASSEMBLE → DONE) in its slot. Unlike the
/// depth-wavefront (which drains ALL of a depth before any branch advances), this
/// launches every runnable branch's current node, then `waitable-set.wait`s for ANY
/// to settle and advances only that branch — so a fast branch races ahead of a slow
/// sibling instead of lock-stepping by depth. Assemble is the memoized Agent
/// lowering, sequential-identical by construction. Durability, retries, and pooling
/// carry over from the wavefront (per-branch launch gate; retries in assemble).
#[allow(clippy::too_many_arguments)]
fn emit_branch_scheduler(
    body: &mut WasmFunction,
    indices: &DirectCoreFunctionIndices,
    static_data: &DirectCoreStaticData,
    track_events: bool,
    variables: DirectVariables<'_>,
    branches: &[DirectRunPlan],
    data_ptr_local: u32,
    data_len_local: u32,
    steps_ptr_local: u32,
    steps_len_local: u32,
    source_ptr_local: u32,
    source_len_local: u32,
    output_ptr_local: u32,
    output_len_local: u32,
    route_ptr_local: u32,
    route_len_local: u32,
    workflow_log_kind: &DirectDataSegment,
    workflow_error_kind: &DirectDataSegment,
    failure_target: Option<DirectFailureTarget>,
    handled_target: Option<DirectHandledTarget>,
) {
    let ws_new = indices
        .waitable_set_new
        .expect("scheduler imports waitable builtins");
    let waitable_join = indices
        .waitable_join
        .expect("scheduler imports waitable builtins");
    let subtask_drop = indices
        .subtask_drop
        .expect("scheduler imports waitable builtins");

    let chains: Vec<Vec<&DirectRunPlan>> = branches.iter().map(branch_chain).collect();
    let (members, _pools) = plan_branch_pools(&chains);
    let k = branches.len();
    let join = DirectRunPlan::Join;
    let slots_bytes = k as i32 * DIRECT_PSPLIT_SLOT_STRIDE;

    // Allocate K slots (align8, zero-filled → cursor 0 / SCHED NEEDS_LAUNCH).
    body.instruction(&Instruction::GlobalGet(0));
    body.instruction(&Instruction::I32Const(7));
    body.instruction(&Instruction::I32Add);
    body.instruction(&Instruction::I32Const(-8));
    body.instruction(&Instruction::I32And);
    body.instruction(&Instruction::LocalSet(DIRECT_PSPLIT_SLOTS_LOCAL));
    body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_SLOTS_LOCAL));
    body.instruction(&Instruction::I32Const(slots_bytes));
    body.instruction(&Instruction::I32Add);
    body.instruction(&Instruction::GlobalSet(0));
    body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_SLOTS_LOCAL));
    body.instruction(&Instruction::I32Const(0));
    body.instruction(&Instruction::I32Const(slots_bytes));
    body.instruction(&Instruction::MemoryFill(0));

    body.instruction(&Instruction::Call(ws_new));
    body.instruction(&Instruction::LocalSet(DIRECT_PSPLIT_WS_LOCAL));
    body.instruction(&Instruction::I32Const(0));
    body.instruction(&Instruction::LocalSet(DIRECT_PSPLIT_PENDING_LOCAL));
    body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_SLOTS_LOCAL));
    body.instruction(&Instruction::I32Const(slots_bytes));
    body.instruction(&Instruction::I32Add);
    super::cooperative_wait::emit_window_open(body);
    super::cooperative_wait::emit_poll_before_call(body, indices);

    // Capture errors at the window boundary, so branching to an outer handler
    // cannot bypass peer cancellation and lifecycle-deferral release.
    let outer_failure_target = failure_target;
    let failure_target = Some(DirectFailureTarget::StepError { branch_depth: 0 });
    let handled_target = handled_target.map(|target| target.nested(1));
    super::step_error::push_step_error_frame(body);
    body.instruction(&Instruction::I32Const(0));
    body.instruction(&Instruction::LocalSet(super::DIRECT_STEP_ERROR_FLAG_LOCAL));
    body.instruction(&Instruction::Block(BlockType::Empty));

    // ── SCHEDULER LOOP ────────────────────────────────────────────────────────
    body.instruction(&Instruction::Block(BlockType::Empty)); // $sched_done
    body.instruction(&Instruction::Loop(BlockType::Empty)); // $sched

    // DRIVE pass: run every runnable branch forward to its next PENDING (or DONE).
    for (b, chain) in chains.iter().enumerate() {
        let l = chain.len();
        // slot ptr for branch b -> LAUNCH.
        body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_SLOTS_LOCAL));
        body.instruction(&Instruction::I32Const(b as i32 * DIRECT_PSPLIT_SLOT_STRIDE));
        body.instruction(&Instruction::I32Add);
        body.instruction(&Instruction::LocalSet(DIRECT_PSPLIT_LAUNCH_LOCAL));

        body.instruction(&Instruction::Block(BlockType::Empty)); // $drive_done (L0)
        body.instruction(&Instruction::Loop(BlockType::Empty)); // $drive (L1)
        super::cooperative_wait::emit_window_deadline_boundary(
            body,
            indices,
            failure_target.map(|target| target.nested(4)),
        );

        // if SCHED == NEEDS_LAUNCH: launch node[cursor].
        body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_LAUNCH_LOCAL));
        body.instruction(&Instruction::I32Load(slot_mem(
            DIRECT_PSPLIT_SLOT_SCHED_OFFSET,
        )));
        body.instruction(&Instruction::I32Const(SCHED_NEEDS_LAUNCH));
        body.instruction(&Instruction::I32Eq);
        body.instruction(&Instruction::If(BlockType::Empty)); // L2
        for (j, node) in chain.iter().enumerate() {
            body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_LAUNCH_LOCAL));
            body.instruction(&Instruction::I32Load(slot_mem(
                DIRECT_PSPLIT_SLOT_CURSOR_OFFSET,
            )));
            body.instruction(&Instruction::I32Const(j as i32));
            body.instruction(&Instruction::I32Eq);
            body.instruction(&Instruction::If(BlockType::Empty)); // L3
            if is_async_agent_node(node) {
                emit_branch_launch(
                    body,
                    indices,
                    static_data,
                    &branch_agent(node),
                    b as i32,
                    members[b][j],
                    waitable_join,
                    source_ptr_local,
                    source_len_local,
                    output_ptr_local,
                    output_len_local,
                    route_ptr_local,
                    route_len_local,
                    Some(DIRECT_PSPLIT_TIMERS_FIRED_LOCAL),
                    failure_target.map(|target| target.nested(6)),
                );
            } else {
                // Sync step: run it inline (blocking), then fall through the eager
                // path (TIMERS_FIRED=0 → NEEDS_ASSEMBLE → cursor++). Re-establish the
                // slot ptr afterwards — the dispatcher reuses scratch locals.
                let single = with_next_join(node);
                emit_run_plan_mapping(
                    body,
                    indices,
                    static_data,
                    track_events,
                    variables,
                    &single,
                    data_ptr_local,
                    data_len_local,
                    steps_ptr_local,
                    steps_len_local,
                    source_ptr_local,
                    source_len_local,
                    output_ptr_local,
                    output_len_local,
                    route_ptr_local,
                    route_len_local,
                    workflow_log_kind,
                    workflow_error_kind,
                    failure_target.map(|target| target.nested(6)),
                    handled_target.map(|target| target.nested(6)),
                );
                body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_SLOTS_LOCAL));
                body.instruction(&Instruction::I32Const(b as i32 * DIRECT_PSPLIT_SLOT_STRIDE));
                body.instruction(&Instruction::I32Add);
                body.instruction(&Instruction::LocalSet(DIRECT_PSPLIT_LAUNCH_LOCAL));
                body.instruction(&Instruction::I32Const(0));
                body.instruction(&Instruction::LocalSet(DIRECT_PSPLIT_TIMERS_FIRED_LOCAL));
            }
            body.instruction(&Instruction::End); // L3
        }
        // pending? -> SCHED=PENDING, br $drive_done (Br 3: If pending, If NEEDS_LAUNCH, Loop, Block).
        body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_TIMERS_FIRED_LOCAL));
        body.instruction(&Instruction::If(BlockType::Empty)); // L3
        body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_LAUNCH_LOCAL));
        body.instruction(&Instruction::I32Const(SCHED_PENDING));
        body.instruction(&Instruction::I32Store(slot_mem(
            DIRECT_PSPLIT_SLOT_SCHED_OFFSET,
        )));
        body.instruction(&Instruction::Br(3)); // -> $drive_done
        body.instruction(&Instruction::End); // L3
        // eager/skip -> SCHED=NEEDS_ASSEMBLE, continue $drive (Br 1: If NEEDS_LAUNCH, Loop).
        body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_LAUNCH_LOCAL));
        body.instruction(&Instruction::I32Const(SCHED_NEEDS_ASSEMBLE));
        body.instruction(&Instruction::I32Store(slot_mem(
            DIRECT_PSPLIT_SLOT_SCHED_OFFSET,
        )));
        // Observational: an eager return (or a skipped launch) settles here, with
        // no `waitable-set.wait`. Stamp settle so an eager Agent carries a valid —
        // if tiny — interval; a skipped launch left LAUNCH_TS 0, so it still falls
        // back to assemble timing regardless.
        emit_stamp_slot_ts(
            body,
            indices,
            DIRECT_PSPLIT_LAUNCH_LOCAL,
            DIRECT_PSPLIT_SLOT_SETTLE_TS_OFFSET,
        );
        body.instruction(&Instruction::Br(1)); // -> $drive (continue)
        body.instruction(&Instruction::End); // L2 (if NEEDS_LAUNCH)

        // if SCHED == NEEDS_ASSEMBLE: assemble node[cursor], advance.
        body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_LAUNCH_LOCAL));
        body.instruction(&Instruction::I32Load(slot_mem(
            DIRECT_PSPLIT_SLOT_SCHED_OFFSET,
        )));
        body.instruction(&Instruction::I32Const(SCHED_NEEDS_ASSEMBLE));
        body.instruction(&Instruction::I32Eq);
        body.instruction(&Instruction::If(BlockType::Empty)); // L2
        for (j, node) in chain.iter().enumerate() {
            // Sync nodes already ran inline in NEEDS_LAUNCH; NEEDS_ASSEMBLE only
            // advances the cursor past them (below), so no dispatch arm is emitted.
            if !is_async_agent_node(node) {
                continue;
            }
            body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_LAUNCH_LOCAL));
            body.instruction(&Instruction::I32Load(slot_mem(
                DIRECT_PSPLIT_SLOT_CURSOR_OFFSET,
            )));
            body.instruction(&Instruction::I32Const(j as i32));
            body.instruction(&Instruction::I32Eq);
            body.instruction(&Instruction::If(BlockType::Empty)); // L3
            emit_branch_agent(
                body,
                indices,
                static_data,
                track_events,
                variables,
                &branch_agent(node),
                &join,
                Some(DIRECT_PSPLIT_LAUNCH_LOCAL),
                data_ptr_local,
                data_len_local,
                steps_ptr_local,
                steps_len_local,
                source_ptr_local,
                source_len_local,
                output_ptr_local,
                output_len_local,
                route_ptr_local,
                route_len_local,
                workflow_log_kind,
                workflow_error_kind,
                failure_target.map(|target| target.nested(6)),
                handled_target.map(|target| target.nested(6)),
            );
            body.instruction(&Instruction::End); // L3
        }
        // cursor += 1.
        body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_LAUNCH_LOCAL));
        body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_LAUNCH_LOCAL));
        body.instruction(&Instruction::I32Load(slot_mem(
            DIRECT_PSPLIT_SLOT_CURSOR_OFFSET,
        )));
        body.instruction(&Instruction::I32Const(1));
        body.instruction(&Instruction::I32Add);
        body.instruction(&Instruction::I32Store(slot_mem(
            DIRECT_PSPLIT_SLOT_CURSOR_OFFSET,
        )));
        // cursor == len? -> SCHED=DONE, br $drive_done (Br 3).
        body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_LAUNCH_LOCAL));
        body.instruction(&Instruction::I32Load(slot_mem(
            DIRECT_PSPLIT_SLOT_CURSOR_OFFSET,
        )));
        body.instruction(&Instruction::I32Const(l as i32));
        body.instruction(&Instruction::I32GeU);
        body.instruction(&Instruction::If(BlockType::Empty)); // L3
        body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_LAUNCH_LOCAL));
        body.instruction(&Instruction::I32Const(SCHED_DONE));
        body.instruction(&Instruction::I32Store(slot_mem(
            DIRECT_PSPLIT_SLOT_SCHED_OFFSET,
        )));
        body.instruction(&Instruction::Br(3)); // -> $drive_done
        body.instruction(&Instruction::End); // L3
        // more nodes -> SCHED=NEEDS_LAUNCH, continue $drive (Br 1).
        body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_LAUNCH_LOCAL));
        body.instruction(&Instruction::I32Const(SCHED_NEEDS_LAUNCH));
        body.instruction(&Instruction::I32Store(slot_mem(
            DIRECT_PSPLIT_SLOT_SCHED_OFFSET,
        )));
        body.instruction(&Instruction::Br(1)); // -> $drive (continue)
        body.instruction(&Instruction::End); // L2 (if NEEDS_ASSEMBLE)

        // SCHED is PENDING or DONE -> nothing to drive; exit (Br 1: Loop, then Block).
        body.instruction(&Instruction::Br(1)); // -> $drive_done
        body.instruction(&Instruction::End); // L1 Loop $drive
        body.instruction(&Instruction::End); // L0 Block $drive_done
    }

    // All branches PENDING or DONE now. If none PENDING -> everyone DONE -> break.
    body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_PENDING_LOCAL));
    body.instruction(&Instruction::I32Eqz);
    body.instruction(&Instruction::BrIf(1)); // -> $sched_done (Br 1: Loop $sched, Block $sched_done)

    // Poll without publishing terminal state while peer calls remain active.
    super::cooperative_wait::emit_scoped_window_wait(
        body,
        indices,
        failure_target.map(|target| target.nested(2)),
    );
    // Only a settled subtask advances a branch.
    body.instruction(&Instruction::I32Const(DIRECT_PSPLIT_EVENT_OFFSET + 4));
    body.instruction(&Instruction::I32Load(mem32()));
    body.instruction(&Instruction::I32Const(SUBTASK_RETURNED));
    body.instruction(&Instruction::I32Eq);
    body.instruction(&Instruction::If(BlockType::Empty));
    // handle = event.handle; drop the subtask; PENDING -= 1.
    body.instruction(&Instruction::I32Const(DIRECT_PSPLIT_EVENT_OFFSET));
    body.instruction(&Instruction::I32Load(mem32()));
    body.instruction(&Instruction::LocalSet(DIRECT_PSPLIT_CHUNK_START_LOCAL));
    body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_CHUNK_START_LOCAL));
    body.instruction(&Instruction::Call(subtask_drop));
    body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_PENDING_LOCAL));
    body.instruction(&Instruction::I32Const(1));
    body.instruction(&Instruction::I32Sub);
    body.instruction(&Instruction::LocalSet(DIRECT_PSPLIT_PENDING_LOCAL));
    // Match the settled handle to its PENDING branch -> mark NEEDS_ASSEMBLE.
    for b in 0..k {
        body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_SLOTS_LOCAL));
        body.instruction(&Instruction::I32Const(b as i32 * DIRECT_PSPLIT_SLOT_STRIDE));
        body.instruction(&Instruction::I32Add);
        body.instruction(&Instruction::LocalSet(DIRECT_PSPLIT_ROUND_CURSOR_LOCAL));
        body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_ROUND_CURSOR_LOCAL));
        body.instruction(&Instruction::I32Load(slot_mem(
            DIRECT_PSPLIT_SLOT_SUBTASK_OFFSET,
        )));
        body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_CHUNK_START_LOCAL));
        body.instruction(&Instruction::I32Eq);
        body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_ROUND_CURSOR_LOCAL));
        body.instruction(&Instruction::I32Load(slot_mem(
            DIRECT_PSPLIT_SLOT_SCHED_OFFSET,
        )));
        body.instruction(&Instruction::I32Const(SCHED_PENDING));
        body.instruction(&Instruction::I32Eq);
        body.instruction(&Instruction::I32And);
        body.instruction(&Instruction::If(BlockType::Empty));
        body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_ROUND_CURSOR_LOCAL));
        body.instruction(&Instruction::I32Const(SCHED_NEEDS_ASSEMBLE));
        body.instruction(&Instruction::I32Store(slot_mem(
            DIRECT_PSPLIT_SLOT_SCHED_OFFSET,
        )));
        // Observational: this is the real settle moment for the matched branch —
        // its subtask just returned from `waitable-set.wait`. Pair with the launch
        // stamp for the true overlapping interval (retptr is free scratch here).
        emit_stamp_slot_ts(
            body,
            indices,
            DIRECT_PSPLIT_ROUND_CURSOR_LOCAL,
            DIRECT_PSPLIT_SLOT_SETTLE_TS_OFFSET,
        );
        body.instruction(&Instruction::End);
    }
    super::cooperative_wait::emit_forget_returned(body, indices);
    body.instruction(&Instruction::End); // if SUBTASK_RETURNED

    body.instruction(&Instruction::Br(0)); // continue $sched
    body.instruction(&Instruction::End); // Loop $sched
    body.instruction(&Instruction::End); // Block $sched_done

    super::cooperative_wait::emit_window_close(body, indices);

    super::cooperative_wait::emit_window_boundary(body, indices);
    body.instruction(&Instruction::End); // error capture

    body.instruction(&Instruction::LocalGet(super::DIRECT_STEP_ERROR_FLAG_LOCAL));
    body.instruction(&Instruction::LocalSet(DIRECT_PSPLIT_TIMERS_FIRED_LOCAL));
    body.instruction(&Instruction::LocalGet(super::DIRECT_STEP_ERROR_PTR_LOCAL));
    body.instruction(&Instruction::LocalSet(route_ptr_local));
    body.instruction(&Instruction::LocalGet(super::DIRECT_STEP_ERROR_LEN_LOCAL));
    body.instruction(&Instruction::LocalSet(route_len_local));
    super::step_error::pop_step_error_frame(body);
    body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_TIMERS_FIRED_LOCAL));
    body.instruction(&Instruction::If(BlockType::Empty));
    super::cooperative_wait::emit_window_unwind(body, indices);
    if let Some(target) = outer_failure_target {
        super::split::emit_split_append_error_payload_and_continue(
            body,
            indices,
            target.nested(1),
            route_ptr_local,
            route_len_local,
        );
    } else {
        super::emit_runtime_fail_return(body, indices, route_ptr_local, route_len_local);
    }
    body.instruction(&Instruction::End);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_parallel_branches(
    body: &mut WasmFunction,
    indices: &DirectCoreFunctionIndices,
    static_data: &DirectCoreStaticData,
    track_events: bool,
    variables: DirectVariables<'_>,
    branches: &[DirectRunPlan],
    merge_plan: &DirectRunPlan,
    data_ptr_local: u32,
    data_len_local: u32,
    steps_ptr_local: u32,
    steps_len_local: u32,
    source_ptr_local: u32,
    source_len_local: u32,
    output_ptr_local: u32,
    output_len_local: u32,
    route_ptr_local: u32,
    route_len_local: u32,
    workflow_log_kind: &DirectDataSegment,
    workflow_error_kind: &DirectDataSegment,
    failure_target: Option<DirectFailureTarget>,
    handled_target: Option<DirectHandledTarget>,
) {
    // The concurrent machinery (the T2.1 scheduler and the depth-wavefront) launches
    // async agent invokes and needs the CM-async waitable builtins, imported ONLY when
    // a concurrent branch pool has ≥1 agent (`parallel_agent_pools`). A group whose
    // branches carry no agent to overlap — pure sync (Log/Filter/Delay/…), a
    // workflow-agent branch — linearises instead: the exact
    // instruction stream, no window, no builtins. Gating every concurrent emit on
    // `branch_group_runs_concurrently` keeps the emit path in lockstep with the import
    // gate (a mismatch made a pure-sync diamond ask for builtins never imported).
    if branch_group_runs_concurrently(static_data, branches)
        && schedulable_branches(static_data, branches)
    {
        // T2.1: every branch is a schedulable chain → the yield-granular scheduler.
        emit_branch_scheduler(
            body,
            indices,
            static_data,
            track_events,
            variables,
            branches,
            data_ptr_local,
            data_len_local,
            steps_ptr_local,
            steps_len_local,
            source_ptr_local,
            source_len_local,
            output_ptr_local,
            output_len_local,
            route_ptr_local,
            route_len_local,
            workflow_log_kind,
            workflow_error_kind,
            failure_target,
            handled_target,
        );
    } else {
        // T2.2a — cross-suspension progress. PARTITION a mixed fan-out: run the
        // SCHEDULABLE branches (pure Agent/sync chains) through the scheduler FIRST,
        // to completion, so they checkpoint before any suspending/composite branch in
        // `rest` hard-returns at its wait. Independent branches carry no
        // graph-specified order, so ordering one group before the other is correct;
        // the payoff over the wavefront (T2.0) is that a schedulable sibling finishes
        // ALL its steps before the instance suspends, instead of parking its
        // post-suspend depths. When `sched` is empty this is exactly the prior path.
        let sched: Vec<DirectRunPlan> = branches
            .iter()
            .filter(|b| is_schedulable_branch(static_data, b))
            .cloned()
            .collect();
        // Only a `sched` group that actually carries an agent goes through the
        // scheduler (which imports the waitable builtins); a schedulable-but-agentless
        // group (e.g. Log/Filter-only branches) linearises like the `rest` fallback.
        if branch_group_runs_concurrently(static_data, &sched) {
            emit_branch_scheduler(
                body,
                indices,
                static_data,
                track_events,
                variables,
                &sched,
                data_ptr_local,
                data_len_local,
                steps_ptr_local,
                steps_len_local,
                source_ptr_local,
                source_len_local,
                output_ptr_local,
                output_len_local,
                route_ptr_local,
                route_len_local,
                workflow_log_kind,
                workflow_error_kind,
                failure_target,
                handled_target,
            );
        } else {
            for branch in &sched {
                body.instruction(&Instruction::Block(BlockType::Empty));
                emit_run_plan_mapping(
                    body,
                    indices,
                    static_data,
                    track_events,
                    variables,
                    branch,
                    data_ptr_local,
                    data_len_local,
                    steps_ptr_local,
                    steps_len_local,
                    source_ptr_local,
                    source_len_local,
                    output_ptr_local,
                    output_len_local,
                    route_ptr_local,
                    route_len_local,
                    workflow_log_kind,
                    workflow_error_kind,
                    failure_target.map(|target| target.nested(1)),
                    // A handled failure (a `wf/try`'s, a future's) ends this branch,
                    // and the next one runs.
                    Some(DirectHandledTarget { branch_depth: 0 }),
                );
                body.instruction(&Instruction::End);
            }
        }
        let rest: Vec<DirectRunPlan> = branches
            .iter()
            .filter(|b| !is_schedulable_branch(static_data, b))
            .cloned()
            .collect();
        if branch_group_runs_concurrently(static_data, &rest) {
            emit_concurrent_branches(
                body,
                indices,
                static_data,
                track_events,
                variables,
                &rest,
                data_ptr_local,
                data_len_local,
                steps_ptr_local,
                steps_len_local,
                source_ptr_local,
                source_len_local,
                output_ptr_local,
                output_len_local,
                route_ptr_local,
                route_len_local,
                workflow_log_kind,
                workflow_error_kind,
                failure_target,
                handled_target,
            );
        } else {
            // Sequential fallback: the exact linearised instruction stream — each
            // branch's FULL chain in order (no window, no memo), then the merge.
            // Child runs that head their branches start first, together, so a
            // branch that parks on its child does not hold its siblings' back.
            emit_child_run_prestart(
                body,
                indices,
                static_data,
                &rest,
                source_ptr_local,
                source_len_local,
                output_ptr_local,
                output_len_local,
                route_ptr_local,
                route_len_local,
            );
            for branch in &rest {
                body.instruction(&Instruction::Block(BlockType::Empty));
                emit_run_plan_mapping(
                    body,
                    indices,
                    static_data,
                    track_events,
                    variables,
                    branch,
                    data_ptr_local,
                    data_len_local,
                    steps_ptr_local,
                    steps_len_local,
                    source_ptr_local,
                    source_len_local,
                    output_ptr_local,
                    output_len_local,
                    route_ptr_local,
                    route_len_local,
                    workflow_log_kind,
                    workflow_error_kind,
                    failure_target.map(|target| target.nested(1)),
                    // A handled failure (a `wf/try`'s, a future's) ends this branch,
                    // and the next one runs.
                    Some(DirectHandledTarget { branch_depth: 0 }),
                );
                body.instruction(&Instruction::End);
            }
        }
    }

    // Shared continuation: emitted ONCE, at the base block depth (all branches
    // reached their `Join`), exactly like `Conditional`/`SwitchRoute`.
    emit_run_plan_mapping(
        body,
        indices,
        static_data,
        track_events,
        variables,
        merge_plan,
        data_ptr_local,
        data_len_local,
        steps_ptr_local,
        steps_len_local,
        source_ptr_local,
        source_len_local,
        output_ptr_local,
        output_len_local,
        route_ptr_local,
        route_len_local,
        workflow_log_kind,
        workflow_error_kind,
        failure_target,
        handled_target,
    );
}

/// The child-run Agents that head their branches, when two or more do: a
/// head that never retries and has no breakpoint, so its call site starts
/// the child it will read (attempt 1) with nothing to pause for first.
fn child_run_heads<'a>(
    static_data: &DirectCoreStaticData,
    branches: &'a [DirectRunPlan],
) -> Vec<BranchAgent<'a>> {
    let heads: Vec<BranchAgent<'a>> = branches
        .iter()
        .filter(|branch| matches!(branch, DirectRunPlan::Agent { .. }))
        .map(branch_agent)
        .filter(|head| {
            static_data.agent_child_run(head.agent_id).is_some()
                && head.max_retries == 0
                && !head.breakpoint
        })
        .collect();
    if heads.len() < 2 { Vec::new() } else { heads }
}

/// Start the child run of every branch's child-run head before the branches
/// run in turn. Each start is the call site's own (its durable key, attempt
/// 1 and deadline), so the branch's call later finds the same child and
/// reads its outcome; one that already ended is released here and read
/// there. A head whose result is checkpointed, or whose input does not
/// prepare, is left to its branch, which reports any error.
#[allow(clippy::too_many_arguments)]
fn emit_child_run_prestart(
    body: &mut WasmFunction,
    indices: &DirectCoreFunctionIndices,
    static_data: &DirectCoreStaticData,
    branches: &[DirectRunPlan],
    source_ptr_local: u32,
    source_len_local: u32,
    input_ptr_local: u32,
    input_len_local: u32,
    scratch_ptr_local: u32,
    scratch_len_local: u32,
) {
    let (key_ptr, key_len) = (
        super::DIRECT_WAIT_SIGNAL_ID_PTR_LOCAL,
        super::DIRECT_WAIT_SIGNAL_ID_LEN_LOCAL,
    );
    let deadline = super::DIRECT_WAIT_DEADLINE_MS_LOCAL;
    for head in child_run_heads(static_data, branches) {
        let binding = static_data
            .agent_child_run(head.agent_id)
            .expect("a child-run head has a binding");
        body.instruction(&Instruction::Block(BlockType::Empty)); // $skip
        let skip_on_error = |body: &mut WasmFunction| {
            load_retptr_tag(body);
            body.instruction(&Instruction::BrIf(0));
        };

        // key = agent-cache-key(agent, source); it ignores `source.steps`, so
        // it is the key the branch computes after its siblings ran.
        body.instruction(&Instruction::I32Const(head.agent_id as i32));
        body.instruction(&Instruction::LocalGet(source_ptr_local));
        body.instruction(&Instruction::LocalGet(source_len_local));
        push_retptr_arg(body);
        body.instruction(&Instruction::Call(indices.stdlib_agent_cache_key));
        skip_on_error(body);
        load_retptr_list(body, key_ptr, key_len);
        if head.durable_checkpoint {
            body.instruction(&Instruction::LocalGet(key_ptr));
            body.instruction(&Instruction::LocalGet(key_len));
            super::checkpoint::emit_get_checkpoint(body, indices);
            emit_get_checkpoint_has_value(body);
            body.instruction(&Instruction::BrIf(0)); // HIT -> done before
        }

        // input = apply-mapping(mapping, source), validated as the branch will.
        body.instruction(&Instruction::I32Const(head.input_mapping_id as i32));
        body.instruction(&Instruction::LocalGet(source_ptr_local));
        body.instruction(&Instruction::LocalGet(source_len_local));
        push_retptr_arg(body);
        body.instruction(&Instruction::Call(indices.stdlib_apply_mapping));
        skip_on_error(body);
        load_retptr_list(body, input_ptr_local, input_len_local);
        body.instruction(&Instruction::I32Const(head.agent_id as i32));
        body.instruction(&Instruction::LocalGet(input_ptr_local));
        body.instruction(&Instruction::LocalGet(input_len_local));
        push_retptr_arg(body);
        body.instruction(&Instruction::Call(indices.stdlib_agent_validate_input));
        skip_on_error(body);
        load_retptr_list(body, scratch_ptr_local, scratch_len_local);
        body.instruction(&Instruction::LocalGet(scratch_len_local));
        body.instruction(&Instruction::BrIf(0));

        super::agent_invoke::emit_child_run_deadline(
            body,
            indices,
            static_data,
            head.agent_id,
            deadline,
        );
        super::agent_invoke::emit_child_run_call(
            body,
            indices,
            binding,
            (input_ptr_local, input_len_local),
            (key_ptr, key_len),
            None,
            Some(deadline),
            super::agent_invoke::ChildRunFlags::Const(0),
        );
        body.instruction(&Instruction::End);
    }
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::needless_range_loop)] // depth indexes chains, members, and slot offsets in parallel
fn emit_concurrent_branches(
    body: &mut WasmFunction,
    indices: &DirectCoreFunctionIndices,
    static_data: &DirectCoreStaticData,
    track_events: bool,
    variables: DirectVariables<'_>,
    branches: &[DirectRunPlan],
    data_ptr_local: u32,
    data_len_local: u32,
    steps_ptr_local: u32,
    steps_len_local: u32,
    source_ptr_local: u32,
    source_len_local: u32,
    output_ptr_local: u32,
    output_len_local: u32,
    route_ptr_local: u32,
    route_len_local: u32,
    workflow_log_kind: &DirectDataSegment,
    workflow_error_kind: &DirectDataSegment,
    failure_target: Option<DirectFailureTarget>,
    handled_target: Option<DirectHandledTarget>,
) {
    let ws_new = indices
        .waitable_set_new
        .expect("parallel-branch compiles import the waitable builtins");
    let waitable_join = indices
        .waitable_join
        .expect("parallel-branch compiles import the waitable builtins");
    let subtask_drop = indices
        .subtask_drop
        .expect("parallel-branch compiles import the waitable builtins");

    // Walk each branch into its chain (Agents + sync steps) and assign per-depth
    // pool members (Agent nodes only).
    let chains: Vec<Vec<&DirectRunPlan>> = branches.iter().map(branch_chain).collect();
    let (members, _pool_sizes) = plan_branch_pools(&chains);
    let max_depth = chains.iter().map(Vec::len).max().unwrap_or(0);

    let branch_count = branches.len() as i32;
    let slots_bytes = branch_count * DIRECT_PSPLIT_SLOT_STRIDE;

    // slots = bump(align8(global0), branch_count * STRIDE), zero-filled — K slots
    // (one per branch), REUSED each depth of the wavefront. The slot retptrs
    // receive canonical-ABI stores that require natural alignment, so the base is
    // aligned to 8 off the byte-granular bump pointer.
    body.instruction(&Instruction::GlobalGet(0));
    body.instruction(&Instruction::I32Const(7));
    body.instruction(&Instruction::I32Add);
    body.instruction(&Instruction::I32Const(-8));
    body.instruction(&Instruction::I32And);
    body.instruction(&Instruction::LocalSet(DIRECT_PSPLIT_SLOTS_LOCAL));
    body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_SLOTS_LOCAL));
    body.instruction(&Instruction::I32Const(slots_bytes));
    body.instruction(&Instruction::I32Add);
    body.instruction(&Instruction::GlobalSet(0));
    body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_SLOTS_LOCAL));
    body.instruction(&Instruction::I32Const(0));
    body.instruction(&Instruction::I32Const(slots_bytes));
    body.instruction(&Instruction::MemoryFill(0));

    // ── DEPTH-WAVEFRONT ──────────────────────────────────────────────────────
    // At each depth, launch → drain → assemble the depth-d step of every branch
    // that still has one. Assemble runs each step with `next = Join` (the next
    // chain step is handled at the next depth) and MEMOIZES its invoke; its output
    // lands in the SHARED `steps` context that depth d+1 reads. A length-1 chain
    // (4a) is exactly one depth.
    let join = DirectRunPlan::Join;
    for depth in 0..max_depth {
        // Fresh waitable-set + pending for this depth; slots are reused (assemble
        // consumes each, resetting its state).
        body.instruction(&Instruction::Call(ws_new));
        body.instruction(&Instruction::LocalSet(DIRECT_PSPLIT_WS_LOCAL));
        body.instruction(&Instruction::I32Const(0));
        body.instruction(&Instruction::LocalSet(DIRECT_PSPLIT_PENDING_LOCAL));
        body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_SLOTS_LOCAL));
        body.instruction(&Instruction::I32Const(slots_bytes));
        body.instruction(&Instruction::I32Add);
        super::cooperative_wait::emit_window_open(body);
        super::cooperative_wait::emit_poll_before_call(body, indices);

        // LAUNCH depth d — only Agent steps have an async invoke; sync steps
        // (Log/Filter/…) run in assemble with no launch. A BREAKPOINTED agent is
        // NOT launched here: its slot stays empty so assemble runs a blocking invoke
        // with the breakpoint emitted first (pause-before-run). Launching it would
        // fire the agent, then the assemble breakpoint would suspend before its
        // durable checkpoint saved — re-firing the agent on resume.
        for (index, chain) in chains.iter().enumerate() {
            if let Some(node) = chain.get(depth)
                && matches!(node, DirectRunPlan::Agent { .. })
                && !node_has_breakpoint(node)
            {
                emit_branch_launch(
                    body,
                    indices,
                    static_data,
                    &branch_agent(node),
                    index as i32,
                    members[index][depth],
                    waitable_join,
                    source_ptr_local,
                    source_len_local,
                    output_ptr_local,
                    output_len_local,
                    route_ptr_local,
                    route_len_local,
                    None, // wavefront: drain-all, no per-branch pending flag
                    failure_target,
                );
            }
        }

        // DRAIN depth d.
        emit_drain_pending(body, indices, subtask_drop, failure_target);
        super::cooperative_wait::emit_window_close(body, indices);

        // ASSEMBLE depth d in TWO passes: non-suspending nodes first, then
        // suspending nodes (Wait/durable-Delay) last — so every sibling at this
        // depth has checkpointed before an inline suspend exits the instance, and
        // the resume replay never re-fires them. Agent steps consume their memoized
        // slot; everything else runs through the dispatcher one step only
        // (`next = Join`), updating the shared context depth d+1 reads.
        for suspending_pass in [false, true] {
            for (index, chain) in chains.iter().enumerate() {
                let Some(node) = chain.get(depth) else {
                    continue;
                };
                if is_suspending_node(node) != suspending_pass {
                    continue;
                }
                super::cooperative_wait::emit_window_deadline_boundary(
                    body,
                    indices,
                    failure_target,
                );
                if matches!(node, DirectRunPlan::Agent { .. }) {
                    body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_SLOTS_LOCAL));
                    body.instruction(&Instruction::I32Const(
                        index as i32 * DIRECT_PSPLIT_SLOT_STRIDE,
                    ));
                    body.instruction(&Instruction::I32Add);
                    body.instruction(&Instruction::LocalSet(DIRECT_PSPLIT_LAUNCH_LOCAL));

                    emit_branch_agent(
                        body,
                        indices,
                        static_data,
                        track_events,
                        variables,
                        &branch_agent(node),
                        &join,
                        Some(DIRECT_PSPLIT_LAUNCH_LOCAL),
                        data_ptr_local,
                        data_len_local,
                        steps_ptr_local,
                        steps_len_local,
                        source_ptr_local,
                        source_len_local,
                        output_ptr_local,
                        output_len_local,
                        route_ptr_local,
                        route_len_local,
                        workflow_log_kind,
                        workflow_error_kind,
                        failure_target,
                        handled_target,
                    );
                } else {
                    let single = with_next_join(node);
                    emit_run_plan_mapping(
                        body,
                        indices,
                        static_data,
                        track_events,
                        variables,
                        &single,
                        data_ptr_local,
                        data_len_local,
                        steps_ptr_local,
                        steps_len_local,
                        source_ptr_local,
                        source_len_local,
                        output_ptr_local,
                        output_len_local,
                        route_ptr_local,
                        route_len_local,
                        workflow_log_kind,
                        workflow_error_kind,
                        failure_target,
                        handled_target,
                    );
                }
            }
        }
        super::cooperative_wait::emit_window_boundary(body, indices);
    }
}

/// Launch one branch's async-lowered invoke into its slot. Best-effort: any input
/// preparation failure (mapping, validation, connection) skips the launch — the
/// slot stays EMPTY and assemble reproduces the exact failure through the standard
/// Agent lowering.
#[allow(clippy::too_many_arguments)]
fn emit_branch_launch(
    body: &mut WasmFunction,
    indices: &DirectCoreFunctionIndices,
    static_data: &DirectCoreStaticData,
    branch: &BranchAgent<'_>,
    index: i32,
    pool_member: u32,
    waitable_join: u32,
    source_ptr_local: u32,
    source_len_local: u32,
    output_ptr_local: u32,
    output_len_local: u32,
    route_ptr_local: u32,
    route_len_local: u32,
    // T2.1 scheduler mode: when `Some(flag)`, a PENDING launch stores its subtask
    // handle in `slot + SUBTASK_OFFSET`, bumps PENDING, and sets `flag` to 1 so the
    // driver waits for it; an EAGER/skipped launch leaves `flag` at 0 so the driver
    // assembles immediately. `None` = the wavefront's fire-and-drain-all join.
    sched_pending_flag: Option<u32>,
    failure_target: Option<DirectFailureTarget>,
) {
    super::cooperative_wait::emit_window_deadline_boundary(body, indices, failure_target);
    let component_id = pool_member_component_id(branch.agent_component_id, pool_member);
    let invoke = indices
        .agent_invoke_async(&component_id)
        .expect("parallel branch agents have matching async pool imports");
    let capability_id = static_data
        .agent_capability_id(branch.agent_id)
        .expect("parallel branch agents have static capability ids");

    // Scheduler mode: assume EAGER (flag 0) until the join proves otherwise; the
    // $skip paths (durable HIT / input error) leave it 0 so the driver assembles.
    if let Some(flag) = sched_pending_flag {
        body.instruction(&Instruction::I32Const(0));
        body.instruction(&Instruction::LocalSet(flag));
    }

    // slot_ptr = slots + index * STRIDE -> launch scratch.
    body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_SLOTS_LOCAL));
    body.instruction(&Instruction::I32Const(index * DIRECT_PSPLIT_SLOT_STRIDE));
    body.instruction(&Instruction::I32Add);
    body.instruction(&Instruction::LocalSet(DIRECT_PSPLIT_LAUNCH_LOCAL));

    body.instruction(&Instruction::Block(BlockType::Empty)); // $skip
    let skip_on_error = |body: &mut WasmFunction| {
        load_retptr_tag(body);
        body.instruction(&Instruction::BrIf(0));
    };

    // Durable: gate the launch on the step-level checkpoint. A HIT (resumed run)
    // means the agent already ran on a prior life — skip the launch so it never
    // double-fires; assemble's durable block replays the stored result. The key is
    // computed from the fan-out source, but the durable key ignores `source.steps`,
    // so it matches the assemble key despite sibling accumulation.
    if branch.durable_checkpoint {
        body.instruction(&Instruction::I32Const(branch.agent_id as i32));
        body.instruction(&Instruction::LocalGet(source_ptr_local));
        body.instruction(&Instruction::LocalGet(source_len_local));
        push_retptr_arg(body);
        body.instruction(&Instruction::Call(indices.stdlib_agent_cache_key));
        skip_on_error(body);
        load_retptr_list(body, route_ptr_local, route_len_local);
        body.instruction(&Instruction::LocalGet(route_ptr_local));
        body.instruction(&Instruction::LocalGet(route_len_local));
        super::checkpoint::emit_get_checkpoint(body, indices);
        emit_get_checkpoint_has_value(body);
        body.instruction(&Instruction::BrIf(0)); // HIT -> skip launch
    }

    // agent input = apply-mapping(mapping_id, source). All branches share the
    // fan-out point's source (each sees only its predecessors' context).
    body.instruction(&Instruction::I32Const(branch.input_mapping_id as i32));
    body.instruction(&Instruction::LocalGet(source_ptr_local));
    body.instruction(&Instruction::LocalGet(source_len_local));
    push_retptr_arg(body);
    body.instruction(&Instruction::Call(indices.stdlib_apply_mapping));
    skip_on_error(body);
    load_retptr_list(body, output_ptr_local, output_len_local);

    // agent-validate-input: a NON-EMPTY ok payload is a validation error — skip
    // (assemble reproduces it with full debug/error routing).
    body.instruction(&Instruction::I32Const(branch.agent_id as i32));
    body.instruction(&Instruction::LocalGet(output_ptr_local));
    body.instruction(&Instruction::LocalGet(output_len_local));
    push_retptr_arg(body);
    body.instruction(&Instruction::Call(indices.stdlib_agent_validate_input));
    skip_on_error(body);
    load_retptr_list(body, route_ptr_local, route_len_local);
    body.instruction(&Instruction::LocalGet(route_len_local));
    body.instruction(&Instruction::BrIf(0)); // -> $skip

    let own_deadline = static_data.agent_timeout(branch.agent_id).is_some();
    super::cooperative_wait::parallel_deadline::begin(
        body,
        indices,
        static_data,
        branch.agent_id,
        branch.step_id,
        (source_ptr_local, source_len_local),
        branch.durable_checkpoint,
        DIRECT_PSPLIT_LAUNCH_LOCAL,
    );
    if own_deadline {
        super::cooperative_wait::parallel_deadline::check_before_io(
            body,
            indices,
            DIRECT_PSPLIT_LAUNCH_LOCAL,
            0,
            failure_target.map(|t| t.nested(1)),
        );
    }

    // connection injection (in-band `_connection`); no-op when connectionless.
    if static_data.agent_has_connection(branch.agent_id) {
        body.instruction(&Instruction::I32Const(branch.agent_id as i32));
        body.instruction(&Instruction::LocalGet(source_ptr_local));
        body.instruction(&Instruction::LocalGet(source_len_local));
        push_retptr_arg(body);
        body.instruction(&Instruction::Call(indices.stdlib_agent_connection_id));
        skip_on_error(body);
        load_retptr_list(body, route_ptr_local, route_len_local);

        body.instruction(&Instruction::LocalGet(route_len_local));
        body.instruction(&Instruction::If(BlockType::Empty));
        body.instruction(&Instruction::LocalGet(route_ptr_local));
        body.instruction(&Instruction::LocalGet(route_len_local));
        super::agent_io::emit_connection_description(body, indices, own_deadline);
        if own_deadline {
            super::cooperative_wait::parallel_deadline::preparation_done(
                body,
                indices,
                DIRECT_PSPLIT_LAUNCH_LOCAL,
                1,
                failure_target.map(|t| t.nested(2)),
            );
        } else {
            super::cooperative_wait::emit_window_preparation_timeout(
                body,
                indices,
                failure_target.map(|target| target.nested(2)),
            );
        }
        load_retptr_tag(body);
        body.instruction(&Instruction::BrIf(1)); // -> $skip
        load_retptr_list(body, route_ptr_local, route_len_local);

        body.instruction(&Instruction::I32Const(branch.agent_id as i32));
        body.instruction(&Instruction::LocalGet(output_ptr_local));
        body.instruction(&Instruction::LocalGet(output_len_local));
        body.instruction(&Instruction::LocalGet(route_ptr_local));
        body.instruction(&Instruction::LocalGet(route_len_local));
        push_retptr_arg(body);
        body.instruction(&Instruction::Call(indices.stdlib_agent_connection_input));
        load_retptr_tag(body);
        body.instruction(&Instruction::BrIf(1)); // -> $skip
        load_retptr_list(body, output_ptr_local, output_len_local);
        body.instruction(&Instruction::End);
    }

    // Observational: record the wall clock at the moment this branch's async
    // invoke is launched. Paired with the settle stamp (`emit_branch_scheduler`),
    // the assemble-pass `step-debug-end` carries the true `[launched, settled]`
    // interval — which overlaps across siblings — so the timeline/replay glow
    // concurrently instead of showing the sequential assemble cascade. Stamped
    // only on the non-skip path (a durable HIT or input error leaves it 0, and
    // that branch correctly falls back to assemble timing).
    emit_stamp_slot_ts(
        body,
        indices,
        DIRECT_PSPLIT_LAUNCH_LOCAL,
        DIRECT_PSPLIT_SLOT_LAUNCH_TS_OFFSET,
    );

    super::cooperative_wait::emit_window_deadline_boundary(
        body,
        indices,
        failure_target.map(|target| target.nested(1)),
    );

    if own_deadline {
        super::cooperative_wait::parallel_deadline::check_before_io(
            body,
            indices,
            DIRECT_PSPLIT_LAUNCH_LOCAL,
            0,
            failure_target.map(|t| t.nested(1)),
        );
    }

    super::cooperative_wait::parallel_deadline::start_call_alarm(
        body,
        indices,
        own_deadline,
        DIRECT_PSPLIT_LAUNCH_LOCAL,
    );

    // slot.state = AGENT_READY, then async-invoke into slot+RESULT_OFFSET.
    body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_LAUNCH_LOCAL));
    body.instruction(&Instruction::I32Const(SLOT_AGENT_READY));
    body.instruction(&Instruction::I32Store(mem32()));

    push_segment_args(body, capability_id);
    body.instruction(&Instruction::LocalGet(output_ptr_local));
    body.instruction(&Instruction::LocalGet(output_len_local));
    body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_LAUNCH_LOCAL));
    body.instruction(&Instruction::I32Const(DIRECT_PSPLIT_SLOT_RESULT_OFFSET));
    body.instruction(&Instruction::I32Add);
    body.instruction(&Instruction::Call(invoke.function_index));
    body.instruction(&Instruction::LocalSet(route_len_local)); // status
    super::cooperative_wait::parallel_deadline::close_eager_call_alarm(
        body,
        indices,
        DIRECT_PSPLIT_LAUNCH_LOCAL,
        route_len_local,
    );
    match sched_pending_flag {
        None => emit_join_if_pending(
            body,
            route_len_local,
            DIRECT_PSPLIT_LAUNCH_LOCAL,
            waitable_join,
        ),
        Some(flag) => {
            // Pending (low nibble != SUBTASK_RETURNED): store the subtask handle in
            // slot.SUBTASK, join it, bump PENDING, and flag the branch as waiting.
            body.instruction(&Instruction::LocalGet(route_len_local));
            body.instruction(&Instruction::I32Const(0xF));
            body.instruction(&Instruction::I32And);
            body.instruction(&Instruction::I32Const(SUBTASK_RETURNED));
            body.instruction(&Instruction::I32Ne);
            body.instruction(&Instruction::If(BlockType::Empty));
            // slot.SUBTASK = status >> 4 (the subtask handle == the ws.wait event handle)
            body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_LAUNCH_LOCAL));
            body.instruction(&Instruction::LocalGet(route_len_local));
            body.instruction(&Instruction::I32Const(4));
            body.instruction(&Instruction::I32ShrU);
            body.instruction(&Instruction::I32Store(slot_mem(
                DIRECT_PSPLIT_SLOT_SUBTASK_OFFSET,
            )));
            // waitable.join(handle, ws)
            body.instruction(&Instruction::LocalGet(route_len_local));
            body.instruction(&Instruction::I32Const(4));
            body.instruction(&Instruction::I32ShrU);
            body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_WS_LOCAL));
            body.instruction(&Instruction::Call(waitable_join));
            body.instruction(&Instruction::LocalGet(DIRECT_PSPLIT_PENDING_LOCAL));
            body.instruction(&Instruction::I32Const(1));
            body.instruction(&Instruction::I32Add);
            body.instruction(&Instruction::LocalSet(DIRECT_PSPLIT_PENDING_LOCAL));
            body.instruction(&Instruction::I32Const(1));
            body.instruction(&Instruction::LocalSet(flag));
            body.instruction(&Instruction::End);
        }
    }

    body.instruction(&Instruction::End); // $skip
}

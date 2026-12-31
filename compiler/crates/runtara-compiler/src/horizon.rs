// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Event-Horizon and snapshot static analysis over the verified stackless branch IR
//! ([`CompiledProgram`]).
//!
//! Unlike AST-only lints, these analyses operate on the exact post-`Forms`, post-`opt`,
//! post-`settle` CFG and backward liveness (`Block::live_in`, `Block::live_buffers_in`,
//! `Term::ForkPar`, `Term::ForkEach`, `Term::LoopNext`) computed by [`crate::sm`], without
//! requiring a Wasm runtime module or linker.

use std::collections::{BTreeSet, HashMap};

use runtara_lisp::pure_expr::PureExprOp;
use runtara_lisp::span::{Diagnostic, Span};
use runtara_lisp::{EffectDeclarations, parse_workflow};
use runtara_lisp_forms::{Forms, GExpr, lower_workflow_with};
use runtara_lisp_rt::tables::Entry;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::sm::{self, CompiledBranch, CompiledProgram, PureOp, SlotId, Term};
use crate::workflow::{CompileError, Live};

/// Maximum active wave tickets in `runtara-lisp-rt` before wave lookahead stops early.
pub const MAX_WAVE_TICKETS: u32 = 512;

/// Default live-slot threshold at a suspension point above which `W109` warns about
/// snapshot live-state size.
pub const HIGH_LIVE_SLOT_THRESHOLD: usize = 12;

/// Complete static Event-Horizon & snapshot execution plan for a workflow, without linking Wasm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HorizonPlan {
    /// Whether any effect in this workflow can be started ahead of its turn (wave lookahead).
    pub ahead_enabled: bool,
    /// Maximum durability key path depth across all nested branches.
    pub max_path_depth: u32,
    /// Per-branch state-machine layout and suspension/checkpoint points.
    pub branches: Vec<BranchPlan>,
    /// Overlapping parallel / `pmap` wave groups and whether they actually overlap.
    pub waves: Vec<WaveGroupPlan>,
    /// Sequential `Each` (`mapv`) steps and whether their result buffer was elided.
    pub each_buffers: Vec<EachBufferPlan>,
    /// Bindings automatically narrowed by the compiler before suspensions.
    pub narrowed_bindings: Vec<NarrowedBindingPlan>,
    /// Snapshot growth budget summary (peak live slots/buffers, nested buffers, high live-slot sites).
    pub budget: SnapshotBudget,
    /// Exact post-`sm` Event-Horizon & snapshot diagnostics (`W101`, `W103`, `W104`, `W106`, `W108`, `W109`).
    pub diagnostics: Vec<Diagnostic>,
}

/// Static snapshot size and growth budget summary for a [`HorizonPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotBudget {
    /// Peak number of live non-parameter slots at any suspension/checkpoint point.
    pub max_live_slots: usize,
    /// Peak number of live sequential `EachResults` buffers at any suspension/checkpoint point.
    pub max_live_buffers: usize,
    /// Live-slot threshold used to flag high live-slot suspension points (`W109`).
    pub high_live_slot_threshold: usize,
    /// Suspension sites with nested `EachResults` buffers (inside a loop or outer `Each`).
    pub nested_buffer_sites: Vec<NestedBufferSite>,
    /// Suspension sites whose live non-parameter slot count meets or exceeds `high_live_slot_threshold`.
    pub high_live_slot_sites: Vec<HighLiveSlotSite>,
}

/// One suspension site where an `EachResults` buffer is live inside an enclosing loop or `Each`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NestedBufferSite {
    pub branch: u32,
    pub pc: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    pub depth: usize,
    pub buffer_count: usize,
}

/// One suspension site with a high number of live slots (`>= HIGH_LIVE_SLOT_THRESHOLD`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HighLiveSlotSite {
    pub branch: u32,
    pub pc: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    pub live_slots: usize,
}

/// Summary of one compiled branch in a [`HorizonPlan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchPlan {
    pub id: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    pub is_each_item: bool,
    pub defer_error: bool,
    pub num_states: u32,
    pub num_slots: u32,
    pub num_buffers: u32,
    pub max_local_path_depth: u32,
    pub suspension_points: Vec<SuspensionPointPlan>,
}

/// One capturable suspension or post-effect checkpoint PC inside a branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SuspensionPointPlan {
    pub pc: u32,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effect: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    pub live_slots: Vec<String>,
    pub live_slot_count: usize,
    pub live_buffer_count: usize,
    pub open_groups: Vec<String>,
    pub deadline_depth: u32,
}

/// One overlapping `ForkPar` (`future`) or `ForkEach` (`pmap`) wave group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaveGroupPlan {
    pub branch: u32,
    pub pc: u32,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    pub child_branches: Vec<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub concurrency_limit: Option<u32>,
    pub overlaps: bool,
    pub blocking_effects: Vec<String>,
}

/// One sequential `Each` (`mapv`) form and whether its `EachResults` buffer was elided.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EachBufferPlan {
    pub branch: u32,
    pub pc: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    pub elided: bool,
}

/// One binding automatically narrowed by `sm.rs` before downstream suspensions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NarrowedBindingPlan {
    pub branch: u32,
    pub binding: String,
    pub fields: Vec<String>,
    pub eliminated_sites: u32,
}

/// Parse, lower (`lower_workflow_with` + `opt` + `sm::lower_to_branches`), verify, and produce
/// a complete [`HorizonPlan`] without linking a Wasm runtime.
pub fn inspect_horizon_plan(
    source: &str,
    effects: &EffectDeclarations,
    forms: &dyn Forms,
) -> Result<HorizonPlan, CompileError> {
    let wf = parse_workflow(source).map_err(|d| CompileError::Parse(Box::new(d)))?;
    let lowered = lower_workflow_with(&wf, effects, forms).map_err(CompileError::Lower)?;
    let optimized = crate::opt::optimize(&lowered);
    let program = sm::lower_to_branches(&optimized, Some(effects), true)?;
    sm::verify_program(&program)
        .map_err(|e| CompileError::Tree(format!("state-machine verifier failed: {e}")))?;
    Ok(inspect_program_plan(&program, Some(effects)))
}

/// Produce a [`HorizonPlan`] directly from an already-lowered [`CompiledProgram`].
pub fn inspect_program_plan(
    program: &CompiledProgram,
    effects: Option<&EffectDeclarations>,
) -> HorizonPlan {
    let diagnostics = analyze_program(program, effects);
    let branch_startable = compute_branch_startable(program, effects);

    let group_step_id = |gid: u32| -> Option<String> {
        program
            .tables
            .groups
            .get(gid as usize)
            .map(|g| g.step_id.clone())
    };

    let format_live = |live: &Live| -> String {
        match live {
            Live::Let(Some(n)) => n.clone(),
            Live::Let(None) => "<temp>".to_string(),
            Live::Loop(Some(n)) => format!("loop:{n}"),
            Live::Loop(None) => "loop:<temp>".to_string(),
            Live::Handler(n) => format!("handler:{n}"),
            Live::EachItems => "<each-items>".to_string(),
            Live::EachResults => "<each-results>".to_string(),
            Live::Bodies => "<bodies>".to_string(),
        }
    };

    let mut branches = Vec::with_capacity(program.branches.len());
    let mut waves = Vec::new();
    let mut each_buffers = Vec::new();
    let mut narrowed_bindings = Vec::new();

    for (b_idx, branch) in program.branches.iter().enumerate() {
        let mut suspension_points = Vec::new();
        if let Some(bl) = program.branch_live.get(b_idx) {
            for (&pc, lives) in bl {
                let blk = &branch.blocks[pc as usize];
                let (kind, effect, step_id) = match &blk.term {
                    Term::Effect { site, .. } => {
                        let meta = program.tables.sites.get(*site as usize);
                        (
                            "effect".to_string(),
                            meta.map(|m| m.effect.clone()),
                            meta.and_then(|m| m.group).and_then(group_step_id),
                        )
                    }
                    Term::ForkPar { step_groups, .. } => (
                        "fork-par".to_string(),
                        None,
                        step_groups.first().copied().and_then(group_step_id),
                    ),
                    Term::ForkEach { each_group, .. } => {
                        ("fork-each".to_string(), None, group_step_id(*each_group))
                    }
                    _ => (
                        "post-effect-checkpoint".to_string(),
                        None,
                        blk.open_groups.first().copied().and_then(group_step_id),
                    ),
                };
                let live_slots: Vec<String> = lives.iter().map(format_live).collect();
                let open_groups: Vec<String> = blk
                    .open_groups
                    .iter()
                    .filter_map(|&g| group_step_id(g))
                    .collect();
                suspension_points.push(SuspensionPointPlan {
                    pc,
                    kind,
                    effect,
                    step_id,
                    live_slot_count: blk
                        .live_in
                        .iter()
                        .filter(|&&s| s >= branch.num_params)
                        .count(),
                    live_buffer_count: blk.live_buffers_in.len(),
                    live_slots,
                    open_groups,
                    deadline_depth: blk.deadline_depth,
                });
            }
        }

        for (pc_idx, blk) in branch.blocks.iter().enumerate() {
            let pc = pc_idx as u32;
            match &blk.term {
                Term::ForkPar {
                    step_groups,
                    children,
                    ..
                } => {
                    let startable_count = children
                        .iter()
                        .filter(|c| branch_startable[c.branch as usize])
                        .count();
                    let mut blocking = BTreeSet::new();
                    for c in children {
                        if !branch_startable[c.branch as usize] {
                            collect_branch_non_startable_effects(
                                program,
                                c.branch,
                                effects,
                                &mut blocking,
                            );
                        }
                    }
                    waves.push(WaveGroupPlan {
                        branch: branch.id,
                        pc,
                        kind: "parallel".to_string(),
                        step_id: step_groups.first().copied().and_then(group_step_id),
                        child_branches: children.iter().map(|c| c.branch).collect(),
                        concurrency_limit: None,
                        overlaps: startable_count >= 2,
                        blocking_effects: blocking.into_iter().collect(),
                    });
                }
                Term::ForkEach {
                    each_group,
                    branch: item_branch,
                    limit,
                    ..
                } => {
                    let mut blocking = BTreeSet::new();
                    let overlaps = branch_startable[*item_branch as usize];
                    if !overlaps {
                        collect_branch_non_startable_effects(
                            program,
                            *item_branch,
                            effects,
                            &mut blocking,
                        );
                    }
                    waves.push(WaveGroupPlan {
                        branch: branch.id,
                        pc,
                        kind: "each".to_string(),
                        step_id: group_step_id(*each_group),
                        child_branches: vec![*item_branch],
                        concurrency_limit: *limit,
                        overlaps,
                        blocking_effects: blocking.into_iter().collect(),
                    });
                }
                Term::EachInit { count_slot, .. } => {
                    each_buffers.push(EachBufferPlan {
                        branch: branch.id,
                        pc,
                        step_id: blk.open_groups.first().copied().and_then(group_step_id),
                        elided: count_slot.is_none(),
                    });
                }
                _ => {}
            }
        }

        for n in &branch.narrowed_slots {
            narrowed_bindings.push(NarrowedBindingPlan {
                branch: branch.id,
                binding: n.binding.clone(),
                fields: n.fields.clone(),
                eliminated_sites: n.eliminated_sites,
            });
        }

        branches.push(BranchPlan {
            id: branch.id,
            step_id: branch.group.and_then(group_step_id),
            is_each_item: branch.is_each_item,
            defer_error: branch.defer_error,
            num_states: branch.blocks.len() as u32,
            num_slots: branch.num_slots,
            num_buffers: branch.num_buffers,
            max_local_path_depth: branch.max_local_path_depth,
            suspension_points,
        });
    }

    let budget = compute_snapshot_budget(program, &branches);

    HorizonPlan {
        ahead_enabled: program.ahead,
        max_path_depth: program.max_path_depth,
        branches,
        waves,
        each_buffers,
        narrowed_bindings,
        budget,
        diagnostics,
    }
}

/// Parse, lower (`lower_workflow_with` + `opt` + `sm::lower_to_branches`), verify, and run
/// exact Event-Horizon & snapshot diagnostics on `source` without linking a Wasm runtime.
pub fn analyze_workflow(
    source: &str,
    effects: &EffectDeclarations,
    forms: &dyn Forms,
) -> Result<Vec<Diagnostic>, CompileError> {
    let wf = parse_workflow(source).map_err(|d| CompileError::Parse(Box::new(d)))?;
    let lowered = lower_workflow_with(&wf, effects, forms).map_err(CompileError::Lower)?;
    let optimized = crate::opt::optimize(&lowered);
    let program = sm::lower_to_branches(&optimized, Some(effects), true)?;
    sm::verify_program(&program)
        .map_err(|e| CompileError::Tree(format!("state-machine verifier failed: {e}")))?;
    Ok(analyze_program(&program, Some(effects)))
}

/// Run exact Event-Horizon & snapshot diagnostics on an already-lowered [`CompiledProgram`].
pub fn analyze_program(
    program: &CompiledProgram,
    effects: Option<&EffectDeclarations>,
) -> Vec<Diagnostic> {
    let mut diagnostics = Vec::new();
    let has_any_start =
        effects.is_some_and(|decls| decls.iter().any(|d| d.imports.start.is_some()));
    let branch_startable = compute_branch_startable(program, effects);
    let enclosing_passes = compute_branch_enclosing_passes(program);

    for branch in &program.branches {
        check_loop_accumulation(program, branch, &mut diagnostics);
        check_live_field_narrowing(program, branch, &mut diagnostics);
        check_parallelism_and_fanout(
            program,
            branch,
            effects,
            has_any_start,
            &branch_startable,
            &mut diagnostics,
        );
        check_snapshot_budget_for_branch(
            program,
            branch,
            enclosing_passes[branch.id as usize],
            &mut diagnostics,
        );
    }

    diagnostics
}

fn compute_branch_enclosing_passes(program: &CompiledProgram) -> Vec<usize> {
    let mut enclosing = vec![0usize; program.branches.len()];
    // Branches are lowered top-down (parent before child), iterate to fixpoint for safety.
    loop {
        let mut changed = false;
        for (b_idx, branch) in program.branches.iter().enumerate() {
            let base = enclosing[b_idx];
            for blk in &branch.blocks {
                let blk_passes = base
                    + blk
                        .path_entries
                        .iter()
                        .filter(|e| matches!(e, Entry::Pass(_)))
                        .count();
                match &blk.term {
                    Term::ForkPar { children, .. } => {
                        for c in children {
                            let cid = c.branch as usize;
                            if blk_passes > enclosing[cid] {
                                enclosing[cid] = blk_passes;
                                changed = true;
                            }
                        }
                    }
                    Term::ForkEach { branch: cb, .. } => {
                        let cid = *cb as usize;
                        let child_passes = blk_passes + 1;
                        if child_passes > enclosing[cid] {
                            enclosing[cid] = child_passes;
                            changed = true;
                        }
                    }
                    _ => {}
                }
            }
        }
        if !changed {
            break;
        }
    }
    enclosing
}

fn is_capturable_suspension_term(program: &CompiledProgram, term: &Term) -> bool {
    match term {
        Term::Effect { site, .. } => !program
            .synthetic_sites
            .get(*site as usize)
            .copied()
            .unwrap_or(false),
        Term::ForkPar { .. } | Term::ForkEach { .. } => true,
        _ => false,
    }
}

fn suspension_step_id_and_span(
    program: &CompiledProgram,
    branch: &CompiledBranch,
    blk: &crate::sm::Block,
) -> (Option<String>, Span) {
    let group_step_id = |gid: u32| -> Option<String> {
        program
            .tables
            .groups
            .get(gid as usize)
            .map(|g| g.step_id.clone())
    };
    let group_span =
        |gid: u32| -> Option<Span> { program.step_spans.get(gid as usize).copied().flatten() };
    match &blk.term {
        Term::Effect { site, .. } => {
            let gid = program
                .tables
                .sites
                .get(*site as usize)
                .and_then(|m| m.group)
                .or_else(|| blk.open_groups.first().copied())
                .or(branch.group);
            let span = program
                .site_spans
                .get(*site as usize)
                .copied()
                .flatten()
                .or_else(|| gid.and_then(group_span))
                .unwrap_or_default();
            (gid.and_then(group_step_id), span)
        }
        Term::ForkPar { step_groups, .. } => {
            let gid = step_groups
                .first()
                .copied()
                .or_else(|| blk.open_groups.first().copied())
                .or(branch.group);
            (
                gid.and_then(group_step_id),
                gid.and_then(group_span).unwrap_or_default(),
            )
        }
        Term::ForkEach { each_group, .. } => (
            group_step_id(*each_group),
            group_span(*each_group).unwrap_or_default(),
        ),
        _ => {
            let gid = blk.open_groups.first().copied().or(branch.group);
            (
                gid.and_then(group_step_id),
                gid.and_then(group_span).unwrap_or_default(),
            )
        }
    }
}

fn compute_snapshot_budget(program: &CompiledProgram, branches: &[BranchPlan]) -> SnapshotBudget {
    let enclosing_passes = compute_branch_enclosing_passes(program);
    let mut max_live_slots = 0usize;
    let mut max_live_buffers = 0usize;
    for bp in branches {
        for sp in &bp.suspension_points {
            max_live_slots = max_live_slots.max(sp.live_slot_count);
            max_live_buffers = max_live_buffers.max(sp.live_buffer_count);
        }
    }

    let mut nested_buffer_sites = Vec::new();
    let mut high_live_slot_sites = Vec::new();
    for branch in &program.branches {
        let base_passes = enclosing_passes[branch.id as usize];
        let mut reported_nested_bufs: BTreeSet<u32> = BTreeSet::new();
        for (pc_idx, blk) in branch.blocks.iter().enumerate() {
            if !is_capturable_suspension_term(program, &blk.term) {
                continue;
            }
            let pc = pc_idx as u32;
            let (step_id, _) = suspension_step_id_and_span(program, branch, blk);

            if let Some(innermost_buf) = blk.live_buffers_in.last() {
                let has_nested = blk.live_buffers_in.len() >= 2
                    || blk.live_buffers_in.iter().any(|b| {
                        let prefix_len = (b.at_depth as usize).min(blk.path_entries.len());
                        base_passes
                            + blk.path_entries[..prefix_len]
                                .iter()
                                .filter(|e| matches!(e, Entry::Pass(_)))
                                .count()
                            >= 1
                    });
                if has_nested && reported_nested_bufs.insert(innermost_buf.buf) {
                    let depth = base_passes
                        + blk
                            .path_entries
                            .iter()
                            .filter(|e| matches!(e, Entry::Pass(_)))
                            .count();
                    nested_buffer_sites.push(NestedBufferSite {
                        branch: branch.id,
                        pc,
                        step_id: step_id.clone(),
                        depth,
                        buffer_count: blk.live_buffers_in.len(),
                    });
                }
            }

            let live_slots = blk
                .live_in
                .iter()
                .filter(|&&s| s >= branch.num_params)
                .count();
            if live_slots >= HIGH_LIVE_SLOT_THRESHOLD {
                high_live_slot_sites.push(HighLiveSlotSite {
                    branch: branch.id,
                    pc,
                    step_id,
                    live_slots,
                });
            }
        }
    }

    SnapshotBudget {
        max_live_slots,
        max_live_buffers,
        high_live_slot_threshold: HIGH_LIVE_SLOT_THRESHOLD,
        nested_buffer_sites,
        high_live_slot_sites,
    }
}

/// W108 & W109: flag nested `EachResults` buffers inside loops / outer `Each` forms
/// (O(N×M) snapshot growth) and high live-slot suspension points.
fn check_snapshot_budget_for_branch(
    program: &CompiledProgram,
    branch: &CompiledBranch,
    base_passes: usize,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let mut reported_nested_bufs: BTreeSet<u32> = BTreeSet::new();
    for (pc_idx, blk) in branch.blocks.iter().enumerate() {
        if !is_capturable_suspension_term(program, &blk.term) {
            continue;
        }
        let pc = pc_idx as u32;
        let (step_id, span) = suspension_step_id_and_span(program, branch, blk);

        if let Some(innermost_buf) = blk.live_buffers_in.last() {
            let has_nested = blk.live_buffers_in.len() >= 2
                || blk.live_buffers_in.iter().any(|b| {
                    let prefix_len = (b.at_depth as usize).min(blk.path_entries.len());
                    base_passes
                        + blk.path_entries[..prefix_len]
                            .iter()
                            .filter(|e| matches!(e, Entry::Pass(_)))
                            .count()
                        >= 1
                });
            if has_nested && reported_nested_bufs.insert(innermost_buf.buf) {
                let depth = base_passes
                    + blk
                        .path_entries
                        .iter()
                        .filter(|e| matches!(e, Entry::Pass(_)))
                        .count();
                let buf_count = blk.live_buffers_in.len();
                let step_label = step_id
                    .clone()
                    .unwrap_or_else(|| format!("branch-{}:pc-{pc}", branch.id));
                diagnostics.push(
                    Diagnostic::warning(
                        "W108",
                        format!(
                            "nested mapping buffer at `{step_label}` (loop/mapping depth {depth}, {buf_count} live result buffer(s)) can cause O(N×M) snapshot growth"
                        ),
                        span,
                    )
                    .with_hint(
                        "discard unused inner mapping results (bind to `_`), reduce/aggregate incrementally, or move inner fan-out to a bounded step",
                    )
                    .with_param("stepId", step_label.as_str())
                    .with_param("depth", depth as u64)
                    .with_param("bufferCount", buf_count as u64),
                );
            }
        }

        let live_slots = blk
            .live_in
            .iter()
            .filter(|&&s| s >= branch.num_params)
            .count();
        if live_slots >= HIGH_LIVE_SLOT_THRESHOLD {
            diagnostics.push(
                Diagnostic::warning(
                    "W109",
                    format!(
                        "suspension point pc {pc} carries {live_slots} live slots (threshold {HIGH_LIVE_SLOT_THRESHOLD}), increasing snapshot size"
                    ),
                    span,
                )
                .with_hint(
                    "narrow large bindings early or group related fields into a smaller derived map before suspending",
                )
                .with_param("pc", pc as u64)
                .with_param("liveSlots", live_slots as u64)
                .with_param("threshold", HIGH_LIVE_SLOT_THRESHOLD as u64),
            );
        }
    }
}

fn compute_branch_startable(
    program: &CompiledProgram,
    effects: Option<&EffectDeclarations>,
) -> Vec<bool> {
    let n = program.branches.len();
    let mut startable = vec![false; n];
    let Some(decls) = effects else {
        return startable;
    };
    // Direct startable effect sites per branch.
    for (idx, branch) in program.branches.iter().enumerate() {
        for blk in &branch.blocks {
            if let Term::Effect { site, .. } = blk.term
                && let Some(site_meta) = program.tables.sites.get(site as usize)
                && let Some((ns, member)) = site_meta.effect.split_once('/')
                && decls
                    .get(ns, member)
                    .is_some_and(|d| d.imports.start.is_some())
            {
                startable[idx] = true;
            }
        }
    }
    // Propagate bottom-up through ForkPar / ForkEach.
    loop {
        let mut changed = false;
        for (idx, branch) in program.branches.iter().enumerate() {
            if startable[idx] {
                continue;
            }
            for blk in &branch.blocks {
                let child_start = match &blk.term {
                    Term::ForkPar { children, .. } => {
                        children.iter().any(|c| startable[c.branch as usize])
                    }
                    Term::ForkEach { branch: cb, .. } => startable[*cb as usize],
                    _ => false,
                };
                if child_start {
                    startable[idx] = true;
                    changed = true;
                    break;
                }
            }
        }
        if !changed {
            break;
        }
    }
    startable
}

fn collect_branch_non_startable_effects(
    program: &CompiledProgram,
    branch_id: u32,
    effects: Option<&EffectDeclarations>,
    out: &mut BTreeSet<String>,
) {
    let Some(decls) = effects else { return };
    let Some(branch) = program.branches.get(branch_id as usize) else {
        return;
    };
    for blk in &branch.blocks {
        match &blk.term {
            Term::Effect { site, .. } => {
                if program
                    .synthetic_sites
                    .get(*site as usize)
                    .copied()
                    .unwrap_or(false)
                {
                    continue;
                }
                if let Some(site_meta) = program.tables.sites.get(*site as usize)
                    && let Some((ns, member)) = site_meta.effect.split_once('/')
                    && decls
                        .get(ns, member)
                        .is_some_and(|d| d.imports.start.is_none())
                {
                    out.insert(site_meta.effect.clone());
                }
            }
            Term::ForkPar { children, .. } => {
                for c in children {
                    collect_branch_non_startable_effects(program, c.branch, effects, out);
                }
            }
            Term::ForkEach { branch: cb, .. } => {
                collect_branch_non_startable_effects(program, *cb, effects, out);
            }
            _ => {}
        }
    }
}

type SlotEvalMap<'a> = HashMap<SlotId, (&'a GExpr, &'a [(String, SlotId)])>;

/// W101: detect loop-carried slots grown monotonically on `LoopNext` back-edges while live
/// across an effect inside that loop.
fn check_loop_accumulation(
    program: &CompiledProgram,
    branch: &CompiledBranch,
    diagnostics: &mut Vec<Diagnostic>,
) {
    // Map each slot to its defining EvalPure and all Assign sources within `branch`.
    let mut slot_eval: SlotEvalMap<'_> = HashMap::new();
    let mut slot_assigns: HashMap<SlotId, Vec<SlotId>> = HashMap::new();
    for blk in &branch.blocks {
        for op in &blk.ops {
            match op {
                PureOp::EvalPure {
                    dst,
                    expr,
                    bound_locals,
                    ..
                } => {
                    slot_eval.insert(*dst, (expr.as_ref(), bound_locals.as_slice()));
                }
                PureOp::Assign { dst, src } => {
                    slot_assigns.entry(*dst).or_default().push(*src);
                }
                _ => {}
            }
        }
    }

    let mut reported: BTreeSet<(u32, String)> = BTreeSet::new();
    for blk in &branch.blocks {
        let Term::LoopNext { depth, .. } = blk.term else {
            continue;
        };
        for op in &blk.ops {
            let PureOp::Assign { dst, src } = op else {
                continue;
            };
            // Find the loop-binding slot(s) fed from `carried = *dst` in the loop header, and
            // recover the human-readable binding name from either `carried` or its header copy.
            let header_copies: Vec<SlotId> = slot_assigns
                .iter()
                .filter(|(_, srcs)| srcs.contains(dst))
                .map(|(&copy_dst, _)| copy_dst)
                .collect();
            let name = match branch.slot_names.get(*dst as usize) {
                Some(Live::Loop(Some(n)) | Live::Let(Some(n))) => Some(n.clone()),
                _ => header_copies
                    .iter()
                    .find_map(|&c| match branch.slot_names.get(c as usize) {
                        Some(Live::Loop(Some(n)) | Live::Let(Some(n))) => Some(n.clone()),
                        _ => None,
                    }),
            };
            let Some(name) = name else {
                continue;
            };
            if name.starts_with('#') || name == "_" {
                continue;
            }
            let Some(op_name) = find_growing_gexpr_slot(*src, *dst, &slot_eval, &slot_assigns, 0)
            else {
                continue;
            };
            // Check whether `dst` or any header copy of it is live at any effect/fork inside `depth`.
            let effect_span = branch.blocks.iter().find_map(|eblk| {
                if eblk.path_entries.len() <= depth as usize {
                    return None;
                }
                let is_live = eblk.live_in.contains(dst)
                    || header_copies.iter().any(|c| eblk.live_in.contains(c));
                if !is_live {
                    return None;
                }
                match eblk.term {
                    Term::Effect { site, .. }
                        if !program
                            .synthetic_sites
                            .get(site as usize)
                            .copied()
                            .unwrap_or(false) =>
                    {
                        Some(program.site_spans.get(site as usize).copied().flatten())
                    }
                    Term::ForkPar { .. } | Term::ForkEach { .. } => Some(
                        eblk.open_groups
                            .first()
                            .and_then(|&g| program.step_spans.get(g as usize).copied().flatten()),
                    ),
                    _ => None,
                }
            });
            let Some(site_span) = effect_span else {
                continue;
            };
            if !reported.insert((depth, name.clone())) {
                continue;
            }
            let span = blk
                .open_groups
                .first()
                .and_then(|&g| program.step_spans.get(g as usize).copied().flatten())
                .or(site_span)
                .unwrap_or_default();
            diagnostics.push(
                Diagnostic::warning(
                    "W101",
                    format!(
                        "loop binding `{name}` grows via `{op_name}` on each iteration and is live across an effect inside this loop"
                    ),
                    span,
                )
                .with_hint(
                    "every suspension or checkpoint re-serializes the full accumulated value; keep only the minimal state needed across iterations",
                )
                .with_param("binding", name.as_str())
                .with_param("op", op_name),
            );
        }
    }
}

fn find_growing_gexpr_slot(
    slot: SlotId,
    carried: SlotId,
    slot_eval: &SlotEvalMap<'_>,
    slot_assigns: &HashMap<SlotId, Vec<SlotId>>,
    depth: usize,
) -> Option<&'static str> {
    if depth > 6 {
        return None;
    }
    if let Some(&(expr, bound)) = slot_eval.get(&slot) {
        return find_growing_gexpr(expr, carried, bound, slot_eval, slot_assigns, depth + 1);
    }
    if let Some(prevs) = slot_assigns.get(&slot) {
        for &prev in prevs {
            if prev != slot
                && prev != carried
                && let Some(op) =
                    find_growing_gexpr_slot(prev, carried, slot_eval, slot_assigns, depth + 1)
            {
                return Some(op);
            }
        }
    }
    None
}

fn find_growing_gexpr(
    expr: &GExpr,
    carried: SlotId,
    bound: &[(String, SlotId)],
    slot_eval: &SlotEvalMap<'_>,
    slot_assigns: &HashMap<SlotId, Vec<SlotId>>,
    depth: usize,
) -> Option<&'static str> {
    if depth > 6 {
        return None;
    }
    match expr {
        GExpr::Local { name } => {
            let s = bound
                .iter()
                .rev()
                .find(|(n, _)| n == name)
                .map(|(_, s)| *s)?;
            if s == carried {
                return None;
            }
            find_growing_gexpr_slot(s, carried, slot_eval, slot_assigns, depth + 1)
        }
        GExpr::Call { op, args } => {
            if matches!(
                op,
                PureExprOp::Take
                    | PureExprOp::Drop
                    | PureExprOp::Dissoc
                    | PureExprOp::SelectKeys
                    | PureExprOp::Rest
            ) {
                return None;
            }
            if *op == PureExprOp::VecFn
                && let Some(first) = args.first()
            {
                return find_growing_gexpr(
                    first,
                    carried,
                    bound,
                    slot_eval,
                    slot_assigns,
                    depth + 1,
                );
            }
            let op_name = match op {
                PureExprOp::Conj => Some("conj"),
                PureExprOp::Assoc => Some("assoc"),
                PureExprOp::AssocIn => Some("assoc-in"),
                PureExprOp::Merge => Some("merge"),
                PureExprOp::Concat => Some("concat"),
                PureExprOp::Str => Some("str"),
                _ => None,
            }?;
            let refs_carried = args
                .iter()
                .any(|a| gexpr_refs_slot(a, carried, bound, slot_eval, slot_assigns, depth + 1));
            refs_carried.then_some(op_name)
        }
        GExpr::Let { body, .. } => {
            find_growing_gexpr(body, carried, bound, slot_eval, slot_assigns, depth + 1)
        }
        GExpr::If {
            then_branch,
            else_branch,
            ..
        } => find_growing_gexpr(
            then_branch,
            carried,
            bound,
            slot_eval,
            slot_assigns,
            depth + 1,
        )
        .or_else(|| {
            else_branch.as_deref().and_then(|e| {
                find_growing_gexpr(e, carried, bound, slot_eval, slot_assigns, depth + 1)
            })
        }),
        _ => None,
    }
}

fn gexpr_refs_slot(
    expr: &GExpr,
    carried: SlotId,
    bound: &[(String, SlotId)],
    slot_eval: &SlotEvalMap<'_>,
    slot_assigns: &HashMap<SlotId, Vec<SlotId>>,
    depth: usize,
) -> bool {
    if depth > 6 {
        return false;
    }
    match expr {
        GExpr::Local { name } => {
            let Some(s) = bound.iter().rev().find(|(n, _)| n == name).map(|(_, s)| *s) else {
                return false;
            };
            if s == carried {
                return true;
            }
            if let Some(&(e, b)) = slot_eval.get(&s)
                && gexpr_refs_slot(e, carried, b, slot_eval, slot_assigns, depth + 1)
            {
                return true;
            }
            slot_assigns
                .get(&s)
                .is_some_and(|prevs| prevs.contains(&carried))
        }
        _ => false,
    }
}

/// W103: detect whole named slots kept in `Block::live_in` across multiple capturable sites
/// (or inside a loop/each) when every read of that slot only projects 1–3 keyword fields.
fn check_live_field_narrowing(
    program: &CompiledProgram,
    branch: &CompiledBranch,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for slot in branch.num_params..branch.num_slots {
        let Some(Live::Let(Some(name))) = branch.slot_names.get(slot as usize) else {
            continue;
        };
        if name.starts_with('#') || name.starts_with("__futures_") || name == "_" {
            continue;
        }
        // Count distinct non-synthetic capturable sites where `slot` is in `live_in`.
        let mut site_count = 0usize;
        let mut crosses_loop = false;
        let mut first_span: Option<Span> = None;
        for blk in &branch.blocks {
            if !blk.live_in.contains(&slot) {
                continue;
            }
            let capturable = match blk.term {
                Term::Effect { site, .. } => {
                    let synth = program
                        .synthetic_sites
                        .get(site as usize)
                        .copied()
                        .unwrap_or(false);
                    if !synth {
                        first_span = first_span
                            .or_else(|| program.site_spans.get(site as usize).copied().flatten());
                    }
                    !synth
                }
                Term::ForkPar { .. } | Term::ForkEach { .. } => true,
                _ => false,
            };
            if capturable {
                site_count += 1;
                if !blk.path_entries.is_empty() {
                    crosses_loop = true;
                }
            }
        }
        if site_count < 2 && !(crosses_loop && site_count >= 1) {
            continue;
        }

        // Check every use of `slot` across `branch`.
        let mut whole_use = false;
        let mut fields = BTreeSet::new();
        for blk in &branch.blocks {
            for op in &blk.ops {
                match op {
                    PureOp::BindKeyField { src, key, .. } if *src == slot => {
                        fields.insert(key.clone());
                    }
                    PureOp::EvalPure {
                        reads,
                        expr,
                        bound_locals,
                        ..
                    } if reads.contains(&slot) => {
                        let names: Vec<&str> = bound_locals
                            .iter()
                            .filter(|(_, s)| *s == slot)
                            .map(|(n, _)| n.as_str())
                            .collect();
                        for local_name in names {
                            collect_gexpr_field_usage(
                                expr,
                                local_name,
                                &mut whole_use,
                                &mut fields,
                            );
                        }
                    }
                    PureOp::Assign { src, .. }
                    | PureOp::DestructureVectorCheck { src }
                    | PureOp::VectorItem { src, .. }
                    | PureOp::VectorTail { src, .. }
                    | PureOp::SeqItems { src, .. }
                        if *src == slot =>
                    {
                        whole_use = true;
                    }
                    PureOp::InitEachBuffer { items_slot, .. }
                    | PureOp::EachBindItem { items_slot, .. }
                        if *items_slot == slot =>
                    {
                        whole_use = true;
                    }
                    PureOp::EachStoreResult { val_slot, .. } if *val_slot == slot => {
                        whole_use = true;
                    }
                    PureOp::EachFinish { count_slot, .. } if *count_slot == slot => {
                        whole_use = true;
                    }
                    PureOp::BuildParMap { entries, .. }
                        if entries.iter().any(|(_, s)| *s == slot) =>
                    {
                        whole_use = true;
                    }
                    _ => {}
                }
                if whole_use {
                    break;
                }
            }
            if whole_use {
                break;
            }
            // Any terminator reading `slot` uses it whole — EXCEPT `ExitGroupOk { val_slot: slot }`
            // in the block that just defined `slot` (the step exiting its own group).
            let defined_here = blk
                .ops
                .iter()
                .any(|op| matches!(op, PureOp::Assign { dst, .. } if *dst == slot));
            let is_own_group_exit = matches!(
                blk.term,
                Term::ExitGroupOk { val_slot, .. } if val_slot == slot && defined_here
            );
            if !is_own_group_exit && term_uses_slot(&blk.term, slot) {
                whole_use = true;
                break;
            }
        }

        if whole_use || fields.is_empty() || fields.len() > 3 {
            continue;
        }
        let fields_vec: Vec<String> = fields.into_iter().collect();
        let keys_str = fields_vec.join(" ");
        diagnostics.push(
            Diagnostic::warning(
                "W103",
                format!(
                    "binding `{name}` is kept whole across {site_count} downstream effect site(s), though only `{}` {} ever read",
                    fields_vec
                        .iter()
                        .map(|f| format!(":{f}"))
                        .collect::<Vec<_>>()
                        .join(", "),
                    if fields_vec.len() == 1 { "is" } else { "are" }
                ),
                first_span.unwrap_or_default(),
            )
            .with_hint(format!(
                "destructure `{{:keys [{keys_str}]}}` early so snapshots only capture the needed field(s)"
            ))
            .with_param("binding", name.as_str())
            .with_param("fields", fields_vec)
            .with_param("siteCount", site_count as u64),
        );
    }
}

fn term_uses_slot(term: &Term, slot: SlotId) -> bool {
    match term {
        Term::Branch { cond, .. } => *cond == slot,
        Term::BranchIfZero { val, .. } => *val == slot,
        Term::EachInit {
            items_slot,
            count_slot,
            ..
        }
        | Term::EachNext {
            items_slot,
            count_slot,
            ..
        } => *items_slot == slot || *count_slot == Some(slot),
        Term::Effect {
            input_slot,
            options_slot,
            ..
        } => *input_slot == slot || *options_slot == Some(slot),
        Term::ExitGroupOk { val_slot, .. } => *val_slot == slot,
        Term::EnterDeadline {
            now_slot,
            millis_slot,
            ..
        } => *now_slot == slot || *millis_slot == slot,
        Term::ForkPar { children, .. } => children.iter().any(|c| c.captures.contains(&slot)),
        Term::ForkEach {
            items_slot,
            count_slot,
            captures,
            ..
        } => *items_slot == slot || *count_slot == slot || captures.contains(&slot),
        Term::Fail { err_slot } => *err_slot == slot,
        Term::Return { val_slot } => *val_slot == slot,
        _ => false,
    }
}

fn collect_gexpr_field_usage(
    expr: &GExpr,
    name: &str,
    whole_use: &mut bool,
    fields: &mut BTreeSet<String>,
) {
    if *whole_use {
        return;
    }
    match expr {
        GExpr::Local { name: n } if n == name => {
            *whole_use = true;
        }
        GExpr::Call {
            op: PureExprOp::Get,
            args,
        } if args.len() >= 2 => {
            if matches!(&args[0], GExpr::Local { name: n } if n == name)
                && let Some(key) = gexpr_static_key(&args[1])
            {
                fields.insert(key.to_string());
                for rest in &args[2..] {
                    collect_gexpr_field_usage(rest, name, whole_use, fields);
                }
                return;
            }
            for a in args {
                collect_gexpr_field_usage(a, name, whole_use, fields);
            }
        }
        GExpr::Call { args, .. }
        | GExpr::Fail { args, .. }
        | GExpr::Vector { items: args }
        | GExpr::Set { items: args }
        | GExpr::Recur { args } => {
            for a in args {
                collect_gexpr_field_usage(a, name, whole_use, fields);
            }
        }
        GExpr::Entries { entries } => {
            for (k, v) in entries {
                collect_gexpr_field_usage(k, name, whole_use, fields);
                collect_gexpr_field_usage(v, name, whole_use, fields);
            }
        }
        GExpr::Let { bindings, body } => {
            let mut shadowed = false;
            for b in bindings {
                if !shadowed {
                    collect_gexpr_field_usage(&b.value, name, whole_use, fields);
                    if pattern_binds(&b.pattern, name) {
                        shadowed = true;
                    }
                }
            }
            if !shadowed {
                collect_gexpr_field_usage(body, name, whole_use, fields);
            }
        }
        GExpr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_gexpr_field_usage(cond, name, whole_use, fields);
            collect_gexpr_field_usage(then_branch, name, whole_use, fields);
            if let Some(el) = else_branch {
                collect_gexpr_field_usage(el, name, whole_use, fields);
            }
        }
        GExpr::Coll {
            params,
            body,
            collection,
            init,
            ..
        } => {
            collect_gexpr_field_usage(collection, name, whole_use, fields);
            if let Some(i) = init {
                collect_gexpr_field_usage(i, name, whole_use, fields);
            }
            if !params.iter().any(|p| p == name) {
                collect_gexpr_field_usage(body, name, whole_use, fields);
            }
        }
        GExpr::Loop { bindings, body, .. } => {
            let mut shadowed = false;
            for b in bindings {
                if !shadowed {
                    collect_gexpr_field_usage(&b.value, name, whole_use, fields);
                    if pattern_binds(&b.pattern, name) {
                        shadowed = true;
                    }
                }
            }
            if !shadowed {
                collect_gexpr_field_usage(body, name, whole_use, fields);
            }
        }
        GExpr::Group { handler, body, .. } => {
            collect_gexpr_field_usage(body, name, whole_use, fields);
            if let Some(h) = handler
                && h.error != name
            {
                collect_gexpr_field_usage(&h.body, name, whole_use, fields);
            }
        }
        GExpr::Deadline { millis, body } => {
            collect_gexpr_field_usage(millis, name, whole_use, fields);
            collect_gexpr_field_usage(body, name, whole_use, fields);
        }
        GExpr::Effect(c) => {
            collect_gexpr_field_usage(&c.input, name, whole_use, fields);
            if let Some(opt) = &c.options {
                collect_gexpr_field_usage(opt, name, whole_use, fields);
            }
        }
        GExpr::Each {
            item,
            index,
            collection,
            body,
            ..
        } => {
            collect_gexpr_field_usage(collection, name, whole_use, fields);
            if item != name && index.as_deref() != Some(name) {
                collect_gexpr_field_usage(body, name, whole_use, fields);
            }
        }
        GExpr::Parallel { bodies } => {
            for b in bodies {
                collect_gexpr_field_usage(&b.body, name, whole_use, fields);
            }
        }
        GExpr::Lit { .. }
        | GExpr::Kw { .. }
        | GExpr::Big { .. }
        | GExpr::Ref { .. }
        | GExpr::Local { .. } => {}
    }
}

fn gexpr_static_key(expr: &GExpr) -> Option<&str> {
    match expr {
        GExpr::Kw { name } => Some(name.as_str()),
        GExpr::Lit {
            value: Value::String(s),
        } => Some(s.as_str()),
        _ => None,
    }
}

fn pattern_binds(pat: &runtara_lisp_forms::GPattern, name: &str) -> bool {
    match pat {
        runtara_lisp_forms::GPattern::Wildcard => false,
        runtara_lisp_forms::GPattern::Ident { name: n } => n == name,
        runtara_lisp_forms::GPattern::Keys { keys, as_name, .. } => {
            keys.iter().any(|k| k == name) || as_name.as_deref() == Some(name)
        }
        runtara_lisp_forms::GPattern::Vector {
            items,
            rest,
            as_name,
        } => {
            items.iter().any(|i| pattern_binds(i, name))
                || rest.as_deref().is_some_and(|r| pattern_binds(r, name))
                || as_name.as_deref() == Some(name)
        }
    }
}

/// W104 & W106 directly over `Term::ForkPar` / `Term::ForkEach`.
fn check_parallelism_and_fanout(
    program: &CompiledProgram,
    branch: &CompiledBranch,
    effects: Option<&EffectDeclarations>,
    has_any_start: bool,
    branch_startable: &[bool],
    diagnostics: &mut Vec<Diagnostic>,
) {
    for blk in &branch.blocks {
        match &blk.term {
            Term::ForkPar {
                step_groups,
                children,
                ..
            } => {
                if has_any_start && children.len() >= 2 {
                    let startable_count = children
                        .iter()
                        .filter(|c| branch_startable[c.branch as usize])
                        .count();
                    if startable_count < 2 {
                        let mut non_start = BTreeSet::new();
                        for c in children {
                            if !branch_startable[c.branch as usize] {
                                collect_branch_non_startable_effects(
                                    program,
                                    c.branch,
                                    effects,
                                    &mut non_start,
                                );
                            }
                        }
                        if !non_start.is_empty() {
                            let span = step_groups
                                .first()
                                .and_then(|&g| {
                                    program.step_spans.get(g as usize).copied().flatten()
                                })
                                .unwrap_or_default();
                            diagnostics.push(
                                Diagnostic::warning(
                                    "W104",
                                    "these parallel `future` branches cannot overlap because fewer than two branches call a `start`-capable effect",
                                    span,
                                )
                                .with_hint("calls without a `start` import run sequentially while still paying branch-pair overhead")
                                .with_param("form", "future")
                                .with_param("effects", non_start.into_iter().collect::<Vec<_>>()),
                            );
                        }
                    }
                }
            }
            Term::ForkEach {
                each_group,
                branch: child_branch,
                limit,
                ..
            } => {
                let span = program
                    .step_spans
                    .get(*each_group as usize)
                    .copied()
                    .flatten()
                    .unwrap_or_default();
                if has_any_start && !branch_startable[*child_branch as usize] {
                    let mut non_start = BTreeSet::new();
                    collect_branch_non_startable_effects(
                        program,
                        *child_branch,
                        effects,
                        &mut non_start,
                    );
                    if !non_start.is_empty() {
                        diagnostics.push(
                            Diagnostic::warning(
                                "W104",
                                "overlapping mapping form cannot overlap items because none of its called effects support concurrent `start`",
                                span,
                            )
                            .with_hint("remove `:parallelism` or call a `start`-capable effect so branch pairs are not opened without concurrency")
                            .with_param("form", "split")
                            .with_param("effects", non_start.into_iter().collect::<Vec<_>>()),
                        );
                    }
                }
                match limit {
                    None => {
                        diagnostics.push(
                            Diagnostic::warning(
                                "W106",
                                format!(
                                    "unbounded `:parallelism :unlimited` opens one concurrent branch pair per item and hits the wave ticket cap ({MAX_WAVE_TICKETS}) on large collections"
                                ),
                                span,
                            )
                            .with_hint("bound concurrency explicitly, e.g. `^{:parallelism 16}`")
                            .with_param("limit", "unlimited")
                            .with_param("maxWaveTickets", MAX_WAVE_TICKETS),
                        );
                    }
                    Some(n) if *n > MAX_WAVE_TICKETS => {
                        diagnostics.push(
                            Diagnostic::warning(
                                "W106",
                                format!(
                                    "`:parallelism {n}` exceeds the wave lookahead ticket cap ({MAX_WAVE_TICKETS})"
                                ),
                                span,
                            )
                            .with_hint(format!(
                                "choose a `:parallelism` cap at or below {MAX_WAVE_TICKETS}"
                            ))
                            .with_param("limit", *n)
                            .with_param("maxWaveTickets", MAX_WAVE_TICKETS),
                        );
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_lisp::{EffectDeclaration, EffectImports, EffectName, EffectSignature, ImportName};
    use runtara_lisp_forms::NoForms;
    use serde_json::json;

    fn effects() -> EffectDeclarations {
        let mut decls = EffectDeclarations::new();
        for (name, has_start) in [
            ("store/get-order", true),
            ("sync/log", false),
            ("mail/send", false),
        ] {
            decls
                .declare(EffectDeclaration {
                    name: EffectName::parse(name).unwrap(),
                    imports: EffectImports {
                        call: ImportName::new("effects", name),
                        start: has_start
                            .then(|| ImportName::new("effects", &format!("{name}!start"))),
                        handed: None,
                    },
                    signature: EffectSignature::default(),
                    positional: Vec::new(),
                    kind: None,
                    clock: false,
                    starts_run: None,
                })
                .unwrap();
        }
        decls
    }

    fn run_horizon(body: &str) -> Vec<Diagnostic> {
        let src = format!(
            "(ns t (:require [store :as store] [sync :as sync] [mail :as mail]))\n(defn run [data]\n  {body})"
        );
        analyze_workflow(&src, &effects(), &NoForms).unwrap()
    }

    #[test]
    fn sm_horizon_detects_loop_growth_field_narrowing_false_parallelism_and_fanout() {
        // W101 on sm.rs LoopNext back-edge
        let w101 = run_horizon(
            "(loop [i 0 acc []]
               (if (< i 5)
                 (let [o (store/get-order {:id i})]
                   (recur (inc i) (conj acc o)))
                 acc))",
        );
        assert!(
            w101.iter()
                .any(|d| d.code == "W101" && d.params["binding"] == json!("acc")),
            "{w101:#?}"
        );

        // Automatic compiler field narrowing eliminates W103 for 2-arg static keyword reads on
        // effect results, pure map bindings, and nested static paths...
        let auto_narrowed = run_horizon(
            "(let [order (store/get-order {:id 1})
                   purem (assoc (:raw data) :tag \"x\")
                   _     (sync/log {:m 1})
                   _     (mail/send {:m 2})]
               {:id (:id order)
                :cid (:id (:customer order))
                :pid (get-in purem [:meta :id])})",
        );
        assert!(
            !auto_narrowed.iter().any(|d| d.code == "W103"),
            "compiler should auto-narrow effect results, pure map bindings, and nested paths: {auto_narrowed:#?}"
        );

        // ...while non-auto-narrowed bindings (e.g. 3-arg `get` with default, which distinguishes
        // missing key from `nil`) still report W103 on exact sm.rs live_in.
        let w103 = run_horizon(
            "(let [order (assoc (:raw data) :tag \"x\")
                   _     (sync/log {:m 1})
                   _     (mail/send {:m 2})]
               (get order :id \"fallback\"))",
        );
        assert!(
            w103.iter().any(|d| d.code == "W103"
                && d.params["binding"] == json!("order")
                && d.params["fields"] == json!(["id"])),
            "{w103:#?}"
        );

        // W104 on ForkPar with non-startable effects
        let w104 = run_horizon(
            "(let [a (future (sync/log {:m 1}))
                   b (future (mail/send {:m 2}))]
               [@a @b])",
        );
        assert!(w104.iter().any(|d| d.code == "W104"), "{w104:#?}");

        // W106 on unbounded ForkEach
        let w106 = run_horizon("(pmap (fn [id] (store/get-order {:id id})) (:ids data))");
        assert!(w106.iter().any(|d| d.code == "W106"), "{w106:#?}");
    }

    #[test]
    fn horizon_plan_reports_waves_elided_buffers_narrowed_bindings_and_suspension_points() {
        let src = "(ns t (:require [store :as store] [sync :as sync] [mail :as mail]))
(defn run [data]
  (let [order (store/get-order {:id 1})
        _     (mapv (fn [x] (sync/log {:x x})) (:ids data))
        kept  (mapv (fn [x] (mail/send {:x x})) (:ids data))
        a     (future (store/get-order {:id 2}))
        b     (future (store/get-order {:id 3}))
        ab    [@a @b]
        c     (future (sync/log {:m 1}))
        d     (future (mail/send {:m 2}))]
    {:id (:id order) :kept kept :ab ab :cd [@c @d]}))";
        let plan = inspect_horizon_plan(src, &effects(), &NoForms).unwrap();
        assert!(plan.ahead_enabled);
        assert!(!plan.branches.is_empty());
        assert!(
            plan.branches[0]
                .suspension_points
                .iter()
                .any(|sp| sp.kind == "effect"),
            "{plan:#?}"
        );
        assert!(
            plan.narrowed_bindings
                .iter()
                .any(|n| n.binding == "order" && n.fields == vec!["id"] && n.eliminated_sites >= 1),
            "{plan:#?}"
        );
        assert!(
            plan.each_buffers.iter().any(|e| e.elided)
                && plan.each_buffers.iter().any(|e| !e.elided),
            "expected both an elided and a kept Each buffer: {:#?}",
            plan.each_buffers
        );
        assert!(
            plan.waves.iter().any(|w| w.overlaps)
                && plan
                    .waves
                    .iter()
                    .any(|w| !w.overlaps && !w.blocking_effects.is_empty()),
            "expected both overlapping and blocking waves: {:#?}",
            plan.waves
        );
        // Must serialize cleanly as camelCase JSON.
        let json = serde_json::to_value(&plan).unwrap();
        assert_eq!(json["aheadEnabled"], json!(true));
        assert!(json["narrowedBindings"].is_array());
        assert!(json["budget"]["maxLiveSlots"].is_u64());
    }

    #[test]
    fn snapshot_budget_flags_nested_each_buffers_and_high_live_slots() {
        // 1. Nested sequential `mapv` inside `mapv` (both results kept) -> W108.
        let nested_mapv = "(ns t (:require [sync :as sync]))
(defn run [data]
  ^{:id \"outer\"}
  (mapv (fn [x]
          ^{:id \"inner\"}
          (mapv (fn [y] (sync/log {:x x :y y})) (:ys data)))
        (:xs data)))";
        let plan_nested = inspect_horizon_plan(nested_mapv, &effects(), &NoForms).unwrap();
        assert!(
            plan_nested.diagnostics.iter().any(|d| d.code == "W108"
                && d.params["depth"] == json!(2)
                && d.params["bufferCount"] == json!(2)),
            "expected W108 on nested mapv: {:#?}",
            plan_nested.diagnostics
        );
        assert_eq!(plan_nested.budget.max_live_buffers, 2);
        assert_eq!(plan_nested.budget.nested_buffer_sites.len(), 1);

        // 2. Kept sequential `mapv` inside `loop` -> W108.
        let mapv_in_loop = "(ns t (:require [sync :as sync]))
(defn run [data]
  (loop [i 0 out []]
    (if (< i 3)
      (let [batch (mapv (fn [x] (sync/log {:i i :x x})) (:xs data))]
        (recur (inc i) batch))
      out)))";
        let plan_loop = inspect_horizon_plan(mapv_in_loop, &effects(), &NoForms).unwrap();
        assert!(
            plan_loop.diagnostics.iter().any(|d| d.code == "W108"
                && d.params["depth"] == json!(2)
                && d.params["bufferCount"] == json!(1)),
            "expected W108 on mapv inside loop: {:#?}",
            plan_loop.diagnostics
        );
        assert_eq!(plan_loop.budget.nested_buffer_sites.len(), 1);

        // 3. Discarded inner `mapv` inside `mapv` or `loop` -> buffer elided -> NO W108!
        let elided_inner = "(ns t (:require [sync :as sync]))
(defn run [data]
  ^{:id \"outer\"}
  (mapv (fn [x]
          (let [_ ^{:id \"inner\"} (mapv (fn [y] (sync/log {:x x :y y})) (:ys data))]
            x))
        (:xs data)))";
        let plan_elided = inspect_horizon_plan(elided_inner, &effects(), &NoForms).unwrap();
        assert!(
            !plan_elided.diagnostics.iter().any(|d| d.code == "W108"),
            "elided inner mapv should not trigger W108: {:#?}",
            plan_elided.diagnostics
        );
        assert!(plan_elided.budget.nested_buffer_sites.is_empty());

        // 4. High live-slot suspension point (>= HIGH_LIVE_SLOT_THRESHOLD live slots) -> W109.
        let high_slots = "(ns t (:require [store :as store] [sync :as sync]))
(defn run [data]
  (let [v0  (store/get-order {:id 0})
        v1  (store/get-order {:id 1})
        v2  (store/get-order {:id 2})
        v3  (store/get-order {:id 3})
        v4  (store/get-order {:id 4})
        v5  (store/get-order {:id 5})
        v6  (store/get-order {:id 6})
        v7  (store/get-order {:id 7})
        v8  (store/get-order {:id 8})
        v9  (store/get-order {:id 9})
        v10 (store/get-order {:id 10})
        v11 (store/get-order {:id 11})
        _   (sync/log {:m \"suspend\"})]
    [v0 v1 v2 v3 v4 v5 v6 v7 v8 v9 v10 v11]))";
        let plan_high = inspect_horizon_plan(high_slots, &effects(), &NoForms).unwrap();
        assert!(
            plan_high.diagnostics.iter().any(|d| d.code == "W109"
                && d.params["liveSlots"].as_u64().unwrap() >= HIGH_LIVE_SLOT_THRESHOLD as u64
                && d.params["threshold"] == json!(HIGH_LIVE_SLOT_THRESHOLD)),
            "expected W109 on high live-slot suspension: {:#?}",
            plan_high.diagnostics
        );
        assert!(plan_high.budget.max_live_slots >= HIGH_LIVE_SLOT_THRESHOLD);
        assert!(!plan_high.budget.high_live_slot_sites.is_empty());

        // Verify all emitted diagnostics strictly conform to DIAGNOSTIC_PARAMS.
        for diag in plan_nested
            .diagnostics
            .iter()
            .chain(plan_loop.diagnostics.iter())
            .chain(plan_high.diagnostics.iter())
        {
            let allowed = runtara_lisp::span::DIAGNOSTIC_PARAMS
                .iter()
                .find(|(code, _)| *code == diag.code)
                .map(|(_, ps)| *ps)
                .unwrap_or(&[]);
            for key in diag.params.keys() {
                assert!(
                    allowed.contains(&key.as_str()),
                    "unexpected param `{key}` on {} (allowed: {allowed:?})",
                    diag.code
                );
            }
        }
    }
}

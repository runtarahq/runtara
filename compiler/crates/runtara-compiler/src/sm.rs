// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Stackless coarse-grained state-machine IR (`CompiledBranch`), single-pass lowering from the
//! general kernel (`GExpr`), liveness / definite-assignment analysis, and static verifier
//! (`verify_program`).
//!
//! Every workflow branch (`run`, each `Parallel` body, and each overlapping `Each` body) lowers
//! in a single deterministic AST traversal to a flat array of coarse basic blocks (`Block`)
//! whose static metadata (`open_groups`, `deadline_depth`, `path_entries`, `err_pc`, `live_in`,
//! `live_buffers_in`) is verified against every control-flow and error-unwinding edge.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;

use runtara_lisp::pure_expr::PureExprOp;
use runtara_lisp::span::Span;
use runtara_lisp::{CoreType, EffectDeclarations, EffectName, HandedImport, ImportName};
use runtara_lisp_forms::{EffectCall, FailPlace, GBinding, GExpr, GPattern, Handler, Step};
use runtara_lisp_rt::tables::{BranchMeta, Entry, OrderPassSpec, PassMode, StateMeta, Tables};
use serde_json::Value;

use crate::emit_pure::{RUNTARA, Role};
use crate::liveness::{self, StepLiveness};
use crate::workflow::{CompileError, Live};

pub type BranchId = u32;
pub type StateId = u32;
pub type SlotId = u32;
pub type BufferId = u32;

/// An external function imported by the lowered program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Imported {
    pub module: String,
    pub name: String,
    pub effects: Vec<EffectName>,
    pub role: Role,
}

/// Complete lowered program: root branch `0`, child branches `1..`, tables, spans, imports, and
/// precomputed per-site / per-state live maps.
#[derive(Debug, Clone)]
pub struct CompiledProgram {
    pub branches: Vec<CompiledBranch>,
    pub tables: Tables,
    pub step_spans: Vec<Option<Span>>,
    pub site_spans: Vec<Option<Span>>,
    pub synthetic_sites: Vec<bool>,
    pub fail_spans: Vec<Option<Span>>,
    pub imported: Vec<Imported>,
    pub has_plug: bool,
    pub ahead: bool,
    pub undeclared: Vec<EffectName>,
    pub no_clock: bool,
    /// Per-site live map (aligned with `tables.sites`), populated for every site in every
    /// branch from `blocks[site_pc].live_in` and `live_buffers_in`.
    pub site_live: Vec<Option<Vec<Live>>>,
    /// Per-branch, per-capturable-pc live map (used by `Description` and tests).
    pub branch_live: Vec<BTreeMap<StateId, Vec<Live>>>,
    /// Maximum total path depth across the nested branch call graph (used to size
    /// `path_scratch`).
    pub max_path_depth: u32,
}

/// Record of a binding automatically narrowed before downstream suspensions by hoisting
/// static keyword field projections right after the binding was produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NarrowedSlot {
    pub binding: String,
    pub fields: Vec<String>,
    pub eliminated_sites: u32,
}

/// One compiled stackless branch.
#[derive(Debug, Clone)]
pub struct CompiledBranch {
    pub id: BranchId,
    pub group: Option<u32>,
    pub is_each_item: bool,
    pub defer_error: bool,
    pub num_params: u32,
    pub num_slots: u32,
    pub num_buffers: u32,
    pub entry: StateId,
    pub blocks: Vec<Block>,
    /// Human-readable `Live` label for each `SlotId` (`0..num_slots`).
    pub slot_names: Vec<Live>,
    /// Maximum branch-local path depth (`path_entries.len()`).
    pub max_local_path_depth: u32,
    /// Bindings automatically narrowed by [`narrow_live_fields`].
    pub narrowed_slots: Vec<NarrowedSlot>,
}

/// One coarse basic block in a [`CompiledBranch`].
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub ops: Vec<PureOp>,
    pub term: Term,
    pub err_pc: Option<StateId>,
    /// Enclosing named groups opened inside this branch, innermost first.
    pub open_groups: Vec<u32>,
    /// Branch-local path entries relative to branch start, outermost first.
    pub path_entries: Vec<Entry>,
    pub deadline_depth: u32,
    /// Sorted, deduplicated `SlotId`s live on entry to this block.
    pub live_in: Vec<SlotId>,
    /// Active sequential `Each` buffers live on entry to this block, sorted by `BufferId`.
    pub live_buffers_in: Vec<BufferLive>,
}

/// An active sequential `Each` buffer live across a block boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BufferLive {
    pub buf: BufferId,
    pub items_slot: SlotId,
    pub count_slot: SlotId,
    /// Branch-local path depth (index into `Block::path_entries`) where the pass counter lives.
    pub at_depth: u32,
}

/// A child branch invocation inside [`Term::ForkPar`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParChild {
    pub name: String,
    pub branch: BranchId,
    pub captures: Vec<SlotId>,
}

/// A pure / non-suspending operation inside a coarse basic block.
#[derive(Debug, Clone, PartialEq)]
pub enum PureOp {
    /// Pure sub-expression evaluated into a fresh `dst` slot.
    EvalPure {
        dst: SlotId,
        reads: Vec<SlotId>,
        expr: Box<GExpr>,
        /// Mapping from free local names in `expr` to `SlotId`s.
        bound_locals: Vec<(String, SlotId)>,
        /// Pre-assigned `tables.fails` IDs for any `GExpr::Fail` inside `expr`, in `GExpr::walk` order.
        fail_ids: Vec<u32>,
    },
    /// Infallible slot move (used in infallible join / `Recur` tail blocks).
    Assign { dst: SlotId, src: SlotId },
    /// Look up `key` in `src` map via `rt_field(src, key, 0)` (0 when missing).
    BindKeyField {
        src: SlotId,
        key: String,
        dst: SlotId,
    },
    /// Validate `src` is a vector or nil (`rt_positional`).
    DestructureVectorCheck { src: SlotId },
    /// Read positional element `index` from `src` (`rt_item`).
    VectorItem {
        src: SlotId,
        index: u32,
        dst: SlotId,
    },
    /// Read tail slice from `from` of `src` (`rt_tail`).
    VectorTail { src: SlotId, from: u32, dst: SlotId },
    /// Convert sequence `src` into a vector (`rt_seq_items`).
    SeqItems { src: SlotId, dst: SlotId },
    /// Allocate a sequential `Each` result buffer sized to `items_slot`'s length.
    InitEachBuffer {
        buf: BufferId,
        items_slot: SlotId,
        count_dst: SlotId,
    },
    /// Bind the current `Each` item (and optional index) at pass counter `depth`.
    EachBindItem {
        items_slot: SlotId,
        depth: u32,
        item_dst: SlotId,
        index_dst: Option<SlotId>,
    },
    /// Store `val_slot` into sequential `Each` buffer `buf` at pass counter `depth`.
    EachStoreResult {
        buf: BufferId,
        depth: u32,
        val_slot: SlotId,
    },
    /// Build final vector from `buf[0..count_slot]` and free `buf`.
    EachFinish {
        buf: BufferId,
        count_slot: SlotId,
        dst: SlotId,
    },
    /// Build map `{name: slot, ...}` from finished child results.
    BuildParMap {
        entries: Vec<(String, SlotId)>,
        dst: SlotId,
    },
}

/// Control-transfer or durable-effect terminator of a coarse basic block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Term {
    Jump {
        next: StateId,
    },
    Branch {
        cond: SlotId,
        then_pc: StateId,
        else_pc: StateId,
    },
    BranchIfZero {
        val: SlotId,
        zero_pc: StateId,
        nonzero_pc: StateId,
    },
    LoopInit {
        depth: u32,
        body_pc: StateId,
    },
    LoopNext {
        depth: u32,
        body_pc: StateId,
    },
    LoopExit {
        depth: u32,
        next: StateId,
    },
    LoopExitErr {
        depth: u32,
        next_err: Option<StateId>,
    },
    EachInit {
        depth: u32,
        items_slot: SlotId,
        count_slot: Option<SlotId>,
        body_pc: StateId,
        done_pc: StateId,
    },
    EachNext {
        depth: u32,
        items_slot: SlotId,
        count_slot: Option<SlotId>,
        body_pc: StateId,
        done_pc: StateId,
    },
    EachExitErr {
        buf: Option<BufferId>,
        depth: u32,
        next_err: Option<StateId>,
    },
    Effect {
        site: u32,
        input_slot: SlotId,
        options_slot: Option<SlotId>,
        dst: SlotId,
        next: StateId,
    },
    EnterGroup {
        group: u32,
        dst: SlotId,
        body_pc: StateId,
        skip_pc: StateId,
    },
    ExitGroupOk {
        group: u32,
        val_slot: SlotId,
        next: StateId,
    },
    ExitGroupErr {
        group: u32,
        next_err: Option<StateId>,
    },
    EnterDeadline {
        now_slot: SlotId,
        millis_slot: SlotId,
        body_pc: StateId,
    },
    LeaveDeadlineOk {
        next: StateId,
    },
    LeaveDeadlineErr {
        next_err: Option<StateId>,
    },
    Catch {
        err_slot: SlotId,
        handler_pc: StateId,
    },
    ForkPar {
        step_groups: Vec<u32>,
        children: Vec<ParChild>,
        dst: SlotId,
        next: StateId,
    },
    ForkEach {
        each_group: u32,
        depth: u32,
        branch: BranchId,
        items_slot: SlotId,
        count_slot: SlotId,
        captures: Vec<SlotId>,
        has_index: bool,
        limit: Option<u32>,
        dst: SlotId,
        next: StateId,
    },
    Fail {
        err_slot: SlotId,
    },
    Return {
        val_slot: SlotId,
    },
}

/// Static verification error returned by [`verify_program`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyError {
    pub branch: Option<BranchId>,
    pub pc: Option<StateId>,
    pub message: String,
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.branch, self.pc) {
            (Some(b), Some(pc)) => write!(f, "branch {b} pc {pc}: {}", self.message),
            (Some(b), None) => write!(f, "branch {b}: {}", self.message),
            (None, _) => write!(f, "{}", self.message),
        }
    }
}

impl std::error::Error for VerifyError {}

/// Skip pure-assign `Jump` blocks starting from `start_pc` (bounded by block count),
/// returning the first non-assign-`Jump` block if reached.
fn skip_assign_jumps(branch: &CompiledBranch, mut pc: StateId) -> Option<(StateId, &Block)> {
    for _ in 0..branch.blocks.len() {
        let blk = branch.blocks.get(pc as usize)?;
        if !blk.ops.iter().all(|op| matches!(op, PureOp::Assign { .. })) {
            return None;
        }
        if let Term::Jump { next } = blk.term {
            pc = next;
        } else {
            return Some((pc, blk));
        }
    }
    None
}

/// Whether `start_pc` flows directly through pure-assign `Jump` blocks into an
/// `ExitGroupOk` block (whose ops are also assign-only).
pub fn reaches_exit_group_ok(branch: &CompiledBranch, start_pc: StateId) -> bool {
    matches!(
        skip_assign_jumps(branch, start_pc),
        Some((_, blk)) if matches!(blk.term, Term::ExitGroupOk { .. })
    )
}

/// Target `pc` for a post-effect periodic checkpoint: if `effect_next` immediately
/// flows into one or more consecutive `ExitGroupOk` blocks (through pure-assign `Jump`s),
/// returns the block right after the outermost consecutive `ExitGroupOk` so the closed
/// groups are already popped from `open_groups`; otherwise returns `effect_next`.
pub fn post_effect_checkpoint_pc(branch: &CompiledBranch, effect_next: StateId) -> StateId {
    let mut cur = effect_next;
    let mut last_after_exit = None;
    for _ in 0..branch.blocks.len() {
        let Some((_, blk)) = skip_assign_jumps(branch, cur) else {
            break;
        };
        let Term::ExitGroupOk { next, .. } = blk.term else {
            break;
        };
        last_after_exit = Some(next);
        cur = next;
    }
    last_after_exit.unwrap_or(effect_next)
}

// ============================================================================
// Single-pass lowering
// ============================================================================

/// Lower a general kernel expression into a verified [`CompiledProgram`].
///
/// Runs `check_tree`, `settle`, and conservative step `liveness`, then lowers in a single pass
/// (zero double emission), computes per-block `live_in` and `live_buffers_in`, populates
/// `tables.branches`, `site_live`, `branch_live`, and `max_path_depth`, and checks `StepId`
/// validity and `Tables::check_keys`.
pub fn lower_to_branches(
    expr: &GExpr,
    effects: Option<&EffectDeclarations>,
    has_plug: bool,
) -> Result<CompiledProgram, CompileError> {
    check_tree(expr)?;
    let settled = crate::settle::settle(expr);
    let liveness = liveness::analyze(&settled);

    let mut ctx = LowerCtx {
        effects,
        has_plug,
        ahead: effects.is_some_and(|e| e.iter().any(|d| d.imports.start.is_some())),
        tables: Tables::default(),
        step_spans: Vec::new(),
        site_spans: Vec::new(),
        fail_spans: Vec::new(),
        synthetic_sites: Vec::new(),
        imported: Vec::new(),
        calls_recorded: HashSet::new(),
        starts_recorded: HashSet::new(),
        handed_recorded: HashSet::new(),
        waits_recorded: false,
        site_ordinals: BTreeMap::new(),
        seq_ranks: BTreeMap::new(),
        undeclared: Vec::new(),
        no_clock: false,
        liveness,
        branches: Vec::new(),
    };

    let root_id = ctx.alloc_branch(None, false, false, 0, Vec::new());
    debug_assert_eq!(root_id, 0);
    let mut bctx = BranchCtx::new(root_id, None, Vec::new(), Vec::new(), Vec::new(), false);
    let entry_pc = bctx.alloc_block(Vec::new(), Vec::new(), 0, None);
    debug_assert_eq!(entry_pc, 0);
    let tail = ctx.lower_tail(&mut bctx, &settled, entry_pc, None);
    match tail {
        TailResult::Value { slot, block } => {
            bctx.set_term(block, Term::Return { val_slot: slot });
        }
        TailResult::Diverged => {
            return Err(CompileError::Tree(
                "a `recur` outside an effectful loop".to_string(),
            ));
        }
    }
    ctx.finish_branch(bctx);

    if !ctx.undeclared.is_empty() {
        let mut names = std::mem::take(&mut ctx.undeclared);
        names.sort();
        names.dedup();
        return Err(CompileError::Undeclared(names));
    }
    if ctx.no_clock {
        return Err(CompileError::NoClock);
    }
    if let Some(group) = ctx
        .tables
        .groups
        .iter()
        .find(|g| runtara_durable_keys::validate_step_id(&g.step_id).is_err())
    {
        return Err(CompileError::StepId(group.step_id.clone()));
    }
    ctx.tables.check_keys().map_err(CompileError::Tables)?;

    // Run backward liveness on every branch, automatically narrow effect-result bindings
    // that are only ever projected via 1–4 static keyword lookups across suspensions, then
    // populate `tables.branches`, `site_live`, `branch_live`, and `max_path_depth`.
    for branch in &mut ctx.branches {
        compute_branch_liveness(branch);
        narrow_live_fields(branch);
    }

    let mut branch_live = Vec::with_capacity(ctx.branches.len());
    let mut site_live = vec![None; ctx.tables.sites.len()];
    ctx.tables.branches.clear();

    for branch in &ctx.branches {
        let mut states = BTreeMap::new();
        let mut bl = BTreeMap::new();
        let mut capturable_pcs = BTreeSet::new();
        for (pc_idx, blk) in branch.blocks.iter().enumerate() {
            let pc = pc_idx as u32;
            match blk.term {
                Term::Effect { next, .. } => {
                    capturable_pcs.insert(pc);
                    capturable_pcs.insert(post_effect_checkpoint_pc(branch, next));
                }
                Term::ForkPar { .. } | Term::ForkEach { .. } => {
                    capturable_pcs.insert(pc);
                }
                _ => {}
            }
        }
        for pc in capturable_pcs {
            let blk = &branch.blocks[pc as usize];
            states.insert(
                pc,
                StateMeta {
                    open_groups: blk.open_groups.clone(),
                    deadline_depth: blk.deadline_depth,
                },
            );
            let mut lives: Vec<Live> = blk
                .live_in
                .iter()
                .filter(|&&s| s >= branch.num_params)
                .map(|&s| branch.slot_names[s as usize].clone())
                .collect();
            for _ in &blk.live_buffers_in {
                lives.push(Live::EachResults);
            }
            bl.insert(pc, lives);
        }
        for (pc_idx, blk) in branch.blocks.iter().enumerate() {
            if let Term::Effect { site, .. } = blk.term {
                let pc = pc_idx as u32;
                site_live[site as usize] = bl.get(&pc).cloned();
            }
        }
        ctx.tables.branches.push(BranchMeta {
            group: branch.group,
            is_each_item: branch.is_each_item,
            num_states: branch.blocks.len() as u32,
            states,
        });
        branch_live.push(bl);
    }

    let max_path_depth = compute_max_path_depth(&ctx.branches);

    Ok(CompiledProgram {
        branches: ctx.branches,
        tables: ctx.tables,
        step_spans: ctx.step_spans,
        site_spans: ctx.site_spans,
        synthetic_sites: ctx.synthetic_sites,
        fail_spans: ctx.fail_spans,
        imported: ctx.imported,
        has_plug: ctx.has_plug,
        ahead: ctx.ahead,
        undeclared: Vec::new(),
        no_clock: false,
        site_live,
        branch_live,
        max_path_depth,
    })
}

/// Validates structural kernel invariants before lowering.
fn check_tree(body: &GExpr) -> Result<(), CompileError> {
    let refuse = |what: &str| Err(CompileError::Tree(what.to_string()));
    let mut stepped: HashSet<*const GExpr> = HashSet::new();
    body.walk(&mut |e| {
        if let GExpr::Group {
            step: Some(_),
            body,
            handler,
        } = e
        {
            let mut mark = |inner: &GExpr| {
                if matches!(
                    inner,
                    GExpr::Loop {
                        track_path: true,
                        ..
                    } | GExpr::Each { .. }
                ) {
                    stepped.insert(inner as *const GExpr);
                }
            };
            body.walk(&mut mark);
            if let Some(h) = handler {
                h.body.walk(&mut mark);
            }
        }
    });
    let mut problem: Option<&str> = None;
    body.walk(&mut |e| match e {
        GExpr::Loop {
            track_path: true, ..
        }
        | GExpr::Each { .. }
            if !stepped.contains(&(e as *const GExpr)) =>
        {
            problem.get_or_insert("a loop or mapping form with no step around it");
        }
        GExpr::Loop {
            track_path: false, ..
        } => {
            let mut effectful = false;
            e.walk(&mut |inner| {
                effectful |= matches!(
                    inner,
                    GExpr::Effect(_) | GExpr::Deadline { .. } | GExpr::Group { step: Some(_), .. }
                );
            });
            if effectful {
                problem.get_or_insert("an effect or a step inside a pure loop");
            }
        }
        GExpr::Parallel { bodies } if bodies.iter().any(|b| !b.body.is_step()) => {
            problem.get_or_insert("a parallel body that is not a step of its own");
        }
        _ => {}
    });
    match problem {
        Some(what) => refuse(what),
        None => Ok(()),
    }
}

struct LowerCtx<'d> {
    effects: Option<&'d EffectDeclarations>,
    has_plug: bool,
    ahead: bool,
    tables: Tables,
    step_spans: Vec<Option<Span>>,
    site_spans: Vec<Option<Span>>,
    fail_spans: Vec<Option<Span>>,
    synthetic_sites: Vec<bool>,
    imported: Vec<Imported>,
    calls_recorded: HashSet<EffectName>,
    starts_recorded: HashSet<EffectName>,
    handed_recorded: HashSet<EffectName>,
    waits_recorded: bool,
    site_ordinals: BTreeMap<Option<u32>, u32>,
    seq_ranks: BTreeMap<Option<u32>, u32>,
    undeclared: Vec<EffectName>,
    no_clock: bool,
    liveness: HashMap<*const GExpr, StepLiveness>,
    branches: Vec<CompiledBranch>,
}

struct LoopTarget {
    depth: u32,
    header_pc: StateId,
    carried: Vec<SlotId>,
    open_groups_len: usize,
    deadline_depth: u32,
    err_pc: Option<StateId>,
}

struct BranchCtx {
    id: BranchId,
    group: Option<u32>,
    is_each_item: bool,
    defer_error: bool,
    num_params: u32,
    slot_names: Vec<Live>,
    num_buffers: u32,
    blocks: Vec<Block>,
    bound: Vec<(String, SlotId)>,
    local_open_groups: Vec<u32>,
    global_open_groups: Vec<u32>,
    local_path_entries: Vec<Entry>,
    global_path_entries: Vec<Entry>,
    local_deadline_depth: u32,
    active_buffers: Vec<BufferLive>,
    loops: Vec<LoopTarget>,
    in_ahead: bool,
    /// When lowering a `Parallel` body, all groups whose `parent` matches the enclosing parent
    /// share this `seq_rank` so sibling branches compare `Concurrent`.
    par_shared_rank: Option<(Option<u32>, u32)>,
    /// Tracks whether `first_step` was found while lowering a `Parallel` body.
    first_step: Option<u32>,
    max_local_path_depth: u32,
}

impl BranchCtx {
    fn new(
        id: BranchId,
        group: Option<u32>,
        global_open_groups: Vec<u32>,
        global_path_entries: Vec<Entry>,
        slot_names: Vec<Live>,
        is_each_item: bool,
    ) -> Self {
        Self {
            id,
            group,
            is_each_item,
            defer_error: false,
            num_params: slot_names.len() as u32,
            slot_names,
            num_buffers: 0,
            blocks: Vec::new(),
            bound: Vec::new(),
            local_open_groups: Vec::new(),
            global_open_groups,
            local_path_entries: Vec::new(),
            global_path_entries,
            local_deadline_depth: 0,
            active_buffers: Vec::new(),
            loops: Vec::new(),
            in_ahead: false,
            par_shared_rank: None,
            first_step: None,
            max_local_path_depth: 0,
        }
    }

    fn alloc_slot(&mut self, label: Live) -> SlotId {
        let id = self.slot_names.len() as SlotId;
        self.slot_names.push(label);
        id
    }

    fn alloc_buffer(&mut self) -> BufferId {
        let id = self.num_buffers;
        self.num_buffers += 1;
        id
    }

    fn alloc_block(
        &mut self,
        open_groups: Vec<u32>,
        path_entries: Vec<Entry>,
        deadline_depth: u32,
        err_pc: Option<StateId>,
    ) -> StateId {
        self.max_local_path_depth = self.max_local_path_depth.max(path_entries.len() as u32);
        let id = self.blocks.len() as StateId;
        let mut live_buffers_in = self.active_buffers.clone();
        live_buffers_in.sort_by_key(|b| b.buf);
        self.blocks.push(Block {
            ops: Vec::new(),
            term: Term::Jump { next: id },
            err_pc,
            open_groups,
            path_entries,
            deadline_depth,
            live_in: Vec::new(),
            live_buffers_in,
        });
        id
    }

    fn alloc_block_cur(&mut self, err_pc: Option<StateId>) -> StateId {
        let og = self.local_open_groups.clone();
        let pe = self.local_path_entries.clone();
        let dd = self.local_deadline_depth;
        self.alloc_block(og, pe, dd, err_pc)
    }

    fn push_op(&mut self, block: StateId, op: PureOp) {
        self.blocks[block as usize].ops.push(op);
    }

    fn set_term(&mut self, block: StateId, term: Term) {
        self.blocks[block as usize].term = term;
    }

    fn lookup_local(&self, name: &str) -> Option<SlotId> {
        self.bound
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, s)| *s)
    }

    fn enter_group(&mut self, gid: u32, is_local: bool) {
        if is_local {
            self.local_open_groups.insert(0, gid);
        }
        self.global_open_groups.insert(0, gid);
    }

    fn leave_group(&mut self, is_local: bool) {
        if is_local {
            self.local_open_groups.remove(0);
        }
        self.global_open_groups.remove(0);
    }

    fn enter_path(&mut self, entry: Entry) {
        self.local_path_entries.push(entry);
        self.global_path_entries.push(entry);
    }

    fn leave_path(&mut self) {
        self.local_path_entries.pop();
        self.global_path_entries.pop();
    }
}

enum TailResult {
    Value { slot: SlotId, block: StateId },
    Diverged,
}

impl<'d> LowerCtx<'d> {
    fn alloc_branch(
        &mut self,
        group: Option<u32>,
        is_each_item: bool,
        defer_error: bool,
        num_params: u32,
        slot_names: Vec<Live>,
    ) -> BranchId {
        let id = self.branches.len() as BranchId;
        self.branches.push(CompiledBranch {
            id,
            group,
            is_each_item,
            defer_error,
            num_params,
            num_slots: slot_names.len() as u32,
            num_buffers: 0,
            entry: 0,
            blocks: Vec::new(),
            slot_names,
            max_local_path_depth: 0,
            narrowed_slots: Vec::new(),
        });
        id
    }

    fn finish_branch(&mut self, bctx: BranchCtx) {
        let id = bctx.id as usize;
        self.branches[id] = CompiledBranch {
            id: bctx.id,
            group: bctx.group,
            is_each_item: bctx.is_each_item,
            defer_error: bctx.defer_error,
            num_params: bctx.num_params,
            num_slots: bctx.slot_names.len() as u32,
            num_buffers: bctx.num_buffers,
            entry: 0,
            blocks: bctx.blocks,
            slot_names: bctx.slot_names,
            max_local_path_depth: bctx.max_local_path_depth,
            narrowed_slots: Vec::new(),
        };
    }

    fn bump_seq_rank(&mut self, parent: Option<u32>) -> u32 {
        let entry = self.seq_ranks.entry(parent).or_insert(0);
        let rank = *entry;
        *entry += 1;
        rank
    }

    fn clock(&self) -> Option<EffectName> {
        self.effects?
            .iter()
            .find(|d| d.clock)
            .map(|d| d.name.clone())
    }

    fn has_startable_effect(&self, expr: &GExpr) -> bool {
        let Some(effects) = self.effects else {
            return false;
        };
        let clock_startable = self
            .clock()
            .and_then(|c| effects.get(c.namespace(), c.member()))
            .is_some_and(|d| d.imports.start.is_some());
        let mut found = false;
        expr.walk(&mut |node| match node {
            GExpr::Effect(call) => {
                if effects
                    .get(call.effect.namespace(), call.effect.member())
                    .is_some_and(|d| d.imports.start.is_some())
                {
                    found = true;
                }
            }
            GExpr::Deadline { .. } if clock_startable => {
                found = true;
            }
            _ => {}
        });
        found
    }

    fn note_import(&mut self, name: &ImportName, effect: Option<&EffectName>, role: Role) {
        if let Some(known) = self
            .imported
            .iter_mut()
            .find(|k| k.module == name.module && k.name == name.name)
        {
            if let Some(effect) = effect
                && !known.effects.contains(effect)
            {
                known.effects.push(effect.clone());
            }
        } else {
            self.imported.push(Imported {
                module: name.module.clone(),
                name: name.name.clone(),
                effects: effect.cloned().into_iter().collect(),
                role,
            });
        }
    }

    fn record_waits(&mut self) {
        if self.waits_recorded {
            return;
        }
        self.waits_recorded = true;
        self.note_import(&ImportName::new(RUNTARA, "wait"), None, Role::Wait);
        self.note_import(&ImportName::new(RUNTARA, "take"), None, Role::Take);
    }

    fn record_handed(&mut self, effect: &EffectName, handed: &HandedImport) {
        if self.handed_recorded.insert(effect.clone()) {
            let _ = CoreType::I32; // keep CoreType import live if needed
            self.note_import(&handed.import, Some(effect), Role::Handed);
        }
    }

    fn alloc_site(&mut self, bctx: &BranchCtx, call: &EffectCall, synthetic: bool) -> Option<u32> {
        let name = &call.effect;
        let Some(declared) = self
            .effects
            .and_then(|e| e.get(name.namespace(), name.member()))
        else {
            self.undeclared.push(name.clone());
            return None;
        };
        if let Some(handed) = &declared.imports.handed {
            self.record_handed(name, handed);
        }
        if self.calls_recorded.insert(name.clone()) {
            self.note_import(&declared.imports.call, Some(name), Role::Call);
        }
        if bctx.in_ahead
            && let Some(start) = &declared.imports.start
            && self.starts_recorded.insert(name.clone())
        {
            self.note_import(start, Some(name), Role::Start);
        }
        let enclosing = bctx.global_open_groups.first().copied();
        let ord_entry = self.site_ordinals.entry(enclosing).or_insert(0);
        let ordinal = *ord_entry;
        *ord_entry += 1;
        let seq_rank = self.bump_seq_rank(enclosing);
        let site_id = self.tables.sites.len() as u32;
        self.tables.sites.push(runtara_lisp_rt::tables::Site {
            effect: name.to_string(),
            group: enclosing,
            ordinal,
            path: bctx.global_path_entries.clone(),
            required: declared
                .signature
                .required_inputs()
                .map(|input| runtara_lisp_rt::tables::RequiredInput {
                    name: input.name.clone(),
                    data_type: input.data_type.map_or("any", |t| t.as_str()).to_string(),
                })
                .collect(),
            seq_rank,
        });
        self.site_spans.push(call.span);
        self.synthetic_sites.push(synthetic);
        Some(site_id)
    }

    fn alloc_group(&mut self, bctx: &mut BranchCtx, node: &GExpr, step: &Step) -> u32 {
        let liveness = self
            .liveness
            .get(&(node as *const GExpr))
            .copied()
            .unwrap_or_default();
        let parent = bctx.global_open_groups.first().copied();
        let seq_rank = match bctx.par_shared_rank {
            Some((par_parent, rank)) if par_parent == parent => rank,
            _ => self.bump_seq_rank(parent),
        };
        let gid = self.tables.groups.len() as u32;
        self.tables.groups.push(runtara_lisp_rt::tables::Group {
            step_id: step.id.clone(),
            kind: step.kind.clone(),
            effect: step.effect.clone(),
            name: step.name.clone(),
            path: bctx.global_path_entries.clone(),
            parent,
            id_from: step.id_from,
            result_used: liveness.result_used,
            caught: liveness.caught,
            seq_rank,
            pass_modes: Vec::new(),
        });
        self.step_spans.push(step.span);
        if bctx.first_step.is_none() {
            bctx.first_step = Some(gid);
        }
        gid
    }

    fn alloc_fail(&mut self, bctx: &BranchCtx, node: &GExpr, place: &FailPlace) -> u32 {
        let caught = self
            .liveness
            .get(&(node as *const GExpr))
            .is_none_or(|l| l.caught);
        let group = bctx.global_open_groups.first().copied();
        let fid = self.tables.fails.len() as u32;
        self.tables.fails.push(runtara_lisp_rt::tables::Fail {
            id: place.id.clone(),
            id_from: place.id_from,
            group,
            path: bctx.global_path_entries.clone(),
            caught,
        });
        self.fail_spans.push(place.span);
        fid
    }

    /// Lower an expression known to fall through to a value (non-`Recur` position).
    fn lower_to_slot(
        &mut self,
        bctx: &mut BranchCtx,
        expr: &GExpr,
        block: StateId,
        err_pc: Option<StateId>,
        label: Live,
    ) -> (SlotId, StateId) {
        if let GExpr::Local { name } = expr
            && let Some(slot) = bctx.lookup_local(name)
        {
            return (slot, block);
        }
        match self.lower_tail(bctx, expr, block, err_pc) {
            TailResult::Value { slot, block } => {
                if label != Live::Let(None)
                    && let Some(slot_label) = bctx.slot_names.get_mut(slot as usize)
                    && *slot_label == Live::Let(None)
                {
                    *slot_label = label;
                }
                (slot, block)
            }
            TailResult::Diverged => {
                unreachable!("non-tail expression cannot diverge via recur: {expr:?}")
            }
        }
    }

    /// Lower `expr` in tail position of the current block.
    fn lower_tail(
        &mut self,
        bctx: &mut BranchCtx,
        expr: &GExpr,
        block: StateId,
        err_pc: Option<StateId>,
    ) -> TailResult {
        if can_eval_pure(expr) {
            let slot = self.emit_eval_pure(bctx, expr, block, Live::Let(None));
            return TailResult::Value { slot, block };
        }
        match expr {
            GExpr::Vector { items } => {
                let (cur, tmps) = self.lower_arg_list(bctx, items, block, err_pc);
                let synthetic = GExpr::Vector {
                    items: tmps
                        .iter()
                        .enumerate()
                        .map(|(i, _)| GExpr::Local {
                            name: format!("__sm{i}"),
                        })
                        .collect(),
                };
                let dst = self.emit_synthetic_pure(bctx, &synthetic, &tmps, cur);
                TailResult::Value {
                    slot: dst,
                    block: cur,
                }
            }
            GExpr::Set { items } => {
                let (cur, tmps) = self.lower_arg_list(bctx, items, block, err_pc);
                let synthetic = GExpr::Set {
                    items: tmps
                        .iter()
                        .enumerate()
                        .map(|(i, _)| GExpr::Local {
                            name: format!("__sm{i}"),
                        })
                        .collect(),
                };
                let dst = self.emit_synthetic_pure(bctx, &synthetic, &tmps, cur);
                TailResult::Value {
                    slot: dst,
                    block: cur,
                }
            }
            GExpr::Entries { entries } => {
                let flat: Vec<GExpr> = entries
                    .iter()
                    .flat_map(|(k, v)| [k.clone(), v.clone()])
                    .collect();
                let (cur, tmps) = self.lower_arg_list(bctx, &flat, block, err_pc);
                let synthetic = GExpr::Entries {
                    entries: (0..entries.len())
                        .map(|i| {
                            (
                                GExpr::Local {
                                    name: format!("__sm{}", 2 * i),
                                },
                                GExpr::Local {
                                    name: format!("__sm{}", 2 * i + 1),
                                },
                            )
                        })
                        .collect(),
                };
                let dst = self.emit_synthetic_pure(bctx, &synthetic, &tmps, cur);
                TailResult::Value {
                    slot: dst,
                    block: cur,
                }
            }
            GExpr::Call { op, args } => {
                let (cur, tmps) = self.lower_arg_list(bctx, args, block, err_pc);
                let synthetic = GExpr::Call {
                    op: *op,
                    args: tmps
                        .iter()
                        .enumerate()
                        .map(|(i, _)| GExpr::Local {
                            name: format!("__sm{i}"),
                        })
                        .collect(),
                };
                let dst = self.emit_synthetic_pure(bctx, &synthetic, &tmps, cur);
                TailResult::Value {
                    slot: dst,
                    block: cur,
                }
            }
            GExpr::Fail { place, args } => {
                let (cur, tmps) = self.lower_arg_list(bctx, args, block, err_pc);
                let fid = self.alloc_fail(bctx, expr, place);
                let synthetic = GExpr::Fail {
                    place: place.clone(),
                    args: tmps
                        .iter()
                        .enumerate()
                        .map(|(i, _)| GExpr::Local {
                            name: format!("__sm{i}"),
                        })
                        .collect(),
                };
                let dst = bctx.alloc_slot(Live::Let(None));
                let mut bound_locals = Vec::new();
                let mut reads = Vec::new();
                for (i, &s) in tmps.iter().enumerate() {
                    bound_locals.push((format!("__sm{i}"), s));
                    reads.push(s);
                }
                reads.sort_unstable();
                reads.dedup();
                bctx.push_op(
                    cur,
                    PureOp::EvalPure {
                        dst,
                        reads,
                        expr: Box::new(synthetic),
                        bound_locals,
                        fail_ids: vec![fid],
                    },
                );
                TailResult::Value {
                    slot: dst,
                    block: cur,
                }
            }
            GExpr::Coll {
                op,
                params,
                body,
                collection,
                init,
            } => {
                let mut inputs = vec![(**collection).clone()];
                if let Some(init) = init {
                    inputs.push((**init).clone());
                }
                let (cur, tmps) = self.lower_arg_list(bctx, &inputs, block, err_pc);
                let mut used = HashSet::new();
                let mut shadowed: HashSet<String> = params.iter().cloned().collect();
                shadowed.remove("_");
                collect_free_locals(body, &shadowed, &mut used);
                let mut bound_locals = Vec::new();
                let mut reads = Vec::new();
                for (i, &s) in tmps.iter().enumerate() {
                    bound_locals.push((format!("__sm{i}"), s));
                    reads.push(s);
                }
                for name in used {
                    if let Some(s) = bctx.lookup_local(&name) {
                        bound_locals.push((name, s));
                        reads.push(s);
                    }
                }
                reads.sort_unstable();
                reads.dedup();
                let mut fail_ids = Vec::new();
                self.collect_eval_pure_fails(bctx, body, &mut fail_ids);
                let synthetic = GExpr::Coll {
                    op: op.clone(),
                    params: params.clone(),
                    body: body.clone(),
                    collection: Box::new(GExpr::Local {
                        name: "__sm0".to_string(),
                    }),
                    init: init.as_ref().map(|_| {
                        Box::new(GExpr::Local {
                            name: "__sm1".to_string(),
                        })
                    }),
                };
                let dst = bctx.alloc_slot(Live::Let(None));
                bctx.push_op(
                    cur,
                    PureOp::EvalPure {
                        dst,
                        reads,
                        expr: Box::new(synthetic),
                        bound_locals,
                        fail_ids,
                    },
                );
                TailResult::Value {
                    slot: dst,
                    block: cur,
                }
            }
            GExpr::Let { bindings, body } => self.lower_let(bctx, bindings, body, block, err_pc),
            GExpr::If {
                cond,
                then_branch,
                else_branch,
            } => self.lower_if(
                bctx,
                cond,
                then_branch,
                else_branch.as_deref(),
                block,
                err_pc,
            ),
            GExpr::Effect(call) => self.lower_effect(bctx, call, false, block, err_pc),
            GExpr::Deadline { millis, body } => {
                self.lower_deadline(bctx, millis, body, block, err_pc)
            }
            GExpr::Group {
                step,
                handler,
                body,
            } => self.lower_group(
                bctx,
                expr,
                step.as_ref(),
                handler.as_ref(),
                body,
                block,
                err_pc,
            ),
            GExpr::Loop {
                bindings,
                body,
                track_path,
            } => self.lower_loop(bctx, bindings, body, *track_path, block, err_pc),
            GExpr::Recur { args } => self.lower_recur(bctx, args, block, err_pc),
            GExpr::Each {
                item,
                index,
                collection,
                overlap,
                limit,
                body,
            } => self.lower_each(
                bctx,
                item,
                index.as_deref(),
                collection,
                *overlap,
                *limit,
                body,
                block,
                err_pc,
            ),
            GExpr::Parallel { bodies } => self.lower_parallel(bctx, bodies, block, err_pc),
            GExpr::Lit { .. }
            | GExpr::Kw { .. }
            | GExpr::Big { .. }
            | GExpr::Ref { .. }
            | GExpr::Local { .. } => unreachable!("covered by can_eval_pure"),
        }
    }

    fn collect_eval_pure_fails(&mut self, bctx: &BranchCtx, expr: &GExpr, out: &mut Vec<u32>) {
        fn pat(ctx: &mut LowerCtx<'_>, bctx: &BranchCtx, pattern: &GPattern, out: &mut Vec<u32>) {
            match pattern {
                GPattern::Wildcard | GPattern::Ident { .. } => {}
                GPattern::Keys { keys, defaults, .. } => {
                    for key in keys {
                        if let Some(default) = defaults.get(key) {
                            ctx.collect_eval_pure_fails(bctx, default, out);
                        }
                    }
                }
                GPattern::Vector { items, rest, .. } => {
                    for item in items {
                        if !matches!(item, GPattern::Wildcard) {
                            pat(ctx, bctx, item, out);
                        }
                    }
                    if let Some(rest) = rest
                        && !matches!(**rest, GPattern::Wildcard)
                    {
                        pat(ctx, bctx, rest, out);
                    }
                }
            }
        }

        match expr {
            GExpr::Lit { .. }
            | GExpr::Kw { .. }
            | GExpr::Big { .. }
            | GExpr::Ref { .. }
            | GExpr::Local { .. } => {}
            GExpr::Vector { items } | GExpr::Set { items } | GExpr::Recur { args: items } => {
                for item in items {
                    self.collect_eval_pure_fails(bctx, item, out);
                }
            }
            GExpr::Entries { entries } => {
                for (k, v) in entries {
                    self.collect_eval_pure_fails(bctx, k, out);
                    self.collect_eval_pure_fails(bctx, v, out);
                }
            }
            GExpr::Call { args, .. } => {
                for arg in args {
                    self.collect_eval_pure_fails(bctx, arg, out);
                }
            }
            GExpr::Fail { place, args } => {
                out.push(self.alloc_fail(bctx, expr, place));
                for arg in args {
                    self.collect_eval_pure_fails(bctx, arg, out);
                }
            }
            GExpr::Coll {
                op,
                body,
                collection,
                init,
                ..
            } => {
                self.collect_eval_pure_fails(bctx, collection, out);
                if matches!(op, runtara_lisp::pure_expr::CollOp::Reduce { .. })
                    && let Some(init) = init
                {
                    self.collect_eval_pure_fails(bctx, init, out);
                }
                self.collect_eval_pure_fails(bctx, body, out);
            }
            GExpr::Let { bindings, body } | GExpr::Loop { bindings, body, .. } => {
                for binding in bindings {
                    self.collect_eval_pure_fails(bctx, &binding.value, out);
                    pat(self, bctx, &binding.pattern, out);
                }
                self.collect_eval_pure_fails(bctx, body, out);
            }
            GExpr::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.collect_eval_pure_fails(bctx, cond, out);
                self.collect_eval_pure_fails(bctx, then_branch, out);
                if let Some(else_branch) = else_branch {
                    self.collect_eval_pure_fails(bctx, else_branch, out);
                }
            }
            GExpr::Group { handler, body, .. } => {
                self.collect_eval_pure_fails(bctx, body, out);
                if let Some(handler) = handler {
                    self.collect_eval_pure_fails(bctx, &handler.body, out);
                }
            }
            GExpr::Effect(_)
            | GExpr::Deadline { .. }
            | GExpr::Each { .. }
            | GExpr::Parallel { .. } => {}
        }
    }

    fn emit_eval_pure(
        &mut self,
        bctx: &mut BranchCtx,
        expr: &GExpr,
        block: StateId,
        label: Live,
    ) -> SlotId {
        let mut free = HashSet::new();
        collect_free_locals(expr, &HashSet::new(), &mut free);
        let mut bound_locals = Vec::new();
        let mut reads = Vec::new();
        for name in free {
            if let Some(slot) = bctx.lookup_local(&name) {
                bound_locals.push((name, slot));
                reads.push(slot);
            }
        }
        bound_locals.sort_by(|a, b| a.0.cmp(&b.0));
        reads.sort_unstable();
        reads.dedup();
        let mut fail_ids = Vec::new();
        self.collect_eval_pure_fails(bctx, expr, &mut fail_ids);
        let dst = bctx.alloc_slot(label);
        bctx.push_op(
            block,
            PureOp::EvalPure {
                dst,
                reads,
                expr: Box::new(expr.clone()),
                bound_locals,
                fail_ids,
            },
        );
        dst
    }

    fn emit_synthetic_pure(
        &mut self,
        bctx: &mut BranchCtx,
        synthetic: &GExpr,
        tmps: &[SlotId],
        block: StateId,
    ) -> SlotId {
        let dst = bctx.alloc_slot(Live::Let(None));
        let mut bound_locals = Vec::with_capacity(tmps.len());
        let mut reads = tmps.to_vec();
        for (i, &s) in tmps.iter().enumerate() {
            bound_locals.push((format!("__sm{i}"), s));
        }
        reads.sort_unstable();
        reads.dedup();
        bctx.push_op(
            block,
            PureOp::EvalPure {
                dst,
                reads,
                expr: Box::new(synthetic.clone()),
                bound_locals,
                fail_ids: Vec::new(),
            },
        );
        dst
    }

    fn lower_arg_list(
        &mut self,
        bctx: &mut BranchCtx,
        args: &[GExpr],
        mut cur: StateId,
        err_pc: Option<StateId>,
    ) -> (StateId, Vec<SlotId>) {
        let mut tmps = Vec::with_capacity(args.len());
        for arg in args {
            let (slot, next) = self.lower_to_slot(bctx, arg, cur, err_pc, Live::Let(None));
            tmps.push(slot);
            cur = next;
        }
        (cur, tmps)
    }

    fn lower_let(
        &mut self,
        bctx: &mut BranchCtx,
        bindings: &[GBinding],
        body: &GExpr,
        mut cur: StateId,
        err_pc: Option<StateId>,
    ) -> TailResult {
        let saved_bound = bctx.bound.len();
        for binding in bindings {
            let label = Live::Let(pattern_name(&binding.pattern));
            let res = if let GExpr::Local { name } = &binding.value
                && let Some(slot) = bctx.lookup_local(name)
            {
                TailResult::Value { slot, block: cur }
            } else {
                self.lower_tail(bctx, &binding.value, cur, err_pc)
            };
            match res {
                TailResult::Value { slot, block } => {
                    if label != Live::Let(None)
                        && let Some(slot_label) = bctx.slot_names.get_mut(slot as usize)
                        && *slot_label == Live::Let(None)
                    {
                        *slot_label = label;
                    }
                    cur = self.lower_pattern(bctx, &binding.pattern, slot, block, err_pc);
                }
                TailResult::Diverged => {
                    bctx.bound.truncate(saved_bound);
                    return TailResult::Diverged;
                }
            }
        }
        let res = self.lower_tail(bctx, body, cur, err_pc);
        bctx.bound.truncate(saved_bound);
        res
    }

    fn lower_pattern(
        &mut self,
        bctx: &mut BranchCtx,
        pattern: &GPattern,
        val_slot: SlotId,
        mut cur: StateId,
        err_pc: Option<StateId>,
    ) -> StateId {
        match pattern {
            GPattern::Wildcard => cur,
            GPattern::Ident { name } => {
                if name != "_" {
                    bctx.bound.push((name.clone(), val_slot));
                }
                cur
            }
            GPattern::Keys {
                keys,
                defaults,
                as_name,
            } => {
                // Defaults see the scope before this pattern binds its keys or `:as`.
                let mut bound_keys = Vec::with_capacity(keys.len());
                for key in keys {
                    if let Some(default_expr) = defaults.get(key) {
                        let tmp_slot = bctx.alloc_slot(Live::Let(None));
                        let res_slot = bctx.alloc_slot(Live::Let(Some(key.clone())));
                        bctx.push_op(
                            cur,
                            PureOp::BindKeyField {
                                src: val_slot,
                                key: key.clone(),
                                dst: tmp_slot,
                            },
                        );
                        let zero_pc = bctx.alloc_block_cur(err_pc);
                        let nonzero_pc = bctx.alloc_block_cur(err_pc);
                        let join_pc = bctx.alloc_block_cur(err_pc);
                        bctx.set_term(
                            cur,
                            Term::BranchIfZero {
                                val: tmp_slot,
                                zero_pc,
                                nonzero_pc,
                            },
                        );
                        // Nonzero branch: copy `tmp_slot` into `res_slot`.
                        bctx.push_op(
                            nonzero_pc,
                            PureOp::Assign {
                                dst: res_slot,
                                src: tmp_slot,
                            },
                        );
                        bctx.set_term(nonzero_pc, Term::Jump { next: join_pc });

                        // Zero branch: `tmp_slot` is dead here; evaluate default expression.
                        let (def_slot, def_end) = self.lower_to_slot(
                            bctx,
                            default_expr,
                            zero_pc,
                            err_pc,
                            Live::Let(None),
                        );
                        let def_assign_pc = bctx.alloc_block_cur(err_pc);
                        bctx.set_term(
                            def_end,
                            Term::Jump {
                                next: def_assign_pc,
                            },
                        );
                        bctx.push_op(
                            def_assign_pc,
                            PureOp::Assign {
                                dst: res_slot,
                                src: def_slot,
                            },
                        );
                        bctx.set_term(def_assign_pc, Term::Jump { next: join_pc });
                        cur = join_pc;
                        if key != "_" {
                            bound_keys.push((key.clone(), res_slot));
                        }
                    } else {
                        let tmp_slot = bctx.alloc_slot(Live::Let(None));
                        let res_slot = bctx.alloc_slot(Live::Let(Some(key.clone())));
                        bctx.push_op(
                            cur,
                            PureOp::BindKeyField {
                                src: val_slot,
                                key: key.clone(),
                                dst: tmp_slot,
                            },
                        );
                        let zero_pc = bctx.alloc_block_cur(err_pc);
                        let nonzero_pc = bctx.alloc_block_cur(err_pc);
                        let join_pc = bctx.alloc_block_cur(err_pc);
                        bctx.set_term(
                            cur,
                            Term::BranchIfZero {
                                val: tmp_slot,
                                zero_pc,
                                nonzero_pc,
                            },
                        );
                        bctx.push_op(
                            nonzero_pc,
                            PureOp::Assign {
                                dst: res_slot,
                                src: tmp_slot,
                            },
                        );
                        bctx.set_term(nonzero_pc, Term::Jump { next: join_pc });

                        let nil_slot = self.emit_eval_pure(
                            bctx,
                            &GExpr::Lit { value: Value::Null },
                            zero_pc,
                            Live::Let(None),
                        );
                        let zero_assign = bctx.alloc_block_cur(err_pc);
                        bctx.set_term(zero_pc, Term::Jump { next: zero_assign });
                        bctx.push_op(
                            zero_assign,
                            PureOp::Assign {
                                dst: res_slot,
                                src: nil_slot,
                            },
                        );
                        bctx.set_term(zero_assign, Term::Jump { next: join_pc });
                        cur = join_pc;
                        if key != "_" {
                            bound_keys.push((key.clone(), res_slot));
                        }
                    }
                }
                if let Some(name) = as_name
                    && name != "_"
                {
                    bctx.bound.push((name.clone(), val_slot));
                }
                bctx.bound.extend(bound_keys);
                cur
            }
            GPattern::Vector {
                items,
                rest,
                as_name,
            } => {
                bctx.push_op(cur, PureOp::DestructureVectorCheck { src: val_slot });
                for (index, item) in items.iter().enumerate() {
                    if matches!(item, GPattern::Wildcard) {
                        continue;
                    }
                    let item_slot = bctx.alloc_slot(Live::Let(pattern_name(item)));
                    bctx.push_op(
                        cur,
                        PureOp::VectorItem {
                            src: val_slot,
                            index: index as u32,
                            dst: item_slot,
                        },
                    );
                    cur = self.lower_pattern(bctx, item, item_slot, cur, err_pc);
                }
                if let Some(rest) = rest
                    && !matches!(**rest, GPattern::Wildcard)
                {
                    let rest_slot = bctx.alloc_slot(Live::Let(pattern_name(rest)));
                    bctx.push_op(
                        cur,
                        PureOp::VectorTail {
                            src: val_slot,
                            from: items.len() as u32,
                            dst: rest_slot,
                        },
                    );
                    cur = self.lower_pattern(bctx, rest, rest_slot, cur, err_pc);
                }
                if let Some(name) = as_name
                    && name != "_"
                {
                    bctx.bound.push((name.clone(), val_slot));
                }
                cur
            }
        }
    }

    fn lower_if(
        &mut self,
        bctx: &mut BranchCtx,
        cond: &GExpr,
        then_branch: &GExpr,
        else_branch: Option<&GExpr>,
        cur: StateId,
        err_pc: Option<StateId>,
    ) -> TailResult {
        let (cond_slot, cur) = self.lower_to_slot(bctx, cond, cur, err_pc, Live::Let(None));
        let then_pc = bctx.alloc_block_cur(err_pc);
        let else_pc = bctx.alloc_block_cur(err_pc);
        bctx.set_term(
            cur,
            Term::Branch {
                cond: cond_slot,
                then_pc,
                else_pc,
            },
        );

        let then_res = self.lower_tail(bctx, then_branch, then_pc, err_pc);
        let else_res = match else_branch {
            Some(el) => self.lower_tail(bctx, el, else_pc, err_pc),
            None => {
                let slot = self.emit_eval_pure(
                    bctx,
                    &GExpr::Lit { value: Value::Null },
                    else_pc,
                    Live::Let(None),
                );
                TailResult::Value {
                    slot,
                    block: else_pc,
                }
            }
        };

        match (then_res, else_res) {
            (TailResult::Diverged, TailResult::Diverged) => TailResult::Diverged,
            (TailResult::Value { slot, block }, TailResult::Diverged)
            | (TailResult::Diverged, TailResult::Value { slot, block }) => {
                TailResult::Value { slot, block }
            }
            (
                TailResult::Value {
                    slot: s1,
                    block: b1,
                },
                TailResult::Value {
                    slot: s2,
                    block: b2,
                },
            ) => {
                let res_slot = bctx.alloc_slot(Live::Let(None));
                let join_pc = bctx.alloc_block_cur(err_pc);
                let b1_assign = bctx.alloc_block_cur(err_pc);
                let b2_assign = bctx.alloc_block_cur(err_pc);
                bctx.set_term(b1, Term::Jump { next: b1_assign });
                bctx.push_op(
                    b1_assign,
                    PureOp::Assign {
                        dst: res_slot,
                        src: s1,
                    },
                );
                bctx.set_term(b1_assign, Term::Jump { next: join_pc });
                bctx.set_term(b2, Term::Jump { next: b2_assign });
                bctx.push_op(
                    b2_assign,
                    PureOp::Assign {
                        dst: res_slot,
                        src: s2,
                    },
                );
                bctx.set_term(b2_assign, Term::Jump { next: join_pc });
                TailResult::Value {
                    slot: res_slot,
                    block: join_pc,
                }
            }
        }
    }

    fn lower_effect(
        &mut self,
        bctx: &mut BranchCtx,
        call: &EffectCall,
        synthetic: bool,
        cur: StateId,
        err_pc: Option<StateId>,
    ) -> TailResult {
        let Some(site) = self.alloc_site(bctx, call, synthetic) else {
            let slot = self.emit_eval_pure(
                bctx,
                &GExpr::Lit { value: Value::Null },
                cur,
                Live::Let(None),
            );
            return TailResult::Value { slot, block: cur };
        };
        let (input_slot, cur) = self.lower_to_slot(bctx, &call.input, cur, err_pc, Live::Let(None));
        let (options_slot, cur) = match &call.options {
            Some(opts) => {
                let (s, next) = self.lower_to_slot(bctx, opts, cur, err_pc, Live::Let(None));
                (Some(s), next)
            }
            None => (None, cur),
        };
        let dst = bctx.alloc_slot(Live::Let(None));
        let next = bctx.alloc_block_cur(err_pc);
        bctx.set_term(
            cur,
            Term::Effect {
                site,
                input_slot,
                options_slot,
                dst,
                next,
            },
        );
        TailResult::Value {
            slot: dst,
            block: next,
        }
    }

    fn lower_deadline(
        &mut self,
        bctx: &mut BranchCtx,
        millis: &GExpr,
        body: &GExpr,
        cur: StateId,
        outer_err_pc: Option<StateId>,
    ) -> TailResult {
        let Some(clock) = self.clock() else {
            self.no_clock = true;
            let slot = self.emit_eval_pure(
                bctx,
                &GExpr::Lit { value: Value::Null },
                cur,
                Live::Let(None),
            );
            return TailResult::Value { slot, block: cur };
        };
        let (millis_slot, cur) =
            self.lower_to_slot(bctx, millis, cur, outer_err_pc, Live::Let(None));
        let clock_call = EffectCall {
            effect: clock,
            input: Box::new(GExpr::map([])),
            options: None,
            span: None,
        };
        let TailResult::Value {
            slot: now_slot,
            block: after_clock_pc,
        } = self.lower_effect(bctx, &clock_call, true, cur, outer_err_pc)
        else {
            unreachable!("effect cannot diverge");
        };

        bctx.local_deadline_depth += 1;
        let leave_err_pc = bctx.alloc_block_cur(outer_err_pc);
        bctx.set_term(
            leave_err_pc,
            Term::LeaveDeadlineErr {
                next_err: outer_err_pc,
            },
        );
        let body_pc = bctx.alloc_block_cur(Some(leave_err_pc));
        bctx.set_term(
            after_clock_pc,
            Term::EnterDeadline {
                now_slot,
                millis_slot,
                body_pc,
            },
        );
        let body_res = self.lower_tail(bctx, body, body_pc, Some(leave_err_pc));
        bctx.local_deadline_depth -= 1;

        match body_res {
            TailResult::Value { slot, block } => {
                let after_pc = bctx.alloc_block_cur(outer_err_pc);
                bctx.set_term(block, Term::LeaveDeadlineOk { next: after_pc });
                TailResult::Value {
                    slot,
                    block: after_pc,
                }
            }
            TailResult::Diverged => TailResult::Diverged,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_group(
        &mut self,
        bctx: &mut BranchCtx,
        node: &GExpr,
        step: Option<&Step>,
        handler: Option<&Handler>,
        body: &GExpr,
        cur: StateId,
        outer_err_pc: Option<StateId>,
    ) -> TailResult {
        let gid = step.map(|s| self.alloc_group(bctx, node, s));
        let Some(gid) = gid else {
            return self.lower_handled(bctx, body, handler, cur, outer_err_pc);
        };
        if !self.has_plug {
            bctx.enter_group(gid, false);
            let res = self.lower_handled(bctx, body, handler, cur, outer_err_pc);
            bctx.leave_group(false);
            return res;
        }

        let group_dst = bctx.alloc_slot(Live::Let(None));
        let skip_pc = bctx.alloc_block_cur(outer_err_pc);
        let after_group_pc = bctx.alloc_block_cur(outer_err_pc);

        bctx.enter_group(gid, true);
        let exit_err_pc = bctx.alloc_block_cur(outer_err_pc);
        bctx.set_term(
            exit_err_pc,
            Term::ExitGroupErr {
                group: gid,
                next_err: outer_err_pc,
            },
        );
        let body_pc = bctx.alloc_block_cur(Some(exit_err_pc));
        let body_res = self.lower_handled(bctx, body, handler, body_pc, Some(exit_err_pc));
        bctx.leave_group(true);

        bctx.set_term(
            cur,
            Term::EnterGroup {
                group: gid,
                dst: group_dst,
                body_pc,
                skip_pc,
            },
        );

        match body_res {
            TailResult::Value { slot, block } => {
                let res_slot = bctx.alloc_slot(Live::Let(None));
                let ok_assign = bctx.alloc_block(
                    bctx.blocks[block as usize].open_groups.clone(),
                    bctx.blocks[block as usize].path_entries.clone(),
                    bctx.blocks[block as usize].deadline_depth,
                    Some(exit_err_pc),
                );
                bctx.set_term(block, Term::Jump { next: ok_assign });
                bctx.push_op(
                    ok_assign,
                    PureOp::Assign {
                        dst: res_slot,
                        src: slot,
                    },
                );
                bctx.set_term(
                    ok_assign,
                    Term::ExitGroupOk {
                        group: gid,
                        val_slot: res_slot,
                        next: after_group_pc,
                    },
                );
                bctx.push_op(
                    skip_pc,
                    PureOp::Assign {
                        dst: res_slot,
                        src: group_dst,
                    },
                );
                bctx.set_term(
                    skip_pc,
                    Term::Jump {
                        next: after_group_pc,
                    },
                );
                TailResult::Value {
                    slot: res_slot,
                    block: after_group_pc,
                }
            }
            TailResult::Diverged => {
                bctx.set_term(
                    skip_pc,
                    Term::Jump {
                        next: after_group_pc,
                    },
                );
                TailResult::Value {
                    slot: group_dst,
                    block: after_group_pc,
                }
            }
        }
    }

    fn lower_handled(
        &mut self,
        bctx: &mut BranchCtx,
        body: &GExpr,
        handler: Option<&Handler>,
        cur: StateId,
        outer_err_pc: Option<StateId>,
    ) -> TailResult {
        let Some(handler) = handler else {
            return self.lower_tail(bctx, body, cur, outer_err_pc);
        };
        let err_slot = bctx.alloc_slot(Live::Handler(handler.error.clone()));
        let catch_pc = bctx.alloc_block_cur(outer_err_pc);
        let handler_pc = bctx.alloc_block_cur(outer_err_pc);
        let try_body_pc = bctx.alloc_block_cur(Some(catch_pc));
        bctx.set_term(cur, Term::Jump { next: try_body_pc });
        bctx.set_term(
            catch_pc,
            Term::Catch {
                err_slot,
                handler_pc,
            },
        );

        let body_res = self.lower_tail(bctx, body, try_body_pc, Some(catch_pc));

        let saved_bound = bctx.bound.len();
        if handler.error != "_" {
            bctx.bound.push((handler.error.clone(), err_slot));
        }
        let handler_res = self.lower_tail(bctx, &handler.body, handler_pc, outer_err_pc);
        bctx.bound.truncate(saved_bound);

        match (body_res, handler_res) {
            (TailResult::Diverged, TailResult::Diverged) => TailResult::Diverged,
            (TailResult::Value { slot, block }, TailResult::Diverged)
            | (TailResult::Diverged, TailResult::Value { slot, block }) => {
                TailResult::Value { slot, block }
            }
            (
                TailResult::Value {
                    slot: s1,
                    block: b1,
                },
                TailResult::Value {
                    slot: s2,
                    block: b2,
                },
            ) => {
                let res_slot = bctx.alloc_slot(Live::Let(None));
                let join_pc = bctx.alloc_block_cur(outer_err_pc);
                let b1_assign = bctx.alloc_block_cur(outer_err_pc);
                let b2_assign = bctx.alloc_block_cur(outer_err_pc);
                bctx.set_term(b1, Term::Jump { next: b1_assign });
                bctx.push_op(
                    b1_assign,
                    PureOp::Assign {
                        dst: res_slot,
                        src: s1,
                    },
                );
                bctx.set_term(b1_assign, Term::Jump { next: join_pc });
                bctx.set_term(b2, Term::Jump { next: b2_assign });
                bctx.push_op(
                    b2_assign,
                    PureOp::Assign {
                        dst: res_slot,
                        src: s2,
                    },
                );
                bctx.set_term(b2_assign, Term::Jump { next: join_pc });
                TailResult::Value {
                    slot: res_slot,
                    block: join_pc,
                }
            }
        }
    }

    fn lower_loop(
        &mut self,
        bctx: &mut BranchCtx,
        bindings: &[GBinding],
        body: &GExpr,
        track_path: bool,
        mut cur: StateId,
        outer_err_pc: Option<StateId>,
    ) -> TailResult {
        if !track_path {
            // Pure loop whose body was not caught by `can_eval_pure` only happens if a `Step`
            // or `Each` or `Parallel` were inside it, which `check_tree` already rejects.
            let slot = self.emit_eval_pure(
                bctx,
                &GExpr::Loop {
                    bindings: bindings.to_vec(),
                    body: Box::new(body.clone()),
                    track_path: false,
                },
                cur,
                Live::Let(None),
            );
            return TailResult::Value { slot, block: cur };
        }
        let owner = bctx
            .global_open_groups
            .first()
            .copied()
            .expect("tracked loop must sit inside a step group");
        let pass_rank = self.bump_seq_rank(Some(owner));
        self.tables.groups[owner as usize]
            .pass_modes
            .push(OrderPassSpec {
                mode: PassMode::Sequential,
                seq_rank: pass_rank,
            });

        let depth = bctx.local_path_entries.len() as u32;
        let first_slot = (!bindings.is_empty()).then(|| bctx.alloc_slot(Live::Let(None)));
        let carried: Vec<SlotId> = bindings
            .iter()
            .map(|b| bctx.alloc_slot(Live::Loop(pattern_name(&b.pattern))))
            .collect();

        if let Some(first_slot) = first_slot {
            let true_tmp = self.emit_eval_pure(
                bctx,
                &GExpr::Lit {
                    value: Value::Bool(true),
                },
                cur,
                Live::Let(None),
            );
            let nil_tmp = self.emit_eval_pure(
                bctx,
                &GExpr::Lit { value: Value::Null },
                cur,
                Live::Let(None),
            );
            let init_assign_pc = bctx.alloc_block_cur(outer_err_pc);
            bctx.set_term(
                cur,
                Term::Jump {
                    next: init_assign_pc,
                },
            );
            bctx.push_op(
                init_assign_pc,
                PureOp::Assign {
                    dst: first_slot,
                    src: true_tmp,
                },
            );
            for &c in &carried {
                bctx.push_op(
                    init_assign_pc,
                    PureOp::Assign {
                        dst: c,
                        src: nil_tmp,
                    },
                );
            }
            cur = init_assign_pc;
        }

        bctx.enter_path(Entry::Pass(owner));
        let loop_exit_err_pc = bctx.alloc_block_cur(outer_err_pc);
        bctx.set_term(
            loop_exit_err_pc,
            Term::LoopExitErr {
                depth,
                next_err: outer_err_pc,
            },
        );
        let header_pc = bctx.alloc_block_cur(Some(loop_exit_err_pc));
        bctx.set_term(
            cur,
            Term::LoopInit {
                depth,
                body_pc: header_pc,
            },
        );

        let saved_bound = bctx.bound.len();
        let mut bind_cur = header_pc;
        if let Some(first_slot) = first_slot {
            for (k, binding) in bindings.iter().enumerate() {
                let val_k = bctx.alloc_slot(Live::Loop(pattern_name(&binding.pattern)));
                let pass0_pc = bctx.alloc_block_cur(Some(loop_exit_err_pc));
                let recur_val_pc = bctx.alloc_block_cur(Some(loop_exit_err_pc));
                let after_val_pc = bctx.alloc_block_cur(Some(loop_exit_err_pc));
                bctx.set_term(
                    bind_cur,
                    Term::Branch {
                        cond: first_slot,
                        then_pc: pass0_pc,
                        else_pc: recur_val_pc,
                    },
                );
                let (init_slot, init_end) = self.lower_to_slot(
                    bctx,
                    &binding.value,
                    pass0_pc,
                    Some(loop_exit_err_pc),
                    Live::Let(None),
                );
                let pass0_assign = bctx.alloc_block_cur(Some(loop_exit_err_pc));
                bctx.set_term(init_end, Term::Jump { next: pass0_assign });
                bctx.push_op(
                    pass0_assign,
                    PureOp::Assign {
                        dst: val_k,
                        src: init_slot,
                    },
                );
                bctx.set_term(pass0_assign, Term::Jump { next: after_val_pc });

                bctx.push_op(
                    recur_val_pc,
                    PureOp::Assign {
                        dst: val_k,
                        src: carried[k],
                    },
                );
                bctx.set_term(recur_val_pc, Term::Jump { next: after_val_pc });

                bind_cur = self.lower_pattern(
                    bctx,
                    &binding.pattern,
                    val_k,
                    after_val_pc,
                    Some(loop_exit_err_pc),
                );
            }
            let false_tmp = self.emit_eval_pure(
                bctx,
                &GExpr::Lit {
                    value: Value::Bool(false),
                },
                bind_cur,
                Live::Let(None),
            );
            let clear_first_pc = bctx.alloc_block_cur(Some(loop_exit_err_pc));
            bctx.set_term(
                bind_cur,
                Term::Jump {
                    next: clear_first_pc,
                },
            );
            bctx.push_op(
                clear_first_pc,
                PureOp::Assign {
                    dst: first_slot,
                    src: false_tmp,
                },
            );
            bind_cur = clear_first_pc;
        }

        bctx.loops.push(LoopTarget {
            depth,
            header_pc,
            carried,
            open_groups_len: bctx.local_open_groups.len(),
            deadline_depth: bctx.local_deadline_depth,
            err_pc: Some(loop_exit_err_pc),
        });
        let body_res = self.lower_tail(bctx, body, bind_cur, Some(loop_exit_err_pc));
        bctx.loops.pop();
        bctx.bound.truncate(saved_bound);
        bctx.leave_path();

        match body_res {
            TailResult::Value { slot, block } => {
                let after_loop_pc = bctx.alloc_block_cur(outer_err_pc);
                bctx.set_term(
                    block,
                    Term::LoopExit {
                        depth,
                        next: after_loop_pc,
                    },
                );
                TailResult::Value {
                    slot,
                    block: after_loop_pc,
                }
            }
            TailResult::Diverged => {
                // Every path in the loop body ended in `recur` (infinite unless an effect errors).
                TailResult::Diverged
            }
        }
    }

    fn lower_recur(
        &mut self,
        bctx: &mut BranchCtx,
        args: &[GExpr],
        cur: StateId,
        err_pc: Option<StateId>,
    ) -> TailResult {
        let Some(target) = bctx.loops.last() else {
            let slot = self.emit_eval_pure(
                bctx,
                &GExpr::Lit { value: Value::Null },
                cur,
                Live::Let(None),
            );
            return TailResult::Value { slot, block: cur };
        };
        let depth = target.depth;
        let header_pc = target.header_pc;
        let carried = target.carried.clone();
        let loop_err_pc = target.err_pc;
        debug_assert_eq!(bctx.local_open_groups.len(), target.open_groups_len);
        debug_assert_eq!(bctx.local_deadline_depth, target.deadline_depth);
        debug_assert_eq!(args.len(), carried.len());

        let (end_cur, tmps) = self.lower_arg_list(bctx, args, cur, err_pc);
        let assign_pc = bctx.alloc_block_cur(loop_err_pc);
        bctx.set_term(end_cur, Term::Jump { next: assign_pc });
        for (&dst, &src) in carried.iter().zip(&tmps) {
            bctx.push_op(assign_pc, PureOp::Assign { dst, src });
        }
        bctx.set_term(
            assign_pc,
            Term::LoopNext {
                depth,
                body_pc: header_pc,
            },
        );
        TailResult::Diverged
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_each(
        &mut self,
        bctx: &mut BranchCtx,
        item: &str,
        index: Option<&str>,
        collection: &GExpr,
        overlap: bool,
        limit: Option<u32>,
        body: &GExpr,
        cur: StateId,
        outer_err_pc: Option<StateId>,
    ) -> TailResult {
        let owner = bctx
            .global_open_groups
            .first()
            .copied()
            .expect("each must sit inside a step group");
        let mode = if overlap {
            match limit {
                Some(lim) => PassMode::Chunked(lim),
                None => PassMode::Concurrent,
            }
        } else {
            PassMode::Sequential
        };
        let pass_rank = self.bump_seq_rank(Some(owner));
        self.tables.groups[owner as usize]
            .pass_modes
            .push(OrderPassSpec {
                mode,
                seq_rank: pass_rank,
            });

        let (coll_slot, cur) =
            self.lower_to_slot(bctx, collection, cur, outer_err_pc, Live::Let(None));
        let depth = bctx.local_path_entries.len() as u32;

        if overlap {
            let items_slot = bctx.alloc_slot(Live::EachItems);
            bctx.push_op(
                cur,
                PureOp::SeqItems {
                    src: coll_slot,
                    dst: items_slot,
                },
            );
            let count_slot = self.emit_synthetic_pure(
                bctx,
                &GExpr::Call {
                    op: PureExprOp::Count,
                    args: vec![GExpr::Local {
                        name: "__sm0".to_string(),
                    }],
                },
                &[items_slot],
                cur,
            );
            let needs_waves = self.ahead && self.has_startable_effect(body);
            if needs_waves {
                self.record_waits();
            }

            let mut excluded = HashSet::new();
            if item != "_" {
                excluded.insert(item.to_string());
            }
            if let Some(idx) = index
                && idx != "_"
            {
                excluded.insert(idx.to_string());
            }
            let mut free = HashSet::new();
            collect_free_locals(body, &excluded, &mut free);
            let mut cap_names: Vec<String> = free.into_iter().collect();
            cap_names.sort();

            let mut child_param_names = Vec::new();
            let item_label = Live::Let((item != "_").then(|| item.to_string()));
            child_param_names.push(item_label);
            let has_index = index.is_some();
            if let Some(idx) = index {
                child_param_names.push(Live::Let((idx != "_").then(|| idx.to_string())));
            }
            let mut captures = Vec::new();
            let mut cap_bindings = Vec::new();
            for name in cap_names {
                if let Some(outer_slot) = bctx.lookup_local(&name) {
                    let param_slot = child_param_names.len() as SlotId;
                    child_param_names.push(bctx.slot_names[outer_slot as usize].clone());
                    captures.push(outer_slot);
                    cap_bindings.push((name, param_slot));
                }
            }

            let mut child_global_path = bctx.global_path_entries.clone();
            child_global_path.push(Entry::Pass(owner));
            let child_id = self.alloc_branch(
                Some(owner),
                true,
                false,
                child_param_names.len() as u32,
                child_param_names.clone(),
            );
            let mut child_bctx = BranchCtx::new(
                child_id,
                Some(owner),
                bctx.global_open_groups.clone(),
                child_global_path,
                child_param_names,
                true,
            );
            child_bctx.in_ahead = bctx.in_ahead || needs_waves;
            if item != "_" {
                child_bctx.bound.push((item.to_string(), 0));
            }
            if let Some(idx) = index
                && idx != "_"
            {
                child_bctx.bound.push((idx.to_string(), 1));
            }
            child_bctx.bound.extend(cap_bindings);

            let child_entry = child_bctx.alloc_block(Vec::new(), Vec::new(), 0, None);
            match self.lower_tail(&mut child_bctx, body, child_entry, None) {
                TailResult::Value { slot, block } => {
                    child_bctx.set_term(block, Term::Return { val_slot: slot });
                }
                TailResult::Diverged => {
                    let nil_slot = self.emit_eval_pure(
                        &mut child_bctx,
                        &GExpr::Lit { value: Value::Null },
                        child_entry,
                        Live::Let(None),
                    );
                    child_bctx.set_term(child_entry, Term::Return { val_slot: nil_slot });
                }
            }
            self.finish_branch(child_bctx);

            let dst = bctx.alloc_slot(Live::Let(None));
            let next = bctx.alloc_block_cur(outer_err_pc);
            bctx.set_term(
                cur,
                Term::ForkEach {
                    each_group: owner,
                    depth,
                    branch: child_id,
                    items_slot,
                    count_slot,
                    captures,
                    has_index,
                    limit,
                    dst,
                    next,
                },
            );
            return TailResult::Value {
                slot: dst,
                block: next,
            };
        }

        // Sequential Each. When the enclosing step's result is provably discarded
        // (`result_used == false`), elide the result buffer so snapshots stay O(1).
        let discard_results = !self.tables.groups[owner as usize].result_used;
        let items_slot = bctx.alloc_slot(Live::EachItems);
        let buffered = if discard_results {
            None
        } else {
            let count_slot = bctx.alloc_slot(Live::Let(None));
            let buf = bctx.alloc_buffer();
            Some((buf, count_slot))
        };
        let item_slot = bctx.alloc_slot(Live::Let((item != "_").then(|| item.to_string())));
        let index_slot = index
            .filter(|n| *n != "_")
            .map(|n| bctx.alloc_slot(Live::Let(Some(n.to_string()))));
        let dst = bctx.alloc_slot(Live::Let(None));

        bctx.push_op(
            cur,
            PureOp::SeqItems {
                src: coll_slot,
                dst: items_slot,
            },
        );
        if let Some((buf, count_slot)) = buffered {
            bctx.push_op(
                cur,
                PureOp::InitEachBuffer {
                    buf,
                    items_slot,
                    count_dst: count_slot,
                },
            );
        }

        let done_pc = bctx.alloc_block_cur(outer_err_pc);
        if let Some((buf, count_slot)) = buffered {
            bctx.push_op(
                done_pc,
                PureOp::EachFinish {
                    buf,
                    count_slot,
                    dst,
                },
            );
        } else {
            bctx.push_op(
                done_pc,
                PureOp::EvalPure {
                    dst,
                    reads: Vec::new(),
                    expr: Box::new(GExpr::Lit { value: Value::Null }),
                    bound_locals: Vec::new(),
                    fail_ids: Vec::new(),
                },
            );
        }

        bctx.enter_path(Entry::Pass(owner));
        if let Some((buf, count_slot)) = buffered {
            bctx.active_buffers.push(BufferLive {
                buf,
                items_slot,
                count_slot,
                at_depth: depth,
            });
        }
        let each_exit_err_pc = bctx.alloc_block_cur(outer_err_pc);
        bctx.set_term(
            each_exit_err_pc,
            Term::EachExitErr {
                buf: buffered.map(|(buf, _)| buf),
                depth,
                next_err: outer_err_pc,
            },
        );
        let body_pc = bctx.alloc_block_cur(Some(each_exit_err_pc));
        bctx.set_term(
            cur,
            Term::EachInit {
                depth,
                items_slot,
                count_slot: buffered.map(|(_, count_slot)| count_slot),
                body_pc,
                done_pc,
            },
        );
        bctx.push_op(
            body_pc,
            PureOp::EachBindItem {
                items_slot,
                depth,
                item_dst: item_slot,
                index_dst: index_slot,
            },
        );
        let saved_bound = bctx.bound.len();
        if item != "_" {
            bctx.bound.push((item.to_string(), item_slot));
        }
        if let (Some(idx_name), Some(idx_slot)) = (index, index_slot)
            && idx_name != "_"
        {
            bctx.bound.push((idx_name.to_string(), idx_slot));
        }
        let body_res = self.lower_tail(bctx, body, body_pc, Some(each_exit_err_pc));
        bctx.bound.truncate(saved_bound);
        if buffered.is_some() {
            bctx.active_buffers.pop();
        }
        bctx.leave_path();

        match body_res {
            TailResult::Value { slot, block } => {
                if let Some((buf, _)) = buffered {
                    bctx.push_op(
                        block,
                        PureOp::EachStoreResult {
                            buf,
                            depth,
                            val_slot: slot,
                        },
                    );
                }
                bctx.set_term(
                    block,
                    Term::EachNext {
                        depth,
                        items_slot,
                        count_slot: buffered.map(|(_, count_slot)| count_slot),
                        body_pc,
                        done_pc,
                    },
                );
            }
            TailResult::Diverged => {}
        }

        TailResult::Value {
            slot: dst,
            block: done_pc,
        }
    }

    fn lower_parallel(
        &mut self,
        bctx: &mut BranchCtx,
        bodies: &[runtara_lisp_forms::ParallelBody],
        cur: StateId,
        outer_err_pc: Option<StateId>,
    ) -> TailResult {
        let needs_waves = self.ahead && bodies.iter().any(|b| self.has_startable_effect(&b.body));
        if needs_waves {
            self.record_waits();
        }
        let parent_group = bctx.global_open_groups.first().copied();
        let shared_rank = self.bump_seq_rank(parent_group);

        let mut step_groups = Vec::with_capacity(bodies.len());
        let mut children = Vec::with_capacity(bodies.len());

        for b in bodies {
            let mut free = HashSet::new();
            collect_free_locals(&b.body, &HashSet::new(), &mut free);
            let mut cap_names: Vec<String> = free.into_iter().collect();
            cap_names.sort();

            let mut param_names = Vec::new();
            let mut captures = Vec::new();
            let mut cap_bindings = Vec::new();
            for name in cap_names {
                if let Some(outer_slot) = bctx.lookup_local(&name) {
                    let param_slot = param_names.len() as SlotId;
                    param_names.push(bctx.slot_names[outer_slot as usize].clone());
                    captures.push(outer_slot);
                    cap_bindings.push((name, param_slot));
                }
            }

            let mut child_global_path = bctx.global_path_entries.clone();
            child_global_path.push(Entry::Branch);
            let child_id = self.alloc_branch(
                None,
                false,
                b.defer_error,
                param_names.len() as u32,
                param_names.clone(),
            );
            let mut child_bctx = BranchCtx::new(
                child_id,
                None,
                bctx.global_open_groups.clone(),
                child_global_path,
                param_names,
                false,
            );
            child_bctx.defer_error = b.defer_error;
            child_bctx.in_ahead = bctx.in_ahead || needs_waves;
            child_bctx.par_shared_rank = Some((parent_group, shared_rank));
            child_bctx.bound.extend(cap_bindings);

            let child_entry = child_bctx.alloc_block(Vec::new(), Vec::new(), 0, None);
            match self.lower_tail(&mut child_bctx, &b.body, child_entry, None) {
                TailResult::Value { slot, block } => {
                    child_bctx.set_term(block, Term::Return { val_slot: slot });
                }
                TailResult::Diverged => {
                    let nil_slot = self.emit_eval_pure(
                        &mut child_bctx,
                        &GExpr::Lit { value: Value::Null },
                        child_entry,
                        Live::Let(None),
                    );
                    child_bctx.set_term(child_entry, Term::Return { val_slot: nil_slot });
                }
            }
            let first_step = child_bctx
                .first_step
                .expect("every parallel body must be a step");
            child_bctx.group = Some(first_step);
            self.finish_branch(child_bctx);

            step_groups.push(first_step);
            children.push(ParChild {
                name: b.name.clone(),
                branch: child_id,
                captures,
            });
        }

        let dst = bctx.alloc_slot(Live::Let(None));
        let next = bctx.alloc_block_cur(outer_err_pc);
        bctx.set_term(
            cur,
            Term::ForkPar {
                step_groups,
                children,
                dst,
                next,
            },
        );
        TailResult::Value {
            slot: dst,
            block: next,
        }
    }
}

fn can_eval_pure(expr: &GExpr) -> bool {
    fn check(expr: &GExpr, in_pure_loop: bool) -> bool {
        match expr {
            GExpr::Lit { .. }
            | GExpr::Kw { .. }
            | GExpr::Big { .. }
            | GExpr::Ref { .. }
            | GExpr::Local { .. } => true,
            GExpr::Vector { items } | GExpr::Set { items } => {
                items.iter().all(|i| check(i, in_pure_loop))
            }
            GExpr::Entries { entries } => entries
                .iter()
                .all(|(k, v)| check(k, in_pure_loop) && check(v, in_pure_loop)),
            GExpr::Call { args, .. } | GExpr::Fail { args, .. } => {
                args.iter().all(|a| check(a, in_pure_loop))
            }
            GExpr::Coll {
                body,
                collection,
                init,
                ..
            } => {
                check(collection, in_pure_loop)
                    && init.as_deref().is_none_or(|i| check(i, in_pure_loop))
                    && check(body, false)
            }
            GExpr::Let { bindings, body } => {
                bindings
                    .iter()
                    .all(|b| check(&b.value, in_pure_loop) && check_pat(&b.pattern, in_pure_loop))
                    && check(body, in_pure_loop)
            }
            GExpr::Loop {
                bindings,
                body,
                track_path,
            } => {
                !*track_path
                    && bindings.iter().all(|b| {
                        check(&b.value, in_pure_loop) && check_pat(&b.pattern, in_pure_loop)
                    })
                    && check(body, true)
            }
            GExpr::Recur { args } => in_pure_loop && args.iter().all(|a| check(a, in_pure_loop)),
            GExpr::If {
                cond,
                then_branch,
                else_branch,
            } => {
                check(cond, in_pure_loop)
                    && check(then_branch, in_pure_loop)
                    && else_branch
                        .as_deref()
                        .is_none_or(|e| check(e, in_pure_loop))
            }
            GExpr::Group {
                step: None,
                handler,
                body,
            } => {
                check(body, in_pure_loop) && handler.as_ref().is_none_or(|h| check(&h.body, false))
            }
            GExpr::Effect(_)
            | GExpr::Deadline { .. }
            | GExpr::Each { .. }
            | GExpr::Parallel { .. }
            | GExpr::Group { step: Some(_), .. } => false,
        }
    }
    fn check_pat(pat: &GPattern, in_pure_loop: bool) -> bool {
        match pat {
            GPattern::Wildcard | GPattern::Ident { .. } => true,
            GPattern::Keys { defaults, .. } => defaults.values().all(|d| check(d, in_pure_loop)),
            GPattern::Vector { items, rest, .. } => {
                items.iter().all(|p| check_pat(p, in_pure_loop))
                    && rest.as_deref().is_none_or(|r| check_pat(r, in_pure_loop))
            }
        }
    }
    check(expr, false)
}

fn pattern_name(pattern: &GPattern) -> Option<String> {
    match pattern {
        GPattern::Ident { name } => Some(name.clone()),
        GPattern::Keys { as_name, .. } | GPattern::Vector { as_name, .. } => as_name.clone(),
        GPattern::Wildcard => None,
    }
}

fn collect_free_locals(expr: &GExpr, shadowed: &HashSet<String>, out: &mut HashSet<String>) {
    fn pat(p: &GPattern, shadowed: &mut HashSet<String>, out: &mut HashSet<String>) {
        match p {
            GPattern::Wildcard => {}
            GPattern::Ident { name } => {
                if name != "_" {
                    shadowed.insert(name.clone());
                }
            }
            GPattern::Keys {
                keys,
                defaults,
                as_name,
            } => {
                for d in defaults.values() {
                    collect_free_locals(d, shadowed, out);
                }
                if let Some(a) = as_name
                    && a != "_"
                {
                    shadowed.insert(a.clone());
                }
                for k in keys {
                    if k != "_" {
                        shadowed.insert(k.clone());
                    }
                }
            }
            GPattern::Vector {
                items,
                rest,
                as_name,
            } => {
                for item in items {
                    pat(item, shadowed, out);
                }
                if let Some(r) = rest {
                    pat(r, shadowed, out);
                }
                if let Some(a) = as_name
                    && a != "_"
                {
                    shadowed.insert(a.clone());
                }
            }
        }
    }
    match expr {
        GExpr::Lit { .. } | GExpr::Kw { .. } | GExpr::Big { .. } | GExpr::Ref { .. } => {}
        GExpr::Local { name } => {
            if !shadowed.contains(name) {
                out.insert(name.clone());
            }
        }
        GExpr::Vector { items } | GExpr::Set { items } | GExpr::Recur { args: items } => {
            for item in items {
                collect_free_locals(item, shadowed, out);
            }
        }
        GExpr::Entries { entries } => {
            for (k, v) in entries {
                collect_free_locals(k, shadowed, out);
                collect_free_locals(v, shadowed, out);
            }
        }
        GExpr::Call { args, .. } | GExpr::Fail { args, .. } => {
            for arg in args {
                collect_free_locals(arg, shadowed, out);
            }
        }
        GExpr::Coll {
            params,
            body,
            collection,
            init,
            ..
        } => {
            collect_free_locals(collection, shadowed, out);
            if let Some(init) = init {
                collect_free_locals(init, shadowed, out);
            }
            let mut inner = shadowed.clone();
            for p in params {
                if p != "_" {
                    inner.insert(p.clone());
                }
            }
            collect_free_locals(body, &inner, out);
        }
        GExpr::Let { bindings, body } | GExpr::Loop { bindings, body, .. } => {
            let mut inner = shadowed.clone();
            for binding in bindings {
                collect_free_locals(&binding.value, &inner, out);
                pat(&binding.pattern, &mut inner, out);
            }
            collect_free_locals(body, &inner, out);
        }
        GExpr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_free_locals(cond, shadowed, out);
            collect_free_locals(then_branch, shadowed, out);
            if let Some(else_branch) = else_branch {
                collect_free_locals(else_branch, shadowed, out);
            }
        }
        GExpr::Effect(call) => {
            collect_free_locals(&call.input, shadowed, out);
            if let Some(options) = &call.options {
                collect_free_locals(options, shadowed, out);
            }
        }
        GExpr::Group { handler, body, .. } => {
            collect_free_locals(body, shadowed, out);
            if let Some(handler) = handler {
                let mut inner = shadowed.clone();
                if handler.error != "_" {
                    inner.insert(handler.error.clone());
                }
                collect_free_locals(&handler.body, &inner, out);
            }
        }
        GExpr::Each {
            item,
            index,
            collection,
            body,
            ..
        } => {
            collect_free_locals(collection, shadowed, out);
            let mut inner = shadowed.clone();
            if item != "_" {
                inner.insert(item.clone());
            }
            if let Some(idx) = index
                && idx != "_"
            {
                inner.insert(idx.clone());
            }
            collect_free_locals(body, &inner, out);
        }
        GExpr::Parallel { bodies } => {
            for b in bodies {
                collect_free_locals(&b.body, shadowed, out);
            }
        }
        GExpr::Deadline { millis, body } => {
            collect_free_locals(millis, shadowed, out);
            collect_free_locals(body, shadowed, out);
        }
    }
}

// ============================================================================
// Backward liveness fixpoint & path depth
// ============================================================================

fn op_reads(op: &PureOp) -> Vec<SlotId> {
    match op {
        PureOp::EvalPure { reads, .. } => reads.clone(),
        PureOp::Assign { src, .. }
        | PureOp::BindKeyField { src, .. }
        | PureOp::DestructureVectorCheck { src }
        | PureOp::VectorItem { src, .. }
        | PureOp::VectorTail { src, .. }
        | PureOp::SeqItems { src, .. } => vec![*src],
        PureOp::InitEachBuffer { items_slot, .. } => vec![*items_slot],
        PureOp::EachBindItem { items_slot, .. } => vec![*items_slot],
        PureOp::EachStoreResult { val_slot, .. } => vec![*val_slot],
        PureOp::EachFinish { count_slot, .. } => vec![*count_slot],
        PureOp::BuildParMap { entries, .. } => entries.iter().map(|(_, s)| *s).collect(),
    }
}

fn op_writes(op: &PureOp) -> Vec<SlotId> {
    match op {
        PureOp::EvalPure { dst, .. }
        | PureOp::Assign { dst, .. }
        | PureOp::BindKeyField { dst, .. }
        | PureOp::VectorItem { dst, .. }
        | PureOp::VectorTail { dst, .. }
        | PureOp::SeqItems { dst, .. }
        | PureOp::EachFinish { dst, .. }
        | PureOp::BuildParMap { dst, .. } => vec![*dst],
        PureOp::DestructureVectorCheck { .. } | PureOp::EachStoreResult { .. } => Vec::new(),
        PureOp::InitEachBuffer { count_dst, .. } => vec![*count_dst],
        PureOp::EachBindItem {
            item_dst,
            index_dst,
            ..
        } => {
            let mut out = vec![*item_dst];
            if let Some(idx) = index_dst {
                out.push(*idx);
            }
            out
        }
    }
}

fn term_reads(term: &Term) -> Vec<SlotId> {
    match term {
        Term::Jump { .. }
        | Term::LoopInit { .. }
        | Term::LoopNext { .. }
        | Term::LoopExit { .. }
        | Term::LoopExitErr { .. }
        | Term::EachExitErr { .. }
        | Term::EnterGroup { .. }
        | Term::ExitGroupErr { .. }
        | Term::LeaveDeadlineOk { .. }
        | Term::LeaveDeadlineErr { .. }
        | Term::Catch { .. } => Vec::new(),
        Term::Branch { cond, .. } => vec![*cond],
        Term::BranchIfZero { val, .. } => vec![*val],
        Term::EachInit {
            items_slot,
            count_slot,
            ..
        }
        | Term::EachNext {
            items_slot,
            count_slot,
            ..
        } => {
            let mut out = vec![*items_slot];
            if let Some(c) = count_slot {
                out.push(*c);
            }
            out
        }
        Term::Effect {
            input_slot,
            options_slot,
            ..
        } => {
            let mut out = vec![*input_slot];
            if let Some(opt) = options_slot {
                out.push(*opt);
            }
            out
        }
        Term::ExitGroupOk { val_slot, .. } => vec![*val_slot],
        Term::EnterDeadline {
            now_slot,
            millis_slot,
            ..
        } => vec![*now_slot, *millis_slot],
        Term::ForkPar { children, .. } => children
            .iter()
            .flat_map(|c| c.captures.iter().copied())
            .collect(),
        Term::ForkEach {
            items_slot,
            count_slot,
            captures,
            ..
        } => {
            let mut out = vec![*items_slot, *count_slot];
            out.extend_from_slice(captures);
            out
        }
        Term::Fail { err_slot } => vec![*err_slot],
        Term::Return { val_slot } => vec![*val_slot],
    }
}

/// Successors of `term` paired with the slots defined along each edge.
fn term_succs(term: &Term) -> Vec<(StateId, Vec<SlotId>)> {
    match term {
        Term::Jump { next }
        | Term::LoopInit { body_pc: next, .. }
        | Term::LoopNext { body_pc: next, .. }
        | Term::LoopExit { next, .. }
        | Term::ExitGroupOk { next, .. }
        | Term::EnterDeadline { body_pc: next, .. }
        | Term::LeaveDeadlineOk { next } => vec![(*next, Vec::new())],
        Term::Branch {
            then_pc, else_pc, ..
        } => vec![(*then_pc, Vec::new()), (*else_pc, Vec::new())],
        Term::BranchIfZero {
            zero_pc,
            nonzero_pc,
            ..
        } => vec![(*zero_pc, Vec::new()), (*nonzero_pc, Vec::new())],
        Term::EachInit {
            body_pc, done_pc, ..
        }
        | Term::EachNext {
            body_pc, done_pc, ..
        } => vec![(*body_pc, Vec::new()), (*done_pc, Vec::new())],
        Term::LoopExitErr { next_err, .. }
        | Term::EachExitErr { next_err, .. }
        | Term::ExitGroupErr { next_err, .. }
        | Term::LeaveDeadlineErr { next_err } => {
            next_err.map(|p| (p, Vec::new())).into_iter().collect()
        }
        Term::Effect { dst, next, .. }
        | Term::ForkPar { dst, next, .. }
        | Term::ForkEach { dst, next, .. } => vec![(*next, vec![*dst])],
        Term::EnterGroup {
            dst,
            body_pc,
            skip_pc,
            ..
        } => vec![(*body_pc, Vec::new()), (*skip_pc, vec![*dst])],
        Term::Catch {
            err_slot,
            handler_pc,
        } => vec![(*handler_pc, vec![*err_slot])],
        Term::Fail { .. } | Term::Return { .. } => Vec::new(),
    }
}

fn is_unwind_term(term: &Term) -> bool {
    matches!(
        term,
        Term::ExitGroupErr { .. }
            | Term::LeaveDeadlineErr { .. }
            | Term::LoopExitErr { .. }
            | Term::EachExitErr { .. }
    )
}

fn unwind_next_err(term: &Term) -> Option<StateId> {
    match term {
        Term::ExitGroupErr { next_err, .. }
        | Term::LeaveDeadlineErr { next_err }
        | Term::LoopExitErr { next_err, .. }
        | Term::EachExitErr { next_err, .. } => *next_err,
        _ => None,
    }
}

fn compute_branch_liveness(branch: &mut CompiledBranch) {
    let n = branch.blocks.len();
    let mut live_in: Vec<BTreeSet<SlotId>> = vec![BTreeSet::new(); n];
    loop {
        let mut changed = false;
        for pc in (0..n).rev() {
            let blk = &branch.blocks[pc];
            let mut live = BTreeSet::new();
            for (succ, defs) in term_succs(&blk.term) {
                for &s in &live_in[succ as usize] {
                    if !defs.contains(&s) {
                        live.insert(s);
                    }
                }
            }
            for s in term_reads(&blk.term) {
                live.insert(s);
            }
            for op in blk.ops.iter().rev() {
                for w in op_writes(op) {
                    live.remove(&w);
                }
                for r in op_reads(op) {
                    live.insert(r);
                }
            }
            if !is_unwind_term(&blk.term)
                && let Some(epc) = blk.err_pc
            {
                for &s in &live_in[epc as usize] {
                    live.insert(s);
                }
            }
            for bl in &blk.live_buffers_in {
                live.insert(bl.items_slot);
                live.insert(bl.count_slot);
            }
            if live != live_in[pc] {
                live_in[pc] = live;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for (blk, live) in branch.blocks.iter_mut().zip(live_in) {
        blk.live_in = live.into_iter().collect();
    }
}

const MAX_AUTO_NARROW_FIELDS: usize = 4;
const MAX_AUTO_NARROW_PATH_DEPTH: usize = 4;

enum NarrowDefSite {
    /// Post-effect / post-group join block (insert projections at start of `join_pc`, moving all
    /// existing ops/term into `rest_pc`).
    JoinBlock {
        join_pc: StateId,
        own_exit_pc: Option<StateId>,
    },
    /// Single `PureOp::EvalPure { dst: slot, .. }` inside `def_pc` at `op_idx` (keep
    /// `ops[..=op_idx]`, append projections, move `ops[op_idx + 1..]` and `term` into `rest_pc`).
    PureOp { def_pc: StateId, op_idx: usize },
}

fn build_block_preds(branch: &CompiledBranch) -> Vec<Vec<StateId>> {
    let mut preds = vec![Vec::new(); branch.blocks.len()];
    for (pc_idx, blk) in branch.blocks.iter().enumerate() {
        let pc = pc_idx as StateId;
        for (succ, _) in term_succs(&blk.term) {
            preds[succ as usize].push(pc);
        }
        if !is_unwind_term(&blk.term)
            && let Some(epc) = blk.err_pc
        {
            preds[epc as usize].push(pc);
        }
    }
    for p in &mut preds {
        p.sort_unstable();
        p.dedup();
    }
    preds
}

/// Automatic compiler-side field narrowing: when a named effect-result slot is live across at
/// least one downstream suspension point (`Effect`, `ForkPar`, `ForkEach`) and EVERY downstream
/// use of that slot is a 2-argument static keyword lookup `(:k x)` / `(get x :k)` for 1–4
/// distinct fields, hoist those infallible `get` projections into a split join block right after
/// the effect completes and replace downstream lookups with the projected narrow slots.
///
/// Because `get` with a string key is total (never fails on any value, returning `nil` for
/// non-maps/missing keys), hoisting these projections preserves exact runtime semantics while
/// dropping the full object from all downstream snapshots.
fn narrow_live_fields(branch: &mut CompiledBranch) {
    let initial_slots = branch.num_slots;
    let mut fork_dsts: HashSet<SlotId> = HashSet::new();
    for blk in &branch.blocks {
        match blk.term {
            Term::ForkPar { dst, .. } | Term::ForkEach { dst, .. } => {
                fork_dsts.insert(dst);
            }
            _ => {}
        }
    }

    let mut preds = build_block_preds(branch);

    for slot in branch.num_params..initial_slots {
        let Some(Live::Let(Some(name))) = branch.slot_names.get(slot as usize).cloned() else {
            continue;
        };
        if name.starts_with('#') || name.starts_with("__futures_") || name == "_" {
            continue;
        }

        // Find all blocks that write `slot`.
        let mut writers: Vec<StateId> = Vec::new();
        for (pc_idx, blk) in branch.blocks.iter().enumerate() {
            let writes_in_ops = blk.ops.iter().any(|op| op_writes(op).contains(&slot));
            let writes_in_term = term_succs(&blk.term)
                .into_iter()
                .any(|(_, defs)| defs.contains(&slot));
            if writes_in_ops || writes_in_term {
                writers.push(pc_idx as StateId);
            }
        }

        // Identify the single dominating definition site (`NarrowDefSite`).
        let def_site = match writers.as_slice() {
            // Pattern A: plugged `EnterGroup` join (`ok_assign` + `skip_pc` -> `after_group_pc`).
            [w1, w2] => {
                let check_pair = |ok_pc: StateId, skip_pc: StateId| -> Option<(StateId, StateId)> {
                    let ok_blk = &branch.blocks[ok_pc as usize];
                    let skip_blk = &branch.blocks[skip_pc as usize];
                    let Term::ExitGroupOk {
                        val_slot,
                        next: ok_next,
                        ..
                    } = ok_blk.term
                    else {
                        return None;
                    };
                    if val_slot != slot {
                        return None;
                    }
                    // Ensure `ok_blk` is copying a non-ForkPar result into `slot`.
                    let body_src = match ok_blk.ops.as_slice() {
                        [PureOp::Assign { dst, src }] if *dst == slot => *src,
                        _ => return None,
                    };
                    if fork_dsts.contains(&body_src) {
                        return None;
                    }
                    let Term::Jump { next: skip_next } = skip_blk.term else {
                        return None;
                    };
                    if skip_next != ok_next {
                        return None;
                    }
                    if !matches!(
                        skip_blk.ops.as_slice(),
                        [PureOp::Assign { dst, .. }] if *dst == slot
                    ) {
                        return None;
                    }
                    Some((ok_next, ok_pc))
                };
                if let Some((join_pc, ok_pc)) =
                    check_pair(*w1, *w2).or_else(|| check_pair(*w2, *w1))
                {
                    let mut expected = vec![*w1, *w2];
                    expected.sort_unstable();
                    if preds[join_pc as usize] != expected {
                        continue;
                    }
                    NarrowDefSite::JoinBlock {
                        join_pc,
                        own_exit_pc: Some(ok_pc),
                    }
                } else {
                    continue;
                }
            }
            // Pattern B: unplugged direct `Term::Effect { dst: slot, next }`, OR
            // Pattern C: single `PureOp::EvalPure { dst: slot, .. }` in `writer_pc`.
            [writer_pc] => {
                let blk = &branch.blocks[*writer_pc as usize];
                let op_write_indices: Vec<usize> = blk
                    .ops
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, op)| op_writes(op).contains(&slot).then_some(idx))
                    .collect();
                let term_writes = term_succs(&blk.term)
                    .into_iter()
                    .any(|(_, defs)| defs.contains(&slot));

                if op_write_indices.is_empty() && term_writes {
                    let Term::Effect { dst, next, .. } = blk.term else {
                        continue;
                    };
                    if dst != slot || preds[next as usize] != vec![*writer_pc] {
                        continue;
                    }
                    NarrowDefSite::JoinBlock {
                        join_pc: next,
                        own_exit_pc: None,
                    }
                } else if !term_writes
                    && let [op_idx] = op_write_indices.as_slice()
                    && matches!(blk.ops[*op_idx], PureOp::EvalPure { dst, .. } if dst == slot)
                    && !blk.ops[..=*op_idx]
                        .iter()
                        .any(|op| op_reads(op).contains(&slot))
                {
                    NarrowDefSite::PureOp {
                        def_pc: *writer_pc,
                        op_idx: *op_idx,
                    }
                } else {
                    continue;
                }
            }
            _ => continue,
        };

        let (split_pc, own_exit_pc) = match def_site {
            NarrowDefSite::JoinBlock {
                join_pc,
                own_exit_pc,
            } => (join_pc, own_exit_pc),
            NarrowDefSite::PureOp { def_pc, .. } => (def_pc, None),
        };

        // Safety: `split_pc`'s `err_pc` must not read `slot` (it cannot in valid lexical scope,
        // checked explicitly here for verifier soundness).
        if let Some(epc) = branch.blocks[split_pc as usize].err_pc
            && branch.blocks[epc as usize].live_in.contains(&slot)
        {
            continue;
        }

        // Only narrow if `slot` would actually be live at >= 1 capturable suspension block.
        let eliminated_sites = branch
            .blocks
            .iter()
            .filter(|blk| {
                blk.live_in.contains(&slot)
                    && matches!(
                        blk.term,
                        Term::Effect { .. } | Term::ForkPar { .. } | Term::ForkEach { .. }
                    )
            })
            .count() as u32;
        if eliminated_sites == 0 {
            continue;
        }

        // Verify EVERY use of `slot` across the entire branch is an unshadowed 2-arg static
        // keyword lookup chain (`(:k x)`, `(:a (:b x))`, `(get-in x [:a :b])`) inside `EvalPure`.
        let mut paths: BTreeSet<Vec<String>> = BTreeSet::new();
        let mut can_narrow = true;
        for (pc_idx, blk) in branch.blocks.iter().enumerate() {
            let pc = pc_idx as StateId;
            if Some(pc) != own_exit_pc && term_reads(&blk.term).contains(&slot) {
                can_narrow = false;
                break;
            }
            for bl in &blk.live_buffers_in {
                if bl.items_slot == slot || bl.count_slot == slot {
                    can_narrow = false;
                    break;
                }
            }
            if !can_narrow {
                break;
            }
            for op in &blk.ops {
                if !op_reads(op).contains(&slot) {
                    continue;
                }
                match op {
                    PureOp::EvalPure {
                        expr, bound_locals, ..
                    } => {
                        let target_names: HashSet<&str> = bound_locals
                            .iter()
                            .filter(|(_, s)| *s == slot)
                            .map(|(n, _)| n.as_str())
                            .collect();
                        if target_names.is_empty() {
                            can_narrow = false;
                            break;
                        }
                        let mut shadowed = HashSet::new();
                        if !collect_narrowable_gexpr_paths(
                            expr,
                            &target_names,
                            &mut shadowed,
                            &mut paths,
                        ) {
                            can_narrow = false;
                            break;
                        }
                    }
                    _ => {
                        can_narrow = false;
                        break;
                    }
                }
            }
            if !can_narrow {
                break;
            }
        }

        if !can_narrow || paths.is_empty() || paths.len() > MAX_AUTO_NARROW_FIELDS {
            continue;
        }

        // Allocate fresh narrow slots, one per projected static path.
        let mut path_map: BTreeMap<Vec<String>, (SlotId, String)> = BTreeMap::new();
        let mut field_labels: Vec<String> = Vec::with_capacity(paths.len());
        for path in &paths {
            let label = path.join(".");
            let proj_slot = branch.slot_names.len() as SlotId;
            branch
                .slot_names
                .push(Live::Let(Some(format!("{name}:{label}"))));
            branch.num_slots += 1;
            let local_name = format!("#narrow_{slot}_{proj_slot}");
            path_map.insert(path.clone(), (proj_slot, local_name));
            field_labels.push(label);
        }

        // Split `split_pc` in place:
        // - For `JoinBlock`, all original ops & term move to `rest_pc`; `split_pc` runs only the
        //   projections and jumps to `rest_pc`.
        // - For `PureOp { def_pc, op_idx }`, `ops[..=op_idx]` stay in `split_pc` followed by the
        //   projections, while `ops[op_idx + 1..]` and `term` move to `rest_pc`.
        let rest_pc = branch.blocks.len() as StateId;
        let orig_blk = &mut branch.blocks[split_pc as usize];
        let moved_ops = match def_site {
            NarrowDefSite::JoinBlock { .. } => std::mem::take(&mut orig_blk.ops),
            NarrowDefSite::PureOp { op_idx, .. } => orig_blk.ops.split_off(op_idx + 1),
        };
        let rest_blk = Block {
            ops: moved_ops,
            term: std::mem::replace(&mut orig_blk.term, Term::Jump { next: rest_pc }),
            err_pc: orig_blk.err_pc,
            open_groups: orig_blk.open_groups.clone(),
            path_entries: orig_blk.path_entries.clone(),
            deadline_depth: orig_blk.deadline_depth,
            live_in: Vec::new(),
            live_buffers_in: orig_blk.live_buffers_in.clone(),
        };
        for (path, &(proj_slot, _)) in &path_map {
            let mut proj_expr = GExpr::Local {
                name: "#narrow_src".to_string(),
            };
            for seg in path {
                proj_expr = GExpr::Call {
                    op: PureExprOp::Get,
                    args: vec![
                        proj_expr,
                        GExpr::Lit {
                            value: Value::String(seg.clone()),
                        },
                    ],
                };
            }
            orig_blk.ops.push(PureOp::EvalPure {
                dst: proj_slot,
                reads: vec![slot],
                expr: Box::new(proj_expr),
                bound_locals: vec![("#narrow_src".to_string(), slot)],
                fail_ids: Vec::new(),
            });
        }
        branch.blocks.push(rest_blk);

        // Rewrite every downstream `PureOp::EvalPure` reading `slot` (skipping `split_pc`).
        for (pc_idx, blk) in branch.blocks.iter_mut().enumerate() {
            if pc_idx as StateId == split_pc {
                continue;
            }
            for op in &mut blk.ops {
                if let PureOp::EvalPure {
                    reads,
                    expr,
                    bound_locals,
                    ..
                } = op
                    && reads.contains(&slot)
                {
                    let target_names: HashSet<String> = bound_locals
                        .iter()
                        .filter(|(_, s)| *s == slot)
                        .map(|(n, _)| n.clone())
                        .collect();
                    let mut shadowed = HashSet::new();
                    let mut used_paths: BTreeSet<Vec<String>> = BTreeSet::new();
                    rewrite_narrowed_gexpr(
                        expr,
                        &target_names,
                        &path_map,
                        &mut shadowed,
                        &mut used_paths,
                    );
                    reads.retain(|&s| s != slot);
                    bound_locals.retain(|(_, s)| *s != slot);
                    for p in used_paths {
                        let (proj_slot, ref local_name) = path_map[&p];
                        if !reads.contains(&proj_slot) {
                            reads.push(proj_slot);
                        }
                        bound_locals.push((local_name.clone(), proj_slot));
                    }
                    reads.sort_unstable();
                    reads.dedup();
                }
            }
        }

        branch.narrowed_slots.push(NarrowedSlot {
            binding: name,
            fields: field_labels,
            eliminated_sites,
        });

        // Recompute liveness and predecessors for any remaining candidates.
        compute_branch_liveness(branch);
        preds = build_block_preds(branch);
    }
}

/// Extract a static keyword access path of length `1..=MAX_AUTO_NARROW_PATH_DEPTH` rooted at an
/// unshadowed local in `targets`, supporting chained 2-arg `get` (`(:id (:customer order))`) and
/// 2-arg `get-in` (`(get-in order [:customer :id])`).
fn extract_static_path(
    expr: &GExpr,
    targets: &HashSet<&str>,
    shadowed: &HashSet<String>,
) -> Option<Vec<String>> {
    match expr {
        GExpr::Call {
            op: PureExprOp::Get,
            args,
        } if args.len() == 2 => {
            let key = static_get_key(&args[1])?.to_string();
            if let GExpr::Local { name } = &args[0]
                && targets.contains(name.as_str())
                && !shadowed.contains(name)
            {
                return Some(vec![key]);
            }
            let mut prefix = extract_static_path(&args[0], targets, shadowed)?;
            if prefix.len() >= MAX_AUTO_NARROW_PATH_DEPTH {
                return None;
            }
            prefix.push(key);
            Some(prefix)
        }
        GExpr::Call {
            op: PureExprOp::GetIn,
            args,
        } if args.len() == 2 => {
            let GExpr::Vector { items } = &args[1] else {
                return None;
            };
            if items.is_empty() || items.len() > MAX_AUTO_NARROW_PATH_DEPTH {
                return None;
            }
            let segs: Option<Vec<String>> = items
                .iter()
                .map(|it| static_get_key(it).map(str::to_string))
                .collect();
            let segs = segs?;
            if let GExpr::Local { name } = &args[0]
                && targets.contains(name.as_str())
                && !shadowed.contains(name)
            {
                return Some(segs);
            }
            let mut prefix = extract_static_path(&args[0], targets, shadowed)?;
            if prefix.len() + segs.len() > MAX_AUTO_NARROW_PATH_DEPTH {
                return None;
            }
            prefix.extend(segs);
            Some(prefix)
        }
        _ => None,
    }
}

fn static_get_key(expr: &GExpr) -> Option<&str> {
    match expr {
        GExpr::Lit {
            value: Value::String(s),
        }
        | GExpr::Kw { name: s } => Some(s.as_str()),
        _ => None,
    }
}

fn collect_pattern_bound_names(pattern: &GPattern, out: &mut Vec<String>) {
    match pattern {
        GPattern::Wildcard => {}
        GPattern::Ident { name } => out.push(name.clone()),
        GPattern::Keys { keys, as_name, .. } => {
            out.extend(keys.iter().cloned());
            if let Some(a) = as_name {
                out.push(a.clone());
            }
        }
        GPattern::Vector {
            items,
            rest,
            as_name,
        } => {
            for i in items {
                collect_pattern_bound_names(i, out);
            }
            if let Some(r) = rest {
                collect_pattern_bound_names(r, out);
            }
            if let Some(a) = as_name {
                out.push(a.clone());
            }
        }
    }
}

fn collect_narrowable_gexpr_pattern_defaults(
    pattern: &GPattern,
    targets: &HashSet<&str>,
    shadowed: &mut HashSet<String>,
    paths: &mut BTreeSet<Vec<String>>,
) -> bool {
    match pattern {
        GPattern::Wildcard | GPattern::Ident { .. } => true,
        GPattern::Keys { defaults, .. } => defaults
            .values()
            .all(|d| collect_narrowable_gexpr_paths(d, targets, shadowed, paths)),
        GPattern::Vector { items, rest, .. } => {
            items
                .iter()
                .all(|i| collect_narrowable_gexpr_pattern_defaults(i, targets, shadowed, paths))
                && rest.as_deref().is_none_or(|r| {
                    collect_narrowable_gexpr_pattern_defaults(r, targets, shadowed, paths)
                })
        }
    }
}

/// Returns `true` iff every unshadowed occurrence of any name in `targets` inside `expr` is the
/// root of a 2-arg static keyword path (`get` chain or `get-in`), collecting those paths.
fn collect_narrowable_gexpr_paths(
    expr: &GExpr,
    targets: &HashSet<&str>,
    shadowed: &mut HashSet<String>,
    paths: &mut BTreeSet<Vec<String>>,
) -> bool {
    if let Some(path) = extract_static_path(expr, targets, shadowed) {
        paths.insert(path);
        return true;
    }
    match expr {
        GExpr::Lit { .. } | GExpr::Kw { .. } | GExpr::Big { .. } | GExpr::Ref { .. } => true,
        GExpr::Local { name } => shadowed.contains(name) || !targets.contains(name.as_str()),
        GExpr::Call { args, .. } | GExpr::Fail { args, .. } | GExpr::Recur { args } => args
            .iter()
            .all(|a| collect_narrowable_gexpr_paths(a, targets, shadowed, paths)),
        GExpr::Vector { items } | GExpr::Set { items } => items
            .iter()
            .all(|i| collect_narrowable_gexpr_paths(i, targets, shadowed, paths)),
        GExpr::Entries { entries } => entries.iter().all(|(k, v)| {
            collect_narrowable_gexpr_paths(k, targets, shadowed, paths)
                && collect_narrowable_gexpr_paths(v, targets, shadowed, paths)
        }),
        GExpr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_narrowable_gexpr_paths(cond, targets, shadowed, paths)
                && collect_narrowable_gexpr_paths(then_branch, targets, shadowed, paths)
                && else_branch
                    .as_deref()
                    .is_none_or(|e| collect_narrowable_gexpr_paths(e, targets, shadowed, paths))
        }
        GExpr::Let { bindings, body } | GExpr::Loop { bindings, body, .. } => {
            let mut newly_shadowed = Vec::new();
            let mut ok = true;
            for b in bindings {
                if !collect_narrowable_gexpr_paths(&b.value, targets, shadowed, paths)
                    || !collect_narrowable_gexpr_pattern_defaults(
                        &b.pattern, targets, shadowed, paths,
                    )
                {
                    ok = false;
                    break;
                }
                let mut names = Vec::new();
                collect_pattern_bound_names(&b.pattern, &mut names);
                for n in names {
                    if shadowed.insert(n.clone()) {
                        newly_shadowed.push(n);
                    }
                }
            }
            if ok {
                ok = collect_narrowable_gexpr_paths(body, targets, shadowed, paths);
            }
            for n in newly_shadowed {
                shadowed.remove(&n);
            }
            ok
        }
        GExpr::Coll {
            params,
            body,
            collection,
            init,
            ..
        } => {
            if !collect_narrowable_gexpr_paths(collection, targets, shadowed, paths) {
                return false;
            }
            if let Some(init_expr) = init
                && !collect_narrowable_gexpr_paths(init_expr, targets, shadowed, paths)
            {
                return false;
            }
            let mut newly_shadowed = Vec::new();
            for p in params {
                if shadowed.insert(p.clone()) {
                    newly_shadowed.push(p.clone());
                }
            }
            let ok = collect_narrowable_gexpr_paths(body, targets, shadowed, paths);
            for n in newly_shadowed {
                shadowed.remove(&n);
            }
            ok
        }
        _ => false,
    }
}

fn rewrite_narrowed_pattern_defaults(
    pattern: &mut GPattern,
    targets: &HashSet<String>,
    path_map: &BTreeMap<Vec<String>, (SlotId, String)>,
    shadowed: &mut HashSet<String>,
    used_paths: &mut BTreeSet<Vec<String>>,
) {
    match pattern {
        GPattern::Wildcard | GPattern::Ident { .. } => {}
        GPattern::Keys { defaults, .. } => {
            for d in defaults.values_mut() {
                rewrite_narrowed_gexpr(d, targets, path_map, shadowed, used_paths);
            }
        }
        GPattern::Vector { items, rest, .. } => {
            for i in items {
                rewrite_narrowed_pattern_defaults(i, targets, path_map, shadowed, used_paths);
            }
            if let Some(r) = rest {
                rewrite_narrowed_pattern_defaults(r, targets, path_map, shadowed, used_paths);
            }
        }
    }
}

fn rewrite_narrowed_gexpr(
    expr: &mut GExpr,
    targets: &HashSet<String>,
    path_map: &BTreeMap<Vec<String>, (SlotId, String)>,
    shadowed: &mut HashSet<String>,
    used_paths: &mut BTreeSet<Vec<String>>,
) {
    let target_refs: HashSet<&str> = targets.iter().map(String::as_str).collect();
    if let Some(path) = extract_static_path(expr, &target_refs, shadowed)
        && let Some((_, local_name)) = path_map.get(&path)
    {
        used_paths.insert(path);
        *expr = GExpr::Local {
            name: local_name.clone(),
        };
        return;
    }

    match expr {
        GExpr::Lit { .. }
        | GExpr::Kw { .. }
        | GExpr::Big { .. }
        | GExpr::Ref { .. }
        | GExpr::Local { .. } => {}
        GExpr::Call { args, .. } | GExpr::Fail { args, .. } | GExpr::Recur { args } => {
            for a in args {
                rewrite_narrowed_gexpr(a, targets, path_map, shadowed, used_paths);
            }
        }
        GExpr::Vector { items } | GExpr::Set { items } => {
            for i in items {
                rewrite_narrowed_gexpr(i, targets, path_map, shadowed, used_paths);
            }
        }
        GExpr::Entries { entries } => {
            for (k, v) in entries {
                rewrite_narrowed_gexpr(k, targets, path_map, shadowed, used_paths);
                rewrite_narrowed_gexpr(v, targets, path_map, shadowed, used_paths);
            }
        }
        GExpr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            rewrite_narrowed_gexpr(cond, targets, path_map, shadowed, used_paths);
            rewrite_narrowed_gexpr(then_branch, targets, path_map, shadowed, used_paths);
            if let Some(el) = else_branch {
                rewrite_narrowed_gexpr(el, targets, path_map, shadowed, used_paths);
            }
        }
        GExpr::Let { bindings, body } | GExpr::Loop { bindings, body, .. } => {
            let mut newly_shadowed = Vec::new();
            for b in bindings {
                rewrite_narrowed_gexpr(&mut b.value, targets, path_map, shadowed, used_paths);
                rewrite_narrowed_pattern_defaults(
                    &mut b.pattern,
                    targets,
                    path_map,
                    shadowed,
                    used_paths,
                );
                let mut names = Vec::new();
                collect_pattern_bound_names(&b.pattern, &mut names);
                for n in names {
                    if shadowed.insert(n.clone()) {
                        newly_shadowed.push(n);
                    }
                }
            }
            rewrite_narrowed_gexpr(body, targets, path_map, shadowed, used_paths);
            for n in newly_shadowed {
                shadowed.remove(&n);
            }
        }
        GExpr::Coll {
            params,
            body,
            collection,
            init,
            ..
        } => {
            rewrite_narrowed_gexpr(collection, targets, path_map, shadowed, used_paths);
            if let Some(init_expr) = init {
                rewrite_narrowed_gexpr(init_expr, targets, path_map, shadowed, used_paths);
            }
            let mut newly_shadowed = Vec::new();
            for p in params {
                if shadowed.insert(p.clone()) {
                    newly_shadowed.push(p.clone());
                }
            }
            rewrite_narrowed_gexpr(body, targets, path_map, shadowed, used_paths);
            for n in newly_shadowed {
                shadowed.remove(&n);
            }
        }
        _ => {}
    }
}

fn compute_max_path_depth(branches: &[CompiledBranch]) -> u32 {
    if branches.is_empty() {
        return 0;
    }
    let mut entry_depth = vec![0u32; branches.len()];
    let mut queue = VecDeque::new();
    queue.push_back(0usize);
    while let Some(bid) = queue.pop_front() {
        let base = entry_depth[bid];
        for blk in &branches[bid].blocks {
            match &blk.term {
                Term::ForkPar { children, .. } => {
                    let child_base = base + blk.path_entries.len() as u32 + 1;
                    for c in children {
                        let cid = c.branch as usize;
                        if child_base > entry_depth[cid] {
                            entry_depth[cid] = child_base;
                            queue.push_back(cid);
                        }
                    }
                }
                Term::ForkEach { branch, .. } => {
                    let child_base = base + blk.path_entries.len() as u32 + 1;
                    let cid = *branch as usize;
                    if child_base > entry_depth[cid] {
                        entry_depth[cid] = child_base;
                        queue.push_back(cid);
                    }
                }
                _ => {}
            }
        }
    }
    branches
        .iter()
        .enumerate()
        .map(|(i, b)| entry_depth[i] + b.max_local_path_depth)
        .max()
        .unwrap_or(0)
}

// ============================================================================
// Total static verifier (`verify_program`)
// ============================================================================

fn err(branch: Option<BranchId>, pc: Option<StateId>, message: impl Into<String>) -> VerifyError {
    VerifyError {
        branch,
        pc,
        message: message.into(),
    }
}

fn is_failable_op(op: &PureOp) -> bool {
    matches!(
        op,
        PureOp::EvalPure { .. } | PureOp::DestructureVectorCheck { .. } | PureOp::SeqItems { .. }
    )
}

fn is_failable_term(term: &Term) -> bool {
    matches!(
        term,
        Term::Effect { .. }
            | Term::EnterGroup { .. }
            | Term::EnterDeadline { .. }
            | Term::Catch { .. }
            | Term::ForkPar { .. }
            | Term::ForkEach { .. }
            | Term::Fail { .. }
    )
}

/// Total static verifier checking every structural, liveness, definite-assignment,
/// stack-discipline, error-safety, and key-table invariant on `program`.
pub fn verify_program(program: &CompiledProgram) -> Result<(), VerifyError> {
    if program.branches.is_empty() {
        return Err(err(None, None, "program has no root branch"));
    }
    program
        .tables
        .check_keys()
        .map_err(|e| err(None, None, format!("tables.check_keys failed: {e}")))?;
    if program.tables.branches.len() != program.branches.len() {
        return Err(err(
            None,
            None,
            format!(
                "tables.branches.len() ({}) != branches.len() ({})",
                program.tables.branches.len(),
                program.branches.len()
            ),
        ));
    }

    for (idx, branch) in program.branches.iter().enumerate() {
        if branch.id != idx as BranchId {
            return Err(err(
                Some(branch.id),
                None,
                format!("branch id {} does not match index {idx}", branch.id),
            ));
        }
        let meta = &program.tables.branches[idx];
        if meta.group != branch.group
            || meta.is_each_item != branch.is_each_item
            || meta.num_states != branch.blocks.len() as u32
        {
            return Err(err(
                Some(branch.id),
                None,
                "tables.branches metadata mismatch",
            ));
        }
        verify_branch(program, branch, meta)?;
    }

    Ok(())
}

fn verify_branch(
    program: &CompiledProgram,
    branch: &CompiledBranch,
    meta: &BranchMeta,
) -> Result<(), VerifyError> {
    let bid = branch.id;
    let n = branch.blocks.len();
    if (branch.entry as usize) >= n {
        return Err(err(Some(bid), None, "entry block out of bounds"));
    }
    if branch.entry != 0 {
        return Err(err(
            Some(bid),
            None,
            format!("entry must be 0, got {}", branch.entry),
        ));
    }
    if branch.num_params > branch.num_slots {
        return Err(err(
            Some(bid),
            None,
            format!(
                "num_params ({}) > num_slots ({})",
                branch.num_params, branch.num_slots
            ),
        ));
    }
    if branch.slot_names.len() != branch.num_slots as usize {
        return Err(err(
            Some(bid),
            None,
            format!(
                "slot_names len ({}) != num_slots ({})",
                branch.slot_names.len(),
                branch.num_slots
            ),
        ));
    }

    let entry_blk = &branch.blocks[branch.entry as usize];
    if !entry_blk.open_groups.is_empty() {
        return Err(err(
            Some(bid),
            Some(branch.entry),
            "entry block must have empty open_groups",
        ));
    }
    if entry_blk.deadline_depth != 0 {
        return Err(err(
            Some(bid),
            Some(branch.entry),
            "entry block must have deadline_depth == 0",
        ));
    }
    if !entry_blk.path_entries.is_empty() {
        return Err(err(
            Some(bid),
            Some(branch.entry),
            "entry block must have empty path_entries",
        ));
    }
    if !entry_blk.live_buffers_in.is_empty() {
        return Err(err(
            Some(bid),
            Some(branch.entry),
            "entry block must have empty live_buffers_in",
        ));
    }
    if let Some(&bad) = entry_blk.live_in.iter().find(|&&s| s >= branch.num_params) {
        return Err(err(
            Some(bid),
            Some(branch.entry),
            format!("entry block reads non-param slot {bad}"),
        ));
    }

    // Collect `BindKeyField` temp slots and finishing buffers for EachFinish verification.
    let mut key_field_temps: HashSet<SlotId> = HashSet::new();
    let mut finishing_preds: HashMap<StateId, Vec<(StateId, BufferId)>> = HashMap::new();
    for (pc_idx, blk) in branch.blocks.iter().enumerate() {
        let pc = pc_idx as StateId;
        for op in &blk.ops {
            if let PureOp::BindKeyField { dst, .. } = op {
                key_field_temps.insert(*dst);
            }
        }
        match blk.term {
            Term::EachInit { depth, done_pc, .. } | Term::EachNext { depth, done_pc, .. } => {
                // Find the buffer at `depth` active before the terminator.
                let buf = blk
                    .live_buffers_in
                    .iter()
                    .find(|bl| bl.at_depth == depth)
                    .map(|bl| bl.buf)
                    .or_else(|| {
                        blk.ops.iter().rev().find_map(|op| match op {
                            PureOp::InitEachBuffer { buf, .. } => Some(*buf),
                            _ => None,
                        })
                    });
                if let Some(buf) = buf {
                    finishing_preds.entry(done_pc).or_default().push((pc, buf));
                }
            }
            _ => {}
        }
    }

    // Check every block.
    for (pc_idx, blk) in branch.blocks.iter().enumerate() {
        let pc = pc_idx as StateId;
        // 1. live_in sorted, unique, < num_slots
        if blk.live_in.windows(2).any(|w| w[0] >= w[1]) {
            return Err(err(
                Some(bid),
                Some(pc),
                "live_in must be strictly sorted and deduplicated",
            ));
        }
        if let Some(&bad) = blk.live_in.iter().find(|&&s| s >= branch.num_slots) {
            return Err(err(
                Some(bid),
                Some(pc),
                format!("live_in slot {bad} >= num_slots {}", branch.num_slots),
            ));
        }

        // 2. live_buffers_in sorted, unique, valid bounds and slots
        if blk.live_buffers_in.windows(2).any(|w| w[0].buf >= w[1].buf) {
            return Err(err(
                Some(bid),
                Some(pc),
                "live_buffers_in must be strictly sorted by BufferId",
            ));
        }
        let mut active_bufs: BTreeMap<BufferId, u32> = BTreeMap::new();
        for bl in &blk.live_buffers_in {
            if bl.buf >= branch.num_buffers {
                return Err(err(
                    Some(bid),
                    Some(pc),
                    format!("BufferId {} >= num_buffers {}", bl.buf, branch.num_buffers),
                ));
            }
            if !blk.live_in.contains(&bl.items_slot) || !blk.live_in.contains(&bl.count_slot) {
                return Err(err(
                    Some(bid),
                    Some(pc),
                    format!(
                        "BufferLive {} items_slot ({}) or count_slot ({}) missing from live_in",
                        bl.buf, bl.items_slot, bl.count_slot
                    ),
                ));
            }
            if (bl.at_depth as usize) >= blk.path_entries.len()
                || !matches!(blk.path_entries[bl.at_depth as usize], Entry::Pass(_))
            {
                return Err(err(
                    Some(bid),
                    Some(pc),
                    format!(
                        "BufferLive {} at_depth {} invalid for path_entries len {}",
                        bl.buf,
                        bl.at_depth,
                        blk.path_entries.len()
                    ),
                ));
            }
            active_bufs.insert(bl.buf, bl.at_depth);
        }

        // Incoming finishing buffers from EachInit / EachNext done edges.
        let mut finishable_bufs: BTreeSet<BufferId> = BTreeSet::new();
        if let Some(preds) = finishing_preds.get(&pc)
            && let Some((_, first_buf)) = preds.first()
        {
            if preds.iter().any(|(_, b)| b != first_buf) {
                return Err(err(
                    Some(bid),
                    Some(pc),
                    "done_pc receives inconsistent finishing buffers",
                ));
            }
            finishable_bufs.insert(*first_buf);
        }

        // 3. Simulate ops: definite assignment & buffer lifecycle
        let mut avail: BTreeSet<SlotId> = blk.live_in.iter().copied().collect();
        let entry_avail = avail.clone();
        for op in &blk.ops {
            for r in op_reads(op) {
                if !avail.contains(&r) {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        format!("op reads uninitialized slot {r}"),
                    ));
                }
            }
            for w in op_writes(op) {
                if w >= branch.num_slots {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        format!("op writes out-of-bounds slot {w}"),
                    ));
                }
            }
            match op {
                PureOp::InitEachBuffer { buf, .. } => {
                    if *buf >= branch.num_buffers || active_bufs.contains_key(buf) {
                        return Err(err(
                            Some(bid),
                            Some(pc),
                            format!("InitEachBuffer invalid or duplicate buf {buf}"),
                        ));
                    }
                    active_bufs.insert(*buf, blk.path_entries.len() as u32);
                }
                PureOp::EachBindItem { depth, .. } => {
                    if (*depth as usize) >= blk.path_entries.len()
                        || !matches!(blk.path_entries[*depth as usize], Entry::Pass(_))
                    {
                        return Err(err(
                            Some(bid),
                            Some(pc),
                            format!("EachBindItem at depth {depth} has no active pass entry"),
                        ));
                    }
                }
                PureOp::EachStoreResult { buf, depth, .. } => {
                    if active_bufs.get(buf) != Some(depth) {
                        return Err(err(
                            Some(bid),
                            Some(pc),
                            format!("EachStoreResult buf {buf} not active at depth {depth}"),
                        ));
                    }
                }
                PureOp::EachFinish { buf, .. }
                    if !finishable_bufs.remove(buf) && active_bufs.remove(buf).is_none() =>
                {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        format!("EachFinish buf {buf} is not active or finishable"),
                    ));
                }
                _ => {}
            }
            for w in op_writes(op) {
                avail.insert(w);
            }
        }
        if !finishable_bufs.is_empty() {
            return Err(err(
                Some(bid),
                Some(pc),
                "finishing Each buffer was not consumed by EachFinish",
            ));
        }

        // 4. BindKeyField temp safety
        if let Term::BranchIfZero { val, zero_pc, .. } = blk.term {
            for op in &blk.ops {
                if let PureOp::BindKeyField { dst, .. } = op
                    && *dst == val
                {
                    let zblk = branch
                        .blocks
                        .get(zero_pc as usize)
                        .ok_or_else(|| err(Some(bid), Some(pc), "BranchIfZero zero_pc OOB"))?;
                    if zblk.live_in.contains(dst) {
                        return Err(err(
                            Some(bid),
                            Some(pc),
                            format!("BindKeyField temp slot {dst} is live at zero_pc {zero_pc}"),
                        ));
                    }
                }
            }
        }
        let is_capture_point = matches!(
            blk.term,
            Term::Effect { .. } | Term::ForkPar { .. } | Term::ForkEach { .. }
        ) || branch.blocks.iter().any(|other| {
            matches!(
                other.term,
                Term::Effect { next, .. } if post_effect_checkpoint_pc(branch, next) == pc
            )
        });
        if is_capture_point {
            for &t in &key_field_temps {
                if blk.live_in.contains(&t) {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        format!("BindKeyField temp slot {t} live at capturable pc {pc}"),
                    ));
                }
            }
        }

        // 5. Error-safety invariant: no op before/at a failure point may clobber `err_pc.live_in`
        if let Some(epc) = blk.err_pc {
            let err_blk = branch
                .blocks
                .get(epc as usize)
                .ok_or_else(|| err(Some(bid), Some(pc), format!("err_pc {epc} out of bounds")))?;
            let last_fail = if is_failable_term(&blk.term) {
                Some(usize::MAX)
            } else {
                blk.ops.iter().rposition(is_failable_op)
            };
            if let Some(limit) = last_fail {
                for (i, op) in blk.ops.iter().enumerate() {
                    if i <= limit {
                        for w in op_writes(op) {
                            if err_blk.live_in.contains(&w) {
                                return Err(err(
                                    Some(bid),
                                    Some(pc),
                                    format!("op {i} writes slot {w} which is live in err_pc {epc}"),
                                ));
                            }
                        }
                    }
                }
            }
        }

        // 6. Error edge invariant
        if is_unwind_term(&blk.term) {
            if !blk.ops.is_empty() {
                return Err(err(Some(bid), Some(pc), "unwind block must have empty ops"));
            }
            if blk.err_pc != unwind_next_err(&blk.term) {
                return Err(err(
                    Some(bid),
                    Some(pc),
                    "unwind block err_pc must equal terminator next_err",
                ));
            }
        } else {
            verify_err_edge(
                branch,
                pc,
                blk.err_pc,
                &blk.open_groups,
                blk.deadline_depth,
                &blk.path_entries,
                &entry_avail,
                &blk.live_buffers_in,
            )?;
        }

        // 7. Terminator reads
        for r in term_reads(&blk.term) {
            if !avail.contains(&r) {
                return Err(err(
                    Some(bid),
                    Some(pc),
                    format!("terminator reads uninitialized slot {r}"),
                ));
            }
        }

        // 8. Terminator edges & stack invariants
        let active_buf_list = |map: &BTreeMap<BufferId, u32>| -> Vec<(BufferId, u32)> {
            map.iter().map(|(&b, &d)| (b, d)).collect()
        };
        let check_edge = |target: StateId,
                          exp_groups: &[u32],
                          exp_dd: u32,
                          exp_path: &[Entry],
                          edge_avail: &BTreeSet<SlotId>,
                          exp_bufs: &[(BufferId, u32)]|
         -> Result<(), VerifyError> {
            verify_edge(
                branch, pc, target, exp_groups, exp_dd, exp_path, edge_avail, exp_bufs,
            )
        };
        let check_err_target = |target: Option<StateId>,
                                exp_groups: &[u32],
                                exp_dd: u32,
                                exp_path: &[Entry],
                                edge_avail: &BTreeSet<SlotId>,
                                exp_bufs: &[(BufferId, u32)]|
         -> Result<(), VerifyError> {
            let bufs: Vec<BufferLive> = blk
                .live_buffers_in
                .iter()
                .filter(|bl| exp_bufs.iter().any(|&(b, _)| b == bl.buf))
                .copied()
                .collect();
            verify_err_edge(
                branch, pc, target, exp_groups, exp_dd, exp_path, edge_avail, &bufs,
            )
        };

        let cur_bufs = active_buf_list(&active_bufs);
        match &blk.term {
            Term::Jump { next } => {
                check_edge(
                    *next,
                    &blk.open_groups,
                    blk.deadline_depth,
                    &blk.path_entries,
                    &avail,
                    &cur_bufs,
                )?;
            }
            Term::Branch {
                then_pc, else_pc, ..
            } => {
                check_edge(
                    *then_pc,
                    &blk.open_groups,
                    blk.deadline_depth,
                    &blk.path_entries,
                    &avail,
                    &cur_bufs,
                )?;
                check_edge(
                    *else_pc,
                    &blk.open_groups,
                    blk.deadline_depth,
                    &blk.path_entries,
                    &avail,
                    &cur_bufs,
                )?;
            }
            Term::BranchIfZero {
                zero_pc,
                nonzero_pc,
                ..
            } => {
                check_edge(
                    *zero_pc,
                    &blk.open_groups,
                    blk.deadline_depth,
                    &blk.path_entries,
                    &avail,
                    &cur_bufs,
                )?;
                check_edge(
                    *nonzero_pc,
                    &blk.open_groups,
                    blk.deadline_depth,
                    &blk.path_entries,
                    &avail,
                    &cur_bufs,
                )?;
            }
            Term::LoopInit { depth, body_pc } => {
                if *depth as usize != blk.path_entries.len() {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        "LoopInit depth != path_entries.len()",
                    ));
                }
                let owner = if program.has_plug {
                    let Some(owner) = blk.open_groups.first().copied().or(branch.group) else {
                        return Err(err(Some(bid), Some(pc), "LoopInit has no enclosing step"));
                    };
                    owner
                } else {
                    match branch
                        .blocks
                        .get(*body_pc as usize)
                        .and_then(|b| b.path_entries.last())
                    {
                        Some(&Entry::Pass(g)) if (g as usize) < program.tables.groups.len() => g,
                        _ => {
                            return Err(err(
                                Some(bid),
                                Some(pc),
                                "LoopInit target has invalid path_entries",
                            ));
                        }
                    }
                };
                let mut next_path = blk.path_entries.clone();
                next_path.push(Entry::Pass(owner));
                check_edge(
                    *body_pc,
                    &blk.open_groups,
                    blk.deadline_depth,
                    &next_path,
                    &avail,
                    &cur_bufs,
                )?;
            }
            Term::LoopNext { depth, body_pc } => {
                if (*depth as usize) + 1 != blk.path_entries.len()
                    || !matches!(blk.path_entries[*depth as usize], Entry::Pass(_))
                {
                    return Err(err(Some(bid), Some(pc), "LoopNext depth invalid"));
                }
                check_edge(
                    *body_pc,
                    &blk.open_groups,
                    blk.deadline_depth,
                    &blk.path_entries,
                    &avail,
                    &cur_bufs,
                )?;
            }
            Term::LoopExit { depth, next } => {
                if (*depth as usize) + 1 != blk.path_entries.len()
                    || !matches!(blk.path_entries[*depth as usize], Entry::Pass(_))
                {
                    return Err(err(Some(bid), Some(pc), "LoopExit depth invalid"));
                }
                let popped = &blk.path_entries[..blk.path_entries.len() - 1];
                check_edge(
                    *next,
                    &blk.open_groups,
                    blk.deadline_depth,
                    popped,
                    &avail,
                    &cur_bufs,
                )?;
            }
            Term::LoopExitErr { depth, next_err } => {
                if (*depth as usize) + 1 != blk.path_entries.len()
                    || !matches!(blk.path_entries[*depth as usize], Entry::Pass(_))
                {
                    return Err(err(Some(bid), Some(pc), "LoopExitErr depth invalid"));
                }
                let popped = &blk.path_entries[..blk.path_entries.len() - 1];
                check_err_target(
                    *next_err,
                    &blk.open_groups,
                    blk.deadline_depth,
                    popped,
                    &avail,
                    &cur_bufs,
                )?;
            }
            Term::EachInit {
                depth,
                items_slot,
                count_slot,
                body_pc,
                done_pc,
            } => {
                if *depth as usize != blk.path_entries.len() {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        "EachInit depth != path_entries.len()",
                    ));
                }
                if *items_slot >= branch.num_slots || !avail.contains(items_slot) {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        format!("EachInit items_slot {items_slot} unavailable"),
                    ));
                }
                let owner = if program.has_plug {
                    let Some(owner) = blk.open_groups.first().copied().or(branch.group) else {
                        return Err(err(Some(bid), Some(pc), "EachInit has no enclosing step"));
                    };
                    owner
                } else {
                    match branch
                        .blocks
                        .get(*body_pc as usize)
                        .and_then(|b| b.path_entries.last())
                    {
                        Some(&Entry::Pass(g)) if (g as usize) < program.tables.groups.len() => g,
                        _ => {
                            return Err(err(
                                Some(bid),
                                Some(pc),
                                "EachInit target has invalid path_entries",
                            ));
                        }
                    }
                };
                let has_buf = cur_bufs.iter().any(|&(_, d)| d == *depth);
                if count_slot.is_some() && !has_buf {
                    return Err(err(Some(bid), Some(pc), "EachInit has no buffer at depth"));
                }
                if count_slot.is_none() && has_buf {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        "bufferless EachInit has unexpected active buffer at depth",
                    ));
                }
                let mut next_path = blk.path_entries.clone();
                next_path.push(Entry::Pass(owner));
                check_edge(
                    *body_pc,
                    &blk.open_groups,
                    blk.deadline_depth,
                    &next_path,
                    &avail,
                    &cur_bufs,
                )?;
                let popped_bufs: Vec<_> = cur_bufs
                    .iter()
                    .copied()
                    .filter(|&(_, d)| d != *depth)
                    .collect();
                check_edge(
                    *done_pc,
                    &blk.open_groups,
                    blk.deadline_depth,
                    &blk.path_entries,
                    &avail,
                    &popped_bufs,
                )?;
            }
            Term::EachNext {
                depth,
                items_slot,
                count_slot,
                body_pc,
                done_pc,
            } => {
                if (*depth as usize) + 1 != blk.path_entries.len()
                    || !matches!(blk.path_entries[*depth as usize], Entry::Pass(_))
                {
                    return Err(err(Some(bid), Some(pc), "EachNext depth invalid"));
                }
                if *items_slot >= branch.num_slots || !avail.contains(items_slot) {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        format!("EachNext items_slot {items_slot} unavailable"),
                    ));
                }
                let has_buf = cur_bufs.iter().any(|&(_, d)| d == *depth);
                if count_slot.is_some() && !has_buf {
                    return Err(err(Some(bid), Some(pc), "EachNext has no buffer at depth"));
                }
                if count_slot.is_none() && has_buf {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        "bufferless EachNext has unexpected active buffer at depth",
                    ));
                }
                check_edge(
                    *body_pc,
                    &blk.open_groups,
                    blk.deadline_depth,
                    &blk.path_entries,
                    &avail,
                    &cur_bufs,
                )?;
                let popped_path = &blk.path_entries[..blk.path_entries.len() - 1];
                let popped_bufs: Vec<_> = cur_bufs
                    .iter()
                    .copied()
                    .filter(|&(_, d)| d != *depth)
                    .collect();
                check_edge(
                    *done_pc,
                    &blk.open_groups,
                    blk.deadline_depth,
                    popped_path,
                    &avail,
                    &popped_bufs,
                )?;
            }
            Term::EachExitErr {
                buf,
                depth,
                next_err,
            } => {
                if (*depth as usize) + 1 != blk.path_entries.len()
                    || !matches!(blk.path_entries[*depth as usize], Entry::Pass(_))
                {
                    return Err(err(Some(bid), Some(pc), "EachExitErr depth invalid"));
                }
                let popped_bufs: Vec<_> = match buf {
                    Some(buf) => {
                        if active_bufs.get(buf) != Some(depth) {
                            return Err(err(
                                Some(bid),
                                Some(pc),
                                "EachExitErr buffer not active at depth",
                            ));
                        }
                        cur_bufs
                            .iter()
                            .copied()
                            .filter(|&(b, _)| b != *buf)
                            .collect()
                    }
                    None => {
                        if cur_bufs.iter().any(|&(_, d)| d == *depth) {
                            return Err(err(
                                Some(bid),
                                Some(pc),
                                "bufferless EachExitErr has unexpected active buffer at depth",
                            ));
                        }
                        cur_bufs.clone()
                    }
                };
                let popped_path = &blk.path_entries[..blk.path_entries.len() - 1];
                check_err_target(
                    *next_err,
                    &blk.open_groups,
                    blk.deadline_depth,
                    popped_path,
                    &avail,
                    &popped_bufs,
                )?;
            }
            Term::Effect {
                site, dst, next, ..
            } => {
                if (*site as usize) >= program.tables.sites.len() {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        format!("Effect site {site} out of bounds"),
                    ));
                }
                if *dst >= branch.num_slots {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        format!("Effect dst {dst} >= num_slots"),
                    ));
                }
                let mut next_avail = avail.clone();
                next_avail.insert(*dst);
                check_edge(
                    *next,
                    &blk.open_groups,
                    blk.deadline_depth,
                    &blk.path_entries,
                    &next_avail,
                    &cur_bufs,
                )?;
            }
            Term::EnterGroup {
                group,
                dst,
                body_pc,
                skip_pc,
            } => {
                if (*group as usize) >= program.tables.groups.len() {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        format!("EnterGroup group {group} out of bounds"),
                    ));
                }
                if *dst >= branch.num_slots {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        format!("EnterGroup dst {dst} >= num_slots"),
                    ));
                }
                let mut body_groups = Vec::with_capacity(blk.open_groups.len() + 1);
                body_groups.push(*group);
                body_groups.extend_from_slice(&blk.open_groups);
                check_edge(
                    *body_pc,
                    &body_groups,
                    blk.deadline_depth,
                    &blk.path_entries,
                    &avail,
                    &cur_bufs,
                )?;
                let mut skip_avail = avail.clone();
                skip_avail.insert(*dst);
                check_edge(
                    *skip_pc,
                    &blk.open_groups,
                    blk.deadline_depth,
                    &blk.path_entries,
                    &skip_avail,
                    &cur_bufs,
                )?;
            }
            Term::ExitGroupOk { group, next, .. } => {
                if blk.open_groups.first() != Some(group) {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        format!("ExitGroupOk group {group} does not match open_groups"),
                    ));
                }
                check_edge(
                    *next,
                    &blk.open_groups[1..],
                    blk.deadline_depth,
                    &blk.path_entries,
                    &avail,
                    &cur_bufs,
                )?;
            }
            Term::ExitGroupErr { group, next_err } => {
                if blk.open_groups.first() != Some(group) {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        format!("ExitGroupErr group {group} does not match open_groups"),
                    ));
                }
                check_err_target(
                    *next_err,
                    &blk.open_groups[1..],
                    blk.deadline_depth,
                    &blk.path_entries,
                    &avail,
                    &cur_bufs,
                )?;
            }
            Term::EnterDeadline { body_pc, .. } => {
                check_edge(
                    *body_pc,
                    &blk.open_groups,
                    blk.deadline_depth + 1,
                    &blk.path_entries,
                    &avail,
                    &cur_bufs,
                )?;
            }
            Term::LeaveDeadlineOk { next } => {
                if blk.deadline_depth == 0 {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        "LeaveDeadlineOk at deadline_depth 0",
                    ));
                }
                check_edge(
                    *next,
                    &blk.open_groups,
                    blk.deadline_depth - 1,
                    &blk.path_entries,
                    &avail,
                    &cur_bufs,
                )?;
            }
            Term::LeaveDeadlineErr { next_err } => {
                if blk.deadline_depth == 0 {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        "LeaveDeadlineErr at deadline_depth 0",
                    ));
                }
                check_err_target(
                    *next_err,
                    &blk.open_groups,
                    blk.deadline_depth - 1,
                    &blk.path_entries,
                    &avail,
                    &cur_bufs,
                )?;
            }
            Term::Catch {
                err_slot,
                handler_pc,
            } => {
                if *err_slot >= branch.num_slots {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        format!("Catch err_slot {err_slot} >= num_slots"),
                    ));
                }
                let mut h_avail = avail.clone();
                h_avail.insert(*err_slot);
                check_edge(
                    *handler_pc,
                    &blk.open_groups,
                    blk.deadline_depth,
                    &blk.path_entries,
                    &h_avail,
                    &cur_bufs,
                )?;
            }
            Term::ForkPar {
                step_groups,
                children,
                dst,
                next,
            } => {
                if *dst >= branch.num_slots {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        format!("ForkPar dst {dst} >= num_slots"),
                    ));
                }
                if step_groups.len() != children.len() {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        "ForkPar step_groups.len() != children.len()",
                    ));
                }
                for (&gid, child) in step_groups.iter().zip(children) {
                    if (gid as usize) >= program.tables.groups.len() {
                        return Err(err(
                            Some(bid),
                            Some(pc),
                            format!("ForkPar group {gid} out of bounds"),
                        ));
                    }
                    let cb = program.branches.get(child.branch as usize).ok_or_else(|| {
                        err(
                            Some(bid),
                            Some(pc),
                            format!("ForkPar child branch {} out of bounds", child.branch),
                        )
                    })?;
                    if cb.is_each_item || cb.group != Some(gid) {
                        return Err(err(
                            Some(bid),
                            Some(pc),
                            format!("ForkPar child branch {} metadata mismatch", child.branch),
                        ));
                    }
                    if cb.num_params != child.captures.len() as u32 {
                        return Err(err(
                            Some(bid),
                            Some(pc),
                            format!(
                                "ForkPar child branch {} expects {} params, got {}",
                                child.branch,
                                cb.num_params,
                                child.captures.len()
                            ),
                        ));
                    }
                }
                let mut next_avail = avail.clone();
                next_avail.insert(*dst);
                check_edge(
                    *next,
                    &blk.open_groups,
                    blk.deadline_depth,
                    &blk.path_entries,
                    &next_avail,
                    &cur_bufs,
                )?;
            }
            Term::ForkEach {
                each_group,
                depth,
                branch: child_branch,
                captures,
                has_index,
                dst,
                next,
                ..
            } => {
                if (*each_group as usize) >= program.tables.groups.len() {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        format!("ForkEach group {each_group} out of bounds"),
                    ));
                }
                if *depth as usize != blk.path_entries.len() {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        "ForkEach depth != path_entries.len()",
                    ));
                }
                if *dst >= branch.num_slots {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        format!("ForkEach dst {dst} >= num_slots"),
                    ));
                }
                let cb = program
                    .branches
                    .get(*child_branch as usize)
                    .ok_or_else(|| {
                        err(
                            Some(bid),
                            Some(pc),
                            format!("ForkEach child branch {child_branch} out of bounds"),
                        )
                    })?;
                if !cb.is_each_item || cb.group != Some(*each_group) {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        format!("ForkEach child branch {child_branch} metadata mismatch"),
                    ));
                }
                let expected_params = 1 + u32::from(*has_index) + captures.len() as u32;
                if cb.num_params != expected_params {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        format!(
                            "ForkEach child branch {child_branch} expects {} params, got {expected_params}",
                            cb.num_params
                        ),
                    ));
                }
                let mut next_avail = avail.clone();
                next_avail.insert(*dst);
                check_edge(
                    *next,
                    &blk.open_groups,
                    blk.deadline_depth,
                    &blk.path_entries,
                    &next_avail,
                    &cur_bufs,
                )?;
            }
            Term::Fail { .. } => {}
            Term::Return { .. } => {
                if !blk.open_groups.is_empty()
                    || blk.deadline_depth != 0
                    || !blk.path_entries.is_empty()
                    || !cur_bufs.is_empty()
                {
                    return Err(err(
                        Some(bid),
                        Some(pc),
                        "Return block has non-empty groups, deadlines, path, or active buffers",
                    ));
                }
            }
        }
    }

    // Check BranchMeta states match capturable pcs.
    for (pc_idx, blk) in branch.blocks.iter().enumerate() {
        let pc = pc_idx as StateId;
        let capturable = match blk.term {
            Term::Effect { next, .. } => vec![pc, post_effect_checkpoint_pc(branch, next)],
            Term::ForkPar { .. } | Term::ForkEach { .. } => vec![pc],
            _ => Vec::new(),
        };
        for cpc in capturable {
            let cblk = &branch.blocks[cpc as usize];
            let Some(st) = meta.states.get(&cpc) else {
                return Err(err(
                    Some(bid),
                    Some(cpc),
                    "capturable pc missing from tables.branches.states",
                ));
            };
            if st.open_groups != cblk.open_groups || st.deadline_depth != cblk.deadline_depth {
                return Err(err(
                    Some(bid),
                    Some(cpc),
                    "tables.branches.states metadata mismatch",
                ));
            }
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn verify_edge(
    branch: &CompiledBranch,
    from_pc: StateId,
    target: StateId,
    exp_groups: &[u32],
    exp_dd: u32,
    exp_path: &[Entry],
    avail: &BTreeSet<SlotId>,
    exp_bufs: &[(BufferId, u32)],
) -> Result<(), VerifyError> {
    let bid = branch.id;
    let dst = branch.blocks.get(target as usize).ok_or_else(|| {
        err(
            Some(bid),
            Some(from_pc),
            format!("target pc {target} out of bounds"),
        )
    })?;
    if dst.open_groups != exp_groups {
        return Err(err(
            Some(bid),
            Some(from_pc),
            format!(
                "edge to {target} open_groups mismatch: expected {exp_groups:?}, got {:?}",
                dst.open_groups
            ),
        ));
    }
    if dst.deadline_depth != exp_dd {
        return Err(err(
            Some(bid),
            Some(from_pc),
            format!(
                "edge to {target} deadline_depth mismatch: expected {exp_dd}, got {}",
                dst.deadline_depth
            ),
        ));
    }
    if dst.path_entries != exp_path {
        return Err(err(
            Some(bid),
            Some(from_pc),
            format!(
                "edge to {target} path_entries mismatch: expected {exp_path:?}, got {:?}",
                dst.path_entries
            ),
        ));
    }
    for s in &dst.live_in {
        if !avail.contains(s) {
            return Err(err(
                Some(bid),
                Some(from_pc),
                format!("edge to {target} requires uninitialized slot {s}"),
            ));
        }
    }
    let dst_bufs: Vec<(BufferId, u32)> = dst
        .live_buffers_in
        .iter()
        .map(|b| (b.buf, b.at_depth))
        .collect();
    if dst_bufs != exp_bufs {
        return Err(err(
            Some(bid),
            Some(from_pc),
            format!(
                "edge to {target} live_buffers_in mismatch: expected {exp_bufs:?}, got {dst_bufs:?}"
            ),
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn verify_err_edge(
    branch: &CompiledBranch,
    from_pc: StateId,
    target: Option<StateId>,
    exp_groups: &[u32],
    exp_dd: u32,
    exp_path: &[Entry],
    avail: &BTreeSet<SlotId>,
    exp_bufs: &[BufferLive],
) -> Result<(), VerifyError> {
    let bid = branch.id;
    match target {
        None => {
            if !exp_groups.is_empty() || exp_dd != 0 || !exp_path.is_empty() || !exp_bufs.is_empty()
            {
                return Err(err(
                    Some(bid),
                    Some(from_pc),
                    "err_pc is None with non-empty groups, deadlines, path, or active buffers",
                ));
            }
            Ok(())
        }
        Some(pc) => {
            let bufs: Vec<(BufferId, u32)> = exp_bufs.iter().map(|b| (b.buf, b.at_depth)).collect();
            verify_edge(
                branch, from_pc, pc, exp_groups, exp_dd, exp_path, avail, &bufs,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_lisp::{
        EffectDeclaration, EffectImports, EffectName, EffectSignature, ImportName, parse_workflow,
    };
    use runtara_lisp_forms::lower_workflow;

    fn test_effects() -> EffectDeclarations {
        let mut decls = EffectDeclarations::new();
        for (name, clock) in [("store/get", false), ("runtara.core/now", true)] {
            decls
                .declare(EffectDeclaration {
                    name: EffectName::parse(name).unwrap(),
                    imports: EffectImports {
                        handed: None,
                        call: ImportName::new("effects", name),
                        start: Some(ImportName::new("effects", &format!("{name}!start"))),
                    },
                    signature: EffectSignature::default(),
                    positional: Vec::new(),
                    kind: None,
                    clock,
                    starts_run: None,
                })
                .unwrap();
        }
        decls
    }

    fn lower_src(src: &str) -> CompiledProgram {
        let decls = test_effects();
        let wf = parse_workflow(src).unwrap();
        let g = lower_workflow(&wf, &decls).unwrap();
        lower_to_branches(&g, Some(&decls), true).unwrap()
    }

    #[test]
    fn negative_bad_target_rejected() {
        let mut prog = lower_src(
            "(ns t (:require [store :as store]))
             (defn run [data] (store/get {:id 1}))",
        );
        verify_program(&prog).unwrap();
        prog.branches[0].blocks[0].term = Term::Jump { next: 999 };
        let e = verify_program(&prog).unwrap_err();
        assert!(e.message.contains("out of bounds"), "{e}");
    }

    #[test]
    fn negative_mismatched_open_groups_rejected() {
        let mut prog = lower_src(
            "(ns t (:require [store :as store]))
             (defn run [data] (store/get {:id 1}))",
        );
        prog.branches[0].blocks[1].open_groups.push(0);
        let e = verify_program(&prog).unwrap_err();
        assert!(e.message.contains("open_groups mismatch"), "{e}");
    }

    #[test]
    fn negative_mismatched_deadline_depth_rejected() {
        let mut prog = lower_src(
            "(ns t (:require [runtara.core :as wf] [store :as store]))
             (defn run [data]
               ^{:timeout-ms 100}
               (loop [n 0]
                 (if (< n 1)
                   (let [_ (store/get {:n n})] (recur (inc n)))
                   n)))",
        );
        let enter_dl_pc = prog.branches[0]
            .blocks
            .iter()
            .position(|b| matches!(b.term, Term::EnterDeadline { .. }))
            .unwrap();
        let Term::EnterDeadline { body_pc, .. } = prog.branches[0].blocks[enter_dl_pc].term else {
            unreachable!()
        };
        prog.branches[0].blocks[body_pc as usize].deadline_depth = 0;
        let e = verify_program(&prog).unwrap_err();
        assert!(e.message.contains("deadline_depth mismatch"), "{e}");
    }

    #[test]
    fn negative_mismatched_path_entries_rejected() {
        let mut prog = lower_src(
            "(ns t (:require [store :as store]))
             (defn run [data]
               (loop [n 0]
                 (if (< n 2)
                   (let [_ (store/get {:n n})] (recur (inc n)))
                   n)))",
        );
        let loop_init_pc = prog.branches[0]
            .blocks
            .iter()
            .position(|b| matches!(b.term, Term::LoopInit { .. }))
            .unwrap();
        let Term::LoopInit { body_pc, .. } = prog.branches[0].blocks[loop_init_pc].term else {
            unreachable!()
        };
        prog.branches[0].blocks[body_pc as usize]
            .path_entries
            .clear();
        let e = verify_program(&prog).unwrap_err();
        assert!(e.message.contains("path_entries mismatch"), "{e}");
    }

    #[test]
    fn negative_uninitialized_slot_read_rejected() {
        let mut prog = lower_src(
            "(ns t (:require [store :as store]))
             (defn run [data] (store/get {:id 1}))",
        );
        let fresh = prog.branches[0].num_slots;
        prog.branches[0].num_slots += 1;
        prog.branches[0].slot_names.push(Live::Let(None));
        prog.branches[0].blocks[1].term = Term::Return { val_slot: fresh };
        let e = verify_program(&prog).unwrap_err();
        assert!(e.message.contains("uninitialized slot"), "{e}");
    }

    #[test]
    fn negative_clobbered_err_pc_live_slot_rejected() {
        let mut prog = lower_src(
            "(ns t (:require [store :as store]))
             (defn run [data]
               (let [x 10]
                 (try
                   (fn [] (store/get {:x x}))
                   (fn [e] x))))",
        );
        verify_program(&prog).unwrap();
        // Find a block inside `try` whose `err_pc` has `x` live, and insert an `EvalPure` writing `x`.
        let (target_pc, err_slot) = prog.branches[0]
            .blocks
            .iter()
            .enumerate()
            .find_map(|(i, b)| {
                let epc = b.err_pc?;
                let live_x = prog.branches[0].blocks[epc as usize]
                    .live_in
                    .first()
                    .copied()?;
                is_failable_term(&b.term).then_some((i, live_x))
            })
            .unwrap();
        prog.branches[0].blocks[target_pc]
            .ops
            .push(PureOp::EvalPure {
                dst: err_slot,
                reads: Vec::new(),
                expr: Box::new(GExpr::Lit { value: Value::Null }),
                bound_locals: Vec::new(),
                fail_ids: Vec::new(),
            });
        let e = verify_program(&prog).unwrap_err();
        assert!(e.message.contains("live in err_pc"), "{e}");
    }

    #[test]
    fn negative_return_with_open_group_rejected() {
        let mut prog = lower_src(
            "(ns t (:require [store :as store]))
             (defn run [data] (store/get {:id 1}))",
        );
        let ret_pc = prog.branches[0]
            .blocks
            .iter()
            .position(|b| matches!(b.term, Term::Return { .. }))
            .unwrap();
        prog.branches[0].blocks[ret_pc].open_groups.push(0);
        let e = verify_program(&prog).unwrap_err();
        assert!(
            e.message.contains("open_groups mismatch") || e.message.contains("Return"),
            "{e}"
        );
    }

    #[test]
    fn negative_bind_key_field_temp_live_at_zero_pc_rejected() {
        let decls = test_effects();
        let mut defaults = BTreeMap::new();
        defaults.insert(
            "k".to_string(),
            GExpr::Effect(EffectCall {
                effect: EffectName::parse("store/get").unwrap(),
                input: Box::new(GExpr::map([])),
                options: None,
                span: None,
            }),
        );
        let g = GExpr::Let {
            bindings: vec![GBinding {
                pattern: GPattern::Keys {
                    keys: vec!["a".to_string(), "k".to_string()],
                    defaults,
                    as_name: None,
                },
                value: GExpr::Ref {
                    path: "data".to_string(),
                },
            }],
            body: Box::new(GExpr::Vector {
                items: vec![
                    GExpr::Local {
                        name: "a".to_string(),
                    },
                    GExpr::Local {
                        name: "k".to_string(),
                    },
                ],
            }),
        };
        let mut prog = lower_to_branches(&g, Some(&decls), true).unwrap();
        verify_program(&prog).unwrap();
        let b_pc = prog.branches[0]
            .blocks
            .iter()
            .position(|b| matches!(b.term, Term::BranchIfZero { .. }))
            .unwrap();
        let Term::BranchIfZero { val, zero_pc, .. } = prog.branches[0].blocks[b_pc].term else {
            unreachable!()
        };
        let z_live = &mut prog.branches[0].blocks[zero_pc as usize].live_in;
        z_live.push(val);
        z_live.sort_unstable();
        z_live.dedup();
        let e = verify_program(&prog).unwrap_err();
        assert!(e.message.contains("BindKeyField temp slot"), "{e}");
    }

    #[test]
    fn negative_fork_par_arity_mismatch_rejected() {
        let mut prog = lower_src(
            "(ns t (:require [store :as store]))
             (defn run [data]
               (let [x (:x data)
                     f (future (store/get {:x x}))]
                 @f))",
        );
        verify_program(&prog).unwrap();
        prog.branches[1].num_params += 1;
        let e = verify_program(&prog).unwrap_err();
        assert!(
            e.message.contains("expects") || e.message.contains("entry block"),
            "{e}"
        );
    }

    #[test]
    fn negative_tables_branches_len_mismatch_rejected() {
        let mut prog = lower_src(
            "(ns t (:require [store :as store]))
             (defn run [data] (store/get {:id 1}))",
        );
        prog.tables.branches.pop();
        let e = verify_program(&prog).unwrap_err();
        assert!(e.message.contains("tables.branches.len()"), "{e}");
    }

    #[test]
    fn eval_pure_fail_ids_follow_keys_source_order() {
        let prog = lower_src(
            "(ns t (:require [store :as store]))
             (defn run [data]
               (let [{:keys [z a] :or {z (fail {:k \"z\"}) a (fail {:k \"a\"})}} data]
                 [z a]))",
        );
        verify_program(&prog).unwrap();
        // `node_ids::fail_ids` assigns `"fail-1"` to `"a"` and `"fail-2"` to `"z"` in `BTreeMap`
        // order, while `collect_eval_pure_fails` visits `:keys` defaults in `[z a]` source order
        // matching `PureEmit::bind`.
        let fail_ids: Vec<&str> = prog.tables.fails.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(fail_ids, vec!["fail-2", "fail-1"]);
        let eval_fail_ids = prog.branches[0].blocks[0]
            .ops
            .iter()
            .find_map(|op| match op {
                PureOp::EvalPure { fail_ids, .. } => Some(fail_ids.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(eval_fail_ids, vec![0, 1]);
    }
}

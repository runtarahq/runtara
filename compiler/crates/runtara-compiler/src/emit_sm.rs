// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Stackless `br_table` Wasm emitter for [`CompiledProgram`] / [`CompiledBranch`].
//!
//! Each [`CompiledBranch`] is emitted once as a single Wasm function:
//! `(input, path_ptr, path_base, mode, cap_0..cap_{P-1}) -> i32`.
//!
//! Every live `SlotId` holds an independent handle in the branch's outer handle scope
//! (`branch_scope`), dead non-param slots are released and zeroed along every normal, skip,
//! and error edge, and every [`PureOp::EvalPure`] runs in a short-lived inner scratch scope
//! so long-running loops stay flat in linear memory.

use std::collections::{BTreeSet, HashMap};

use runtara_lisp::{CoreType, EffectDeclarations, EffectName};
use runtara_lisp_forms::GExpr;
use serde_json::Value;
use wasm_encoder::{BlockType, Function, Instruction as I, ValType};

use crate::emit_pure::{
    FALSE, I32, I64, NIL, PureEmit, RUNTARA, Role, TRUE, load, pure_stack_depth, store, store64,
};
use crate::link::{Program, Signature};
use crate::sm::{
    Block, BufferId, CompiledBranch, CompiledProgram, Imported, PureOp, SlotId, StateId, Term,
};

/// Result of emitting a [`CompiledProgram`] into a linker [`Program`].
pub(crate) struct EmittedProgram {
    pub(crate) root_fn: u32,
    pub(crate) path_scratch: u32,
    pub(crate) imported: Vec<Imported>,
}

struct SiteImports {
    call: u32,
    start: Option<u32>,
    handed: Option<u32>,
}

struct SharedEnv {
    has_plug: bool,
    ahead: bool,
    out_scratch: u32,
    stack_scratch: u32,
    branch_fns: Vec<u32>,
    branch_has_startable: Vec<bool>,
    site_imports: Vec<Option<SiteImports>>,
    waits: Option<(u32, u32)>,
}

/// Emit all branches of `compiled` into `program`.
pub(crate) fn emit_program(
    program: &mut Program,
    compiled: &CompiledProgram,
    effects: &EffectDeclarations,
) -> EmittedProgram {
    // 1. Register imports in `compiled.imported` order, omitting any answered by the runtime
    //    module itself.
    let mut call_imports: HashMap<EffectName, u32> = HashMap::new();
    let mut start_imports: HashMap<EffectName, u32> = HashMap::new();
    let mut handed_places: HashMap<EffectName, u32> = HashMap::new();
    let mut wait_import: Option<u32> = None;
    let mut take_import: Option<u32> = None;
    let mut actual_imported: Vec<Imported> = Vec::new();

    let core_val = |ty: &CoreType| match ty {
        CoreType::I32 => ValType::I32,
        CoreType::I64 => ValType::I64,
        CoreType::F32 => ValType::F32,
        CoreType::F64 => ValType::F64,
    };

    for imp in &compiled.imported {
        match imp.role {
            Role::Handed => {
                let eff = &imp.effects[0];
                let declared = effects
                    .get(eff.namespace(), eff.member())
                    .expect("declared effect");
                let handed = declared.imports.handed.as_ref().expect("handed import");
                let sig = Signature {
                    params: handed.params.iter().map(core_val).collect(),
                    results: handed.results.iter().map(core_val).collect(),
                };
                let place = program.handed(&imp.module, &imp.name, sig);
                for e in &imp.effects {
                    handed_places.insert(e.clone(), place);
                }
                actual_imported.push(imp.clone());
            }
            Role::Call => {
                let eff = &imp.effects[0];
                let has_handed = effects
                    .get(eff.namespace(), eff.member())
                    .and_then(|d| d.imports.handed.as_ref())
                    .is_some();
                let mut params = vec![I32, I32, I32, I32, I32, I64, I32];
                if has_handed {
                    params.push(I32);
                }
                let sig = Signature::new(&params, &[I32]);
                let fn_idx = match program.answered(&imp.module, &imp.name, &sig) {
                    Some(ans) => ans,
                    None => {
                        actual_imported.push(imp.clone());
                        program.import(&imp.module, &imp.name, sig)
                    }
                };
                for e in &imp.effects {
                    call_imports.insert(e.clone(), fn_idx);
                }
            }
            Role::Start => {
                let eff = &imp.effects[0];
                let has_handed = effects
                    .get(eff.namespace(), eff.member())
                    .and_then(|d| d.imports.handed.as_ref())
                    .is_some();
                let mut params = vec![I32, I32, I32, I32, I32, I64];
                if has_handed {
                    params.push(I32);
                }
                let sig = Signature::new(&params, &[I32]);
                let fn_idx = match program.answered(&imp.module, &imp.name, &sig) {
                    Some(ans) => ans,
                    None => {
                        actual_imported.push(imp.clone());
                        program.import(&imp.module, &imp.name, sig)
                    }
                };
                for e in &imp.effects {
                    start_imports.insert(e.clone(), fn_idx);
                }
            }
            Role::Wait => {
                let sig = Signature::new(&[I32, I32], &[]);
                let fn_idx = match program.answered(RUNTARA, "wait", &sig) {
                    Some(ans) => ans,
                    None => {
                        actual_imported.push(imp.clone());
                        program.import(RUNTARA, "wait", sig)
                    }
                };
                wait_import = Some(fn_idx);
            }
            Role::Take => {
                let sig = Signature::new(&[I32, I32], &[I32]);
                let fn_idx = match program.answered(RUNTARA, "take", &sig) {
                    Some(ans) => ans,
                    None => {
                        actual_imported.push(imp.clone());
                        program.import(RUNTARA, "take", sig)
                    }
                };
                take_import = Some(fn_idx);
            }
            Role::Plug => {}
        }
    }

    let waits = match (wait_import, take_import) {
        (Some(w), Some(t)) => Some((w, t)),
        _ => None,
    };

    // Map each site index to its call/start/handed import indices.
    let mut site_imports = Vec::with_capacity(compiled.tables.sites.len());
    for site in &compiled.tables.sites {
        if let Some(eff) = EffectName::parse(&site.effect)
            && let Some(&call) = call_imports.get(&eff)
        {
            site_imports.push(Some(SiteImports {
                call,
                start: start_imports.get(&eff).copied(),
                handed: handed_places.get(&eff).copied(),
            }));
        } else {
            site_imports.push(None);
        }
    }

    // Compute transitive `branch_has_startable`.
    let n_branches = compiled.branches.len();
    let mut branch_has_startable = vec![false; n_branches];
    for (bid, branch) in compiled.branches.iter().enumerate() {
        for blk in &branch.blocks {
            if let Term::Effect { site, .. } = blk.term
                && let Some(eff) = EffectName::parse(&compiled.tables.sites[site as usize].effect)
                && effects
                    .get(eff.namespace(), eff.member())
                    .is_some_and(|d| d.imports.start.is_some())
            {
                branch_has_startable[bid] = true;
            }
        }
    }
    loop {
        let mut changed = false;
        for (bid, branch) in compiled.branches.iter().enumerate() {
            if branch_has_startable[bid] {
                continue;
            }
            let hits = branch.blocks.iter().any(|blk| match &blk.term {
                Term::ForkPar { children, .. } => children
                    .iter()
                    .any(|c| branch_has_startable[c.branch as usize]),
                Term::ForkEach { branch: cb, .. } => branch_has_startable[*cb as usize],
                _ => false,
            });
            if hits {
                branch_has_startable[bid] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // Compute conservative `max_stack` and allocate scratch memory.
    let mut max_stack: u32 = 1;
    for branch in &compiled.branches {
        for blk in &branch.blocks {
            for op in &blk.ops {
                match op {
                    PureOp::EvalPure { expr, .. } => {
                        max_stack = max_stack.max(pure_stack_depth(expr, 0));
                    }
                    PureOp::BuildParMap { entries, .. } => {
                        max_stack = max_stack.max(2 * entries.len() as u32);
                    }
                    _ => {}
                }
            }
            match &blk.term {
                Term::ForkPar { children, .. } => {
                    max_stack = max_stack.max(2 * children.len() as u32);
                }
                Term::Fail { .. } => {
                    max_stack = max_stack.max(1);
                }
                _ => {}
            }
        }
    }
    let out_scratch = program.scratch(8);
    let stack_scratch = program.scratch(max_stack.max(1) * 4);
    let path_scratch = program.scratch(compiled.max_path_depth.max(1) * 4);

    // Pre-declare all branch Wasm functions so parent branches can call child branches.
    let mut branch_fns = Vec::with_capacity(n_branches);
    for branch in &compiled.branches {
        let params = vec![I32; 4 + branch.num_params as usize];
        branch_fns.push(program.declare(Signature::new(&params, &[I32])));
    }

    let env = SharedEnv {
        has_plug: compiled.has_plug,
        ahead: compiled.ahead,
        out_scratch,
        stack_scratch,
        branch_fns,
        branch_has_startable,
        site_imports,
        waits,
    };

    // Emit each branch once.
    for (bid, branch) in compiled.branches.iter().enumerate() {
        let fn_idx = env.branch_fns[bid];
        let func = emit_branch(program, &env, compiled, branch);
        program.define(fn_idx, func, None);
    }

    EmittedProgram {
        root_fn: env.branch_fns[0],
        path_scratch,
        imported: actual_imported,
    }
}

const INPUT: u32 = 0;
const PATH_PTR: u32 = 1;
const PATH_BASE: u32 = 2;
const MODE: u32 = 3;
const FIRST_SLOT_LOCAL: u32 = 4;

struct BranchEmit<'a> {
    program: &'a mut Program,
    env: &'a SharedEnv,
    compiled: &'a CompiledProgram,
    branch: &'a CompiledBranch,
    code: Vec<I<'static>>,
    nesting: u32,
    pc_local: u32,
    tested_local: u32,
    branch_scope_local: u32,
    checkpoint_pending_local: u32,
    pass_locals: Vec<u32>,
    buf_locals: Vec<u32>,
    each_at_locals: Vec<u32>,
    next_local: u32,
    free_locals: Vec<u32>,
    current_live: BTreeSet<SlotId>,
}

impl<'a> BranchEmit<'a> {
    fn slot_local(&self, s: SlotId) -> u32 {
        FIRST_SLOT_LOCAL + s
    }

    fn op(&mut self, instruction: I<'static>) {
        match instruction {
            I::Block(_) | I::Loop(_) | I::If(_) => self.nesting += 1,
            I::End => self.nesting -= 1,
            _ => {}
        }
        self.code.push(instruction);
    }

    fn ops<const N: usize>(&mut self, instructions: [I<'static>; N]) {
        for instruction in instructions {
            self.op(instruction);
        }
    }

    fn rt(&mut self, export: &str) {
        let function = self.program.runtime(export);
        self.op(I::Call(function));
    }

    fn branch_enter_rt(&self) -> &'static str {
        if self.env.has_plug {
            "rt_branch_enter"
        } else {
            "rt_wave_enter"
        }
    }

    fn branch_capture_end_rt(&self) -> &'static str {
        if self.env.has_plug {
            "rt_branch_capture_end"
        } else {
            "rt_wave_capture_end"
        }
    }

    fn branch_end_rt(&self) -> &'static str {
        if self.env.has_plug {
            "rt_branch_end"
        } else {
            "rt_wave_end"
        }
    }

    fn branch_leave_rt(&self) -> &'static str {
        if self.env.has_plug {
            "rt_branch_leave"
        } else {
            "rt_wave_leave"
        }
    }

    fn ahead_clear_rt(&self) -> &'static str {
        if self.env.has_plug {
            "rt_ahead_clear"
        } else {
            "rt_wave_ahead_clear"
        }
    }

    fn text(&mut self, text: &str) {
        let address = self.program.constant(text.as_bytes());
        self.ops([I::I32Const(address as i32), I::I32Const(text.len() as i32)]);
    }

    fn temp_local(&mut self) -> u32 {
        self.free_locals.pop().unwrap_or_else(|| {
            self.next_local += 1;
            self.next_local - 1
        })
    }

    fn free_temp(&mut self, locals: &[u32]) {
        self.free_locals.extend_from_slice(locals);
    }

    /// Release and zero a non-param slot (`rt_release(0)` is a no-op).
    fn release_and_zero_slot(&mut self, s: SlotId) {
        if s < self.branch.num_params {
            return;
        }
        let loc = self.slot_local(s);
        self.op(I::LocalGet(loc));
        self.rt("rt_release");
        self.ops([I::I32Const(0), I::LocalSet(loc)]);
    }

    /// Store the handle currently in `tested_local` into `dst` (releasing any prior handle if
    /// `dst` is a live non-param slot).
    fn store_tested_into_slot(&mut self, dst: SlotId) {
        let loc = self.slot_local(dst);
        let was_live = !self.current_live.insert(dst);
        if dst >= self.branch.num_params && was_live {
            self.op(I::LocalGet(loc));
            self.rt("rt_release");
        }
        self.ops([I::LocalGet(self.tested_local), I::LocalSet(loc)]);
    }

    /// Release and zero every non-param slot in `from_slots \ blocks[target].live_in`.
    fn release_dead_on_edge(&mut self, from_slots: &[SlotId], target: StateId) {
        let target_live = &self.branch.blocks[target as usize].live_in;
        let mut to_release: BTreeSet<SlotId> = BTreeSet::new();
        for &s in from_slots {
            if s >= self.branch.num_params && !target_live.contains(&s) {
                to_release.insert(s);
            }
        }
        for s in to_release {
            self.release_and_zero_slot(s);
        }
    }

    /// Leave `branch_scope` keeping `val_local` and return `val_local`.
    fn return_keeping(&mut self, val_local: u32) {
        self.ops([
            I::I32Const(self.env.stack_scratch as i32),
            I::LocalGet(val_local),
            store(0),
            I::I32Const(self.env.stack_scratch as i32),
            I::I32Const(1),
        ]);
        self.rt("rt_scope_leave");
        self.ops([I::Drop, I::LocalGet(val_local), I::Return]);
    }

    /// Unwind `branch_scope` completely (releasing all handles in it) and return `0`.
    fn unwind_branch_and_return_zero(&mut self) {
        self.ops([
            I::LocalGet(self.branch_scope_local),
            I::I32Const(1),
            I::I32Sub,
        ]);
        self.rt("rt_scope_unwind");
        self.ops([I::I32Const(0), I::Return]);
    }

    /// Emit `path_ptr, path_base + branch_depth` onto the Wasm stack.
    fn push_path(&mut self, branch_depth: u32) {
        self.ops([I::LocalGet(PATH_PTR), I::LocalGet(PATH_BASE)]);
        if branch_depth > 0 {
            self.ops([I::I32Const(branch_depth as i32), I::I32Add]);
        }
    }

    /// Write `val` (pushed on stack? No, given as instruction or local) to `path_ptr[(path_base + depth) * 4]`.
    fn store_path_entry_const(&mut self, depth: u32, val: i32) {
        self.ops([I::LocalGet(PATH_PTR), I::LocalGet(PATH_BASE)]);
        if depth > 0 {
            self.ops([I::I32Const(depth as i32), I::I32Add]);
        }
        self.ops([
            I::I32Const(4),
            I::I32Mul,
            I::I32Add,
            I::I32Const(val),
            store(0),
        ]);
    }

    fn store_path_entry_local(&mut self, depth: u32, val_local: u32) {
        self.ops([I::LocalGet(PATH_PTR), I::LocalGet(PATH_BASE)]);
        if depth > 0 {
            self.ops([I::I32Const(depth as i32), I::I32Add]);
        }
        self.ops([
            I::I32Const(4),
            I::I32Mul,
            I::I32Add,
            I::LocalGet(val_local),
            store(0),
        ]);
    }

    /// Emit branch unwind on uncaught error (`err_pc == None`).
    fn defer_error_rt(&self) -> &'static str {
        if self.env.has_plug {
            "rt_defer_error"
        } else {
            "rt_wave_defer_error"
        }
    }

    fn emit_err_unwind_out(&mut self) {
        if self.branch.defer_error {
            self.op(I::LocalGet(self.branch_scope_local));
            self.rt("rt_scope_unwind");
            self.rt(self.defer_error_rt());
            self.ops([
                I::LocalTee(self.tested_local),
                I::I32Eqz,
                I::If(BlockType::Empty),
            ]);
            if self.env.has_plug || self.env.ahead {
                self.op(I::LocalGet(MODE));
                self.rt(self.branch_leave_rt());
            }
            self.unwind_branch_and_return_zero();
            self.op(I::End);
            if self.env.has_plug || self.env.ahead {
                self.ops([
                    I::I32Const(self.branch.id as i32),
                    I::LocalGet(PATH_PTR),
                    I::LocalGet(PATH_BASE),
                    I::LocalGet(self.tested_local),
                    I::LocalGet(MODE),
                ]);
                self.rt(self.branch_end_rt());
            }
            self.return_keeping(self.tested_local);
        } else {
            if self.env.has_plug || self.env.ahead {
                self.op(I::LocalGet(MODE));
                self.rt(self.branch_leave_rt());
            }
            self.unwind_branch_and_return_zero();
        }
    }

    /// Emit capture sequence for block `pc` (in `blk`) and exit branch returning `0` (unless
    /// `checkpoint_only` is true, in which case we keep running without leaving!).
    fn emit_capture_at(&mut self, pc: StateId, blk: &Block, mode_override: Option<i32>) {
        for &s in &blk.live_in {
            if s >= self.branch.num_params {
                self.op(I::LocalGet(self.slot_local(s)));
                self.rt("rt_branch_capture_slot");
            }
        }
        for bl in &blk.live_buffers_in {
            let b = bl.buf as usize;
            self.ops([
                I::LocalGet(self.buf_locals[b]),
                I::LocalGet(self.each_at_locals[b]),
            ]);
            self.rt("rt_branch_capture_items");
        }
        self.ops([I::I32Const(self.branch.id as i32), I::I32Const(pc as i32)]);
        let local_depth = blk.path_entries.len() as u32;
        self.push_path(local_depth);
        self.ops([
            I::I32Const(local_depth as i32),
            I::I32Const(blk.deadline_depth as i32),
        ]);
        match mode_override {
            Some(m) => self.op(I::I32Const(m)),
            None => self.op(I::LocalGet(MODE)),
        }
        self.rt(self.branch_capture_end_rt());
    }

    /// Free any active manual sequential-`Each` buffers held in `blk.live_buffers_in` before
    /// suspending out of the branch.
    fn free_live_buffers_on_suspend(&mut self, blk: &Block) {
        for bl in &blk.live_buffers_in {
            let b = bl.buf as usize;
            self.ops([
                I::LocalGet(self.buf_locals[b]),
                I::If(BlockType::Empty),
                I::LocalGet(self.buf_locals[b]),
                I::LocalGet(self.slot_local(bl.items_slot)),
            ]);
            self.rt("rt_len");
            self.ops([I::I32Const(4), I::I32Mul, I::I32Const(0)]);
            self.rt("rt_buffer_free");
            self.ops([
                I::I32Const(0),
                I::LocalSet(self.buf_locals[b]),
                I::I32Const(0),
                I::LocalSet(self.each_at_locals[b]),
                I::End,
            ]);
        }
    }

    fn emit_prologue(&mut self) {
        self.rt("rt_scope_enter");
        self.rt("rt_scope_depth");
        self.op(I::LocalSet(self.branch_scope_local));

        if !(self.env.has_plug || self.env.ahead) {
            self.ops([I::I32Const(0), I::LocalSet(self.pc_local)]);
            return;
        }

        self.ops([
            I::I32Const(self.branch.id as i32),
            I::LocalGet(PATH_PTR),
            I::LocalGet(PATH_BASE),
            I::LocalGet(MODE),
        ]);
        self.rt(self.branch_enter_rt());
        if !self.env.has_plug && self.branch.id == 0 {
            self.ops([I::Drop, I::I32Const(0), I::LocalSet(self.pc_local)]);
            return;
        }
        if self.branch.id > 0 {
            self.ops([
                I::LocalTee(self.tested_local),
                I::I32Const(-2),
                I::I32Eq,
                I::If(BlockType::Empty),
            ]);
            self.rt("rt_branch_ended_value");
            self.ops([
                I::LocalTee(self.tested_local),
                I::I32Eqz,
                I::If(BlockType::Empty),
            ]);
            self.unwind_branch_and_return_zero();
            self.op(I::End);
            self.return_keeping(self.tested_local);
            self.op(I::End);
        } else {
            self.op(I::LocalSet(self.tested_local));
        }

        let states = &self.compiled.tables.branches[self.branch.id as usize].states;
        let capturable_pcs: Vec<u32> = states.keys().copied().collect();
        if capturable_pcs.is_empty() {
            self.ops([I::I32Const(0), I::LocalSet(self.pc_local)]);
            return;
        }

        self.ops([
            I::LocalGet(self.tested_local),
            I::I32Const(0),
            I::I32GeS,
            I::If(BlockType::Empty),
        ]);
        let c = capturable_pcs.len();
        let expected_dd_loc = self.temp_local();
        self.op(I::Block(BlockType::Empty)); // $restore_done
        let done_nesting = self.nesting;
        self.op(I::Block(BlockType::Empty)); // $restore_abort
        let abort_nesting = self.nesting;
        self.op(I::Block(BlockType::Empty)); // $restore_finish
        let finish_nesting = self.nesting;

        if c == 1 {
            let cpc = capturable_pcs[0];
            self.ops([
                I::LocalGet(self.tested_local),
                I::I32Const(cpc as i32),
                I::I32Ne,
                I::If(BlockType::Empty),
                I::Unreachable,
                I::End,
            ]);
        } else {
            self.op(I::Block(BlockType::Empty)); // $restore_invalid
            // Open nested blocks $c_{C-1} .. $c_0.
            for _ in 0..c {
                self.op(I::Block(BlockType::Empty));
            }
            let mut table_targets = Vec::with_capacity(self.branch.blocks.len());
            let mut pc_to_cap_idx = HashMap::new();
            for (idx, &cpc) in capturable_pcs.iter().enumerate() {
                pc_to_cap_idx.insert(cpc, idx as u32);
            }
            for pc in 0..self.branch.blocks.len() as u32 {
                if let Some(&idx) = pc_to_cap_idx.get(&pc) {
                    table_targets.push(idx);
                } else {
                    // Jump past all `$c_0..$c_{C-1}` to `$restore_invalid`.
                    table_targets.push(c as u32);
                }
            }
            self.op(I::LocalGet(self.tested_local));
            self.op(I::BrTable(table_targets.into(), c as u32));
        }

        // Emit restore body for each capturable pc in ascending order.
        for &cpc in &capturable_pcs {
            if c > 1 {
                self.op(I::End); // close $c_idx
            }
            let blk = &self.branch.blocks[cpc as usize];
            for &s in &blk.live_in {
                if s >= self.branch.num_params {
                    let loc = self.slot_local(s);
                    self.rt("rt_branch_restore_slot");
                    self.ops([I::LocalTee(loc), I::I32Eqz]);
                    self.op(I::BrIf(self.nesting - abort_nesting));
                }
            }
            for bl in &blk.live_buffers_in {
                let b = bl.buf as usize;
                let count_loc = self.temp_local();
                self.op(I::LocalGet(self.slot_local(bl.items_slot)));
                self.rt("rt_len");
                self.ops([I::LocalTee(count_loc), I::I32Const(4), I::I32Mul]);
                self.rt("rt_buffer_alloc");
                self.ops([I::LocalTee(self.buf_locals[b]), I::LocalGet(count_loc)]);
                self.rt("rt_branch_restore_items");
                self.ops([
                    I::LocalTee(self.each_at_locals[b]),
                    I::I32Const(-1),
                    I::I32Eq,
                ]);
                self.op(I::BrIf(self.nesting - abort_nesting));
                self.free_temp(&[count_loc]);
            }
            for d in 0..blk.path_entries.len() as u32 {
                let p_loc = self.pass_locals[d as usize];
                self.op(I::I32Const(d as i32));
                self.rt("rt_branch_restore_pass");
                self.op(I::LocalSet(p_loc));
                self.store_path_entry_local(d, p_loc);
            }
            self.ops([
                I::I32Const(blk.deadline_depth as i32),
                I::LocalSet(expected_dd_loc),
                I::I32Const(cpc as i32),
                I::LocalSet(self.pc_local),
            ]);
            if c > 1 {
                self.op(I::Br(self.nesting - finish_nesting));
            }
        }

        if c > 1 {
            // $restore_invalid:
            self.op(I::End);
            self.op(I::Unreachable);
        }

        // $restore_finish:
        self.op(I::End);
        debug_assert_eq!(self.nesting, finish_nesting - 1);
        self.op(I::LocalGet(expected_dd_loc));
        self.rt("rt_branch_restore_deadlines");
        self.op(I::I32Eqz);
        self.op(I::BrIf(self.nesting - abort_nesting));
        self.rt("rt_branch_restore_done");
        self.op(I::I32Eqz);
        self.op(I::BrIf(self.nesting - abort_nesting));
        self.op(I::Br(self.nesting - done_nesting));
        self.free_temp(&[expected_dd_loc]);

        // $restore_abort:
        self.op(I::End);
        debug_assert_eq!(self.nesting, abort_nesting - 1);
        for b in 0..self.branch.num_buffers as usize {
            // Find items_slot for this buffer if needed, or free with 0 bytes? Wait: `rt_buffer_free`
            // releases `handles_written` handles (`0..each_at_locals[b]`) and deallocates `byte_len`.
            // Actually `rt_scope_unwind` below releases all handles in `branch_scope`, so passing
            // `each_at_locals[b]` handles if we have `byte_len` (Wait: `rt_free` needs exact layout!).
            // Let's look up `items_slot` for each buffer id across the branch!
            if let Some(items_slot) = find_buffer_items_slot(self.branch, b as BufferId) {
                self.ops([
                    I::LocalGet(self.buf_locals[b]),
                    I::If(BlockType::Empty),
                    I::LocalGet(self.buf_locals[b]),
                    I::LocalGet(self.slot_local(items_slot)),
                ]);
                self.rt("rt_len");
                self.ops([I::I32Const(4), I::I32Mul, I::I32Const(0)]);
                self.rt("rt_buffer_free");
                self.op(I::End);
            }
        }
        self.op(I::LocalGet(MODE));
        self.rt(self.branch_leave_rt());
        self.unwind_branch_and_return_zero();

        // $restore_done:
        self.op(I::End);
        debug_assert_eq!(self.nesting, done_nesting - 1);
        self.op(I::Else);
        self.ops([I::I32Const(0), I::LocalSet(self.pc_local)]);
        self.op(I::End);
    }

    fn emit_blocks(&mut self) {
        let n = self.branch.blocks.len();
        self.op(I::Block(BlockType::Empty)); // $branch_err_out
        let err_out_nesting = self.nesting;
        self.op(I::Loop(BlockType::Empty)); // $dispatch
        let dispatch_nesting = self.nesting;

        for _ in 0..n {
            self.op(I::Block(BlockType::Empty));
        }
        let targets: Vec<u32> = (0..n as u32).collect();
        self.op(I::LocalGet(self.pc_local));
        self.op(I::BrTable(targets.into(), 0));

        for pc in 0..n as u32 {
            self.op(I::End); // close $b_pc
            let blk = &self.branch.blocks[pc as usize];
            self.emit_block(pc, blk, dispatch_nesting, err_out_nesting);
            self.op(I::Br(self.nesting - dispatch_nesting));
        }

        self.op(I::End); // close $dispatch
        self.op(I::Unreachable);
        self.op(I::End); // close $branch_err_out
        debug_assert_eq!(self.nesting, err_out_nesting - 1);
        self.emit_err_unwind_out();
    }

    fn eval_pure_infallible_simple(expr: &GExpr) -> bool {
        match expr {
            GExpr::Lit { value } => match value {
                Value::Null | Value::Bool(_) | Value::String(_) => true,
                Value::Number(n) => n.as_i64().is_some() || (n.as_f64().is_some() && !n.is_u64()),
                _ => false,
            },
            GExpr::Kw { .. } => true,
            GExpr::Ref { path } => !path.contains('.'),
            _ => false,
        }
    }

    fn block_needs_err_handle(&self, blk: &Block) -> bool {
        blk.ops.iter().any(|op| match op {
            PureOp::EvalPure { expr, .. } => !Self::eval_pure_infallible_simple(expr),
            PureOp::Assign { .. }
            | PureOp::DestructureVectorCheck { .. }
            | PureOp::SeqItems { .. } => true,
            _ => false,
        }) || matches!(
            blk.term,
            Term::Effect { .. }
                | Term::EnterDeadline { .. }
                | Term::Catch { .. }
                | Term::ForkPar { .. }
                | Term::ForkEach { .. }
                | Term::Fail { .. }
        ) || (self.env.has_plug && matches!(blk.term, Term::EnterGroup { .. }))
    }

    fn emit_block(
        &mut self,
        pc: StateId,
        blk: &Block,
        dispatch_nesting: u32,
        err_out_nesting: u32,
    ) {
        self.current_live.clear();
        self.current_live.extend(blk.live_in.iter().copied());
        let ops_written: Vec<SlotId> = blk.ops.iter().flat_map(op_written_slots).collect();
        let mut live_and_ops_written: Vec<SlotId> =
            Vec::with_capacity(blk.live_in.len() + ops_written.len());
        live_and_ops_written.extend_from_slice(&blk.live_in);
        live_and_ops_written.extend_from_slice(&ops_written);

        if !self.block_needs_err_handle(blk) || blk.err_pc.is_none() {
            let err_target = if self.block_needs_err_handle(blk) {
                err_out_nesting
            } else {
                0
            };
            for op in &blk.ops {
                self.emit_pure_op(op, blk, err_target);
            }
            self.emit_term(
                pc,
                blk,
                &live_and_ops_written,
                dispatch_nesting,
                err_target,
                err_out_nesting,
            );
            return;
        }

        // Wrap the block body in `$err_handle` so any failable op or term jumps cleanly to error
        // unwinding.
        self.op(I::Block(BlockType::Empty)); // $block_done
        let block_done_nesting = self.nesting;
        self.op(I::Block(BlockType::Empty)); // $err_handle
        let err_nesting = self.nesting;

        for op in &blk.ops {
            self.emit_pure_op(op, blk, err_nesting);
        }

        self.emit_term(
            pc,
            blk,
            &live_and_ops_written,
            dispatch_nesting,
            err_nesting,
            err_out_nesting,
        );

        self.op(I::Br(self.nesting - block_done_nesting));
        self.op(I::End); // $err_handle
        debug_assert_eq!(self.nesting, err_nesting - 1);

        // Error exit path for this block (only reachable if a failable op or term jumped to
        // `$err_handle`).
        let epc = blk.err_pc.expect("checked Some above");
        self.release_dead_on_edge(&live_and_ops_written, epc);
        self.ops([I::I32Const(epc as i32), I::LocalSet(self.pc_local)]);
        self.op(I::Br(self.nesting - dispatch_nesting));
        self.op(I::End); // $block_done
    }

    fn emit_pure_op(&mut self, op: &PureOp, blk: &Block, err_nesting: u32) {
        match op {
            PureOp::EvalPure {
                dst,
                reads: _,
                expr,
                bound_locals,
                fail_ids,
            } => {
                match &**expr {
                    GExpr::Lit { value: Value::Null } => {
                        self.op(I::I32Const(NIL));
                        self.op(I::LocalSet(self.tested_local));
                        self.store_tested_into_slot(*dst);
                        return;
                    }
                    GExpr::Lit {
                        value: Value::Bool(b),
                    } => {
                        self.op(I::I32Const(if *b { TRUE } else { FALSE }));
                        self.op(I::LocalSet(self.tested_local));
                        self.store_tested_into_slot(*dst);
                        return;
                    }
                    GExpr::Lit {
                        value: Value::Number(n),
                    } if n.as_i64().is_some() => {
                        let i = n.as_i64().unwrap();
                        self.op(I::I64Const(i));
                        self.rt("rt_long");
                        self.op(I::LocalSet(self.tested_local));
                        self.store_tested_into_slot(*dst);
                        return;
                    }
                    GExpr::Lit {
                        value: Value::Number(n),
                    } if n.as_f64().is_some() && !n.is_u64() => {
                        let f = n.as_f64().unwrap();
                        self.op(I::F64Const(f.into()));
                        self.rt("rt_double");
                        self.op(I::LocalSet(self.tested_local));
                        self.store_tested_into_slot(*dst);
                        return;
                    }
                    GExpr::Lit {
                        value: Value::String(s),
                    }
                    | GExpr::Kw { name: s } => {
                        self.text(s);
                        self.rt("rt_str");
                        self.op(I::LocalSet(self.tested_local));
                        self.store_tested_into_slot(*dst);
                        return;
                    }
                    GExpr::Ref { path } if !path.contains('.') => {
                        self.op(I::LocalGet(INPUT));
                        self.text(path);
                        self.op(I::I32Const(NIL));
                        self.rt("rt_field");
                        self.op(I::LocalSet(self.tested_local));
                        self.store_tested_into_slot(*dst);
                        return;
                    }
                    GExpr::Local { name } => {
                        if let Some((_, src_slot)) =
                            bound_locals.iter().rev().find(|(bound, _)| bound == name)
                        {
                            self.op(I::LocalGet(self.slot_local(*src_slot)));
                            self.rt("rt_dup");
                            self.ops([I::LocalTee(self.tested_local), I::I32Eqz]);
                            self.op(I::BrIf(self.nesting - err_nesting));
                            self.store_tested_into_slot(*dst);
                        } else {
                            self.op(I::I32Const(NIL));
                            self.op(I::LocalSet(self.tested_local));
                            self.store_tested_into_slot(*dst);
                        }
                        return;
                    }
                    _ => {}
                }

                let bound: Vec<(String, u32)> = bound_locals
                    .iter()
                    .map(|(name, s)| (name.clone(), self.slot_local(*s)))
                    .collect();

                self.rt("rt_scope_enter");
                self.op(I::Block(BlockType::Empty)); // $eval_ok
                let eval_ok_nesting = self.nesting;
                self.op(I::Block(BlockType::Empty)); // $eval_err
                let eval_err_nesting = self.nesting;

                let code = std::mem::take(&mut self.code);
                let free = std::mem::take(&mut self.free_locals);
                let mut pe = PureEmit::for_block(
                    self.program,
                    code,
                    INPUT,
                    self.env.stack_scratch,
                    PATH_PTR,
                    PATH_BASE,
                    blk.path_entries.len() as u32,
                    self.tested_local,
                    self.next_local,
                    free,
                    self.nesting,
                    eval_err_nesting,
                    self.env.has_plug,
                    bound,
                    fail_ids.clone(),
                );
                pe.expr(expr, 0);
                let (code, next_local, free, _deepest) = pe.finish_inline();
                self.code = code;
                self.next_local = next_local;
                self.free_locals = free;

                self.op(I::LocalSet(self.tested_local));
                self.ops([I::I32Const(0), I::LocalGet(self.tested_local)]);
                self.rt("rt_scope_leave_replace");
                self.op(I::LocalSet(self.tested_local));
                self.store_tested_into_slot(*dst);
                self.op(I::Br(self.nesting - eval_ok_nesting));

                self.op(I::End); // $eval_err
                debug_assert_eq!(self.nesting, eval_err_nesting - 1);
                self.op(I::LocalGet(self.branch_scope_local));
                self.rt("rt_scope_unwind");
                self.op(I::Br(self.nesting - err_nesting));

                self.op(I::End); // $eval_ok
            }
            PureOp::Assign { dst, src } => {
                self.op(I::LocalGet(self.slot_local(*src)));
                self.rt("rt_dup");
                self.ops([I::LocalTee(self.tested_local), I::I32Eqz]);
                self.op(I::BrIf(self.nesting - err_nesting));
                self.store_tested_into_slot(*dst);
            }
            PureOp::BindKeyField { src, key, dst } => {
                self.op(I::LocalGet(self.slot_local(*src)));
                self.text(key);
                self.op(I::I32Const(0));
                self.rt("rt_field");
                self.op(I::LocalSet(self.tested_local));
                self.store_tested_into_slot(*dst);
            }
            PureOp::DestructureVectorCheck { src } => {
                self.op(I::LocalGet(self.slot_local(*src)));
                self.rt("rt_positional");
                self.op(I::I32Eqz);
                self.op(I::BrIf(self.nesting - err_nesting));
            }
            PureOp::VectorItem { src, index, dst } => {
                self.ops([
                    I::LocalGet(self.slot_local(*src)),
                    I::I32Const(*index as i32),
                ]);
                self.rt("rt_item");
                self.op(I::LocalSet(self.tested_local));
                self.store_tested_into_slot(*dst);
            }
            PureOp::VectorTail { src, from, dst } => {
                self.ops([
                    I::LocalGet(self.slot_local(*src)),
                    I::I32Const(*from as i32),
                ]);
                self.rt("rt_tail");
                self.op(I::LocalSet(self.tested_local));
                self.store_tested_into_slot(*dst);
            }
            PureOp::SeqItems { src, dst } => {
                self.op(I::LocalGet(self.slot_local(*src)));
                self.rt("rt_seq_items");
                self.ops([I::LocalTee(self.tested_local), I::I32Eqz]);
                self.op(I::BrIf(self.nesting - err_nesting));
                self.store_tested_into_slot(*dst);
            }
            PureOp::InitEachBuffer {
                buf,
                items_slot,
                count_dst,
            } => {
                let b = *buf as usize;
                let count_loc = self.temp_local();
                self.op(I::LocalGet(self.slot_local(*items_slot)));
                self.rt("rt_len");
                self.ops([I::LocalTee(count_loc), I::I32Const(4), I::I32Mul]);
                self.rt("rt_buffer_alloc");
                self.ops([
                    I::LocalSet(self.buf_locals[b]),
                    I::I32Const(0),
                    I::LocalSet(self.each_at_locals[b]),
                    I::LocalGet(count_loc),
                    I::I64ExtendI32U,
                ]);
                self.rt("rt_long");
                self.op(I::LocalSet(self.tested_local));
                self.store_tested_into_slot(*count_dst);
                self.free_temp(&[count_loc]);
            }
            PureOp::EachBindItem {
                items_slot,
                depth,
                item_dst,
                index_dst,
            } => {
                let p_loc = self.pass_locals[*depth as usize];
                self.ops([
                    I::LocalGet(self.slot_local(*items_slot)),
                    I::LocalGet(p_loc),
                ]);
                self.rt("rt_item");
                self.op(I::LocalSet(self.tested_local));
                self.store_tested_into_slot(*item_dst);
                if let Some(idx_dst) = index_dst {
                    self.ops([I::LocalGet(p_loc), I::I64ExtendI32U]);
                    self.rt("rt_long");
                    self.op(I::LocalSet(self.tested_local));
                    self.store_tested_into_slot(*idx_dst);
                }
            }
            PureOp::EachStoreResult {
                buf,
                depth,
                val_slot,
            } => {
                let b = *buf as usize;
                let p_loc = self.pass_locals[*depth as usize];
                self.op(I::LocalGet(self.slot_local(*val_slot)));
                self.rt("rt_dup");
                self.op(I::LocalSet(self.tested_local));
                self.ops([
                    I::LocalGet(self.buf_locals[b]),
                    I::LocalGet(p_loc),
                    I::I32Const(4),
                    I::I32Mul,
                    I::I32Add,
                    I::LocalGet(self.tested_local),
                    store(0),
                    I::LocalGet(p_loc),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(self.each_at_locals[b]),
                ]);
            }
            PureOp::EachFinish {
                buf,
                count_slot: _,
                dst,
            } => {
                let b = *buf as usize;
                self.ops([
                    I::LocalGet(self.buf_locals[b]),
                    I::LocalGet(self.each_at_locals[b]),
                ]);
                self.rt("rt_vector");
                self.op(I::LocalSet(self.tested_local));
                self.ops([
                    I::LocalGet(self.buf_locals[b]),
                    I::LocalGet(self.each_at_locals[b]),
                    I::I32Const(4),
                    I::I32Mul,
                    I::LocalGet(self.each_at_locals[b]),
                ]);
                self.rt("rt_buffer_free");
                self.ops([
                    I::I32Const(0),
                    I::LocalSet(self.buf_locals[b]),
                    I::I32Const(0),
                    I::LocalSet(self.each_at_locals[b]),
                ]);
                self.store_tested_into_slot(*dst);
            }
            PureOp::BuildParMap { entries, dst } => {
                self.rt("rt_scope_enter");
                for (k, (name, slot)) in entries.iter().enumerate() {
                    self.op(I::I32Const(self.env.stack_scratch as i32));
                    self.text(name);
                    self.rt("rt_str");
                    self.op(store((2 * k as u32) * 4));
                    self.ops([
                        I::I32Const(self.env.stack_scratch as i32),
                        I::LocalGet(self.slot_local(*slot)),
                        store((2 * k as u32 + 1) * 4),
                    ]);
                }
                self.ops([
                    I::I32Const(self.env.stack_scratch as i32),
                    I::I32Const(entries.len() as i32),
                ]);
                self.rt("rt_map");
                self.ops([
                    I::LocalSet(self.tested_local),
                    I::I32Const(self.env.stack_scratch as i32),
                    I::LocalGet(self.tested_local),
                    store(0),
                    I::I32Const(self.env.stack_scratch as i32),
                    I::I32Const(1),
                ]);
                self.rt("rt_scope_leave");
                self.op(I::Drop);
                self.store_tested_into_slot(*dst);
            }
        }
    }

    fn emit_term(
        &mut self,
        pc: StateId,
        blk: &Block,
        live_and_ops_written: &[SlotId],
        dispatch_nesting: u32,
        err_nesting: u32,
        err_out_nesting: u32,
    ) {
        let local_depth = blk.path_entries.len() as u32;
        match &blk.term {
            Term::Jump { next } => {
                self.release_dead_on_edge(live_and_ops_written, *next);
                self.ops([I::I32Const(*next as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - dispatch_nesting));
            }
            Term::Branch {
                cond,
                then_pc,
                else_pc,
            } => {
                self.ops([
                    I::LocalGet(self.slot_local(*cond)),
                    I::I32Const(-3),
                    I::I32And,
                    I::I32Const(1),
                    I::I32Ne,
                    I::If(BlockType::Empty),
                ]);
                self.release_dead_on_edge(live_and_ops_written, *then_pc);
                self.ops([I::I32Const(*then_pc as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - dispatch_nesting));
                self.op(I::Else);
                self.release_dead_on_edge(live_and_ops_written, *else_pc);
                self.ops([I::I32Const(*else_pc as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - dispatch_nesting));
                self.op(I::End);
            }
            Term::BranchIfZero {
                val,
                zero_pc,
                nonzero_pc,
            } => {
                self.ops([
                    I::LocalGet(self.slot_local(*val)),
                    I::I32Eqz,
                    I::If(BlockType::Empty),
                ]);
                self.release_dead_on_edge(live_and_ops_written, *zero_pc);
                self.ops([I::I32Const(*zero_pc as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - dispatch_nesting));
                self.op(I::Else);
                self.release_dead_on_edge(live_and_ops_written, *nonzero_pc);
                self.ops([I::I32Const(*nonzero_pc as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - dispatch_nesting));
                self.op(I::End);
            }
            Term::LoopInit { depth, body_pc } => {
                let p_loc = self.pass_locals[*depth as usize];
                self.ops([I::I32Const(0), I::LocalSet(p_loc)]);
                self.store_path_entry_const(*depth, 0);
                self.release_dead_on_edge(live_and_ops_written, *body_pc);
                self.ops([I::I32Const(*body_pc as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - dispatch_nesting));
            }
            Term::LoopNext { depth, body_pc } => {
                let p_loc = self.pass_locals[*depth as usize];
                self.ops([
                    I::LocalGet(p_loc),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(p_loc),
                ]);
                self.store_path_entry_local(*depth, p_loc);
                self.release_dead_on_edge(live_and_ops_written, *body_pc);
                self.ops([I::I32Const(*body_pc as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - dispatch_nesting));
            }
            Term::LoopExit { depth: _, next } => {
                self.release_dead_on_edge(live_and_ops_written, *next);
                self.ops([I::I32Const(*next as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - dispatch_nesting));
            }
            Term::LoopExitErr { depth: _, next_err } => match next_err {
                Some(epc) => {
                    self.release_dead_on_edge(live_and_ops_written, *epc);
                    self.ops([I::I32Const(*epc as i32), I::LocalSet(self.pc_local)]);
                    self.op(I::Br(self.nesting - dispatch_nesting));
                }
                None => self.op(I::Br(self.nesting - err_out_nesting)),
            },
            Term::EachInit {
                depth,
                items_slot,
                count_slot: _,
                body_pc,
                done_pc,
            } => {
                let p_loc = self.pass_locals[*depth as usize];
                self.ops([I::I32Const(0), I::LocalSet(p_loc)]);
                self.op(I::LocalGet(self.slot_local(*items_slot)));
                self.rt("rt_len");
                self.ops([I::I32Const(0), I::I32GtU, I::If(BlockType::Empty)]);
                self.store_path_entry_const(*depth, 0);
                self.release_dead_on_edge(live_and_ops_written, *body_pc);
                self.ops([I::I32Const(*body_pc as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - dispatch_nesting));
                self.op(I::Else);
                self.release_dead_on_edge(live_and_ops_written, *done_pc);
                self.ops([I::I32Const(*done_pc as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - dispatch_nesting));
                self.op(I::End);
            }
            Term::EachNext {
                depth,
                items_slot,
                count_slot: _,
                body_pc,
                done_pc,
            } => {
                let p_loc = self.pass_locals[*depth as usize];
                self.ops([
                    I::LocalGet(p_loc),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalTee(p_loc),
                    I::LocalGet(self.slot_local(*items_slot)),
                ]);
                self.rt("rt_len");
                self.ops([I::I32LtU, I::If(BlockType::Empty)]);
                self.store_path_entry_local(*depth, p_loc);
                self.release_dead_on_edge(live_and_ops_written, *body_pc);
                self.ops([I::I32Const(*body_pc as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - dispatch_nesting));
                self.op(I::Else);
                self.release_dead_on_edge(live_and_ops_written, *done_pc);
                self.ops([I::I32Const(*done_pc as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - dispatch_nesting));
                self.op(I::End);
            }
            Term::EachExitErr {
                buf,
                depth: _,
                next_err,
            } => {
                if let Some(buf) = buf {
                    let items_slot = blk
                        .live_buffers_in
                        .iter()
                        .find(|bl| bl.buf == *buf)
                        .map(|bl| bl.items_slot)
                        .expect("EachExitErr block must have live buffer");
                    let b = *buf as usize;
                    self.ops([
                        I::LocalGet(self.buf_locals[b]),
                        I::LocalGet(self.slot_local(items_slot)),
                    ]);
                    self.rt("rt_len");
                    self.ops([
                        I::I32Const(4),
                        I::I32Mul,
                        I::LocalGet(self.each_at_locals[b]),
                    ]);
                    self.rt("rt_buffer_free");
                    self.ops([
                        I::I32Const(0),
                        I::LocalSet(self.buf_locals[b]),
                        I::I32Const(0),
                        I::LocalSet(self.each_at_locals[b]),
                    ]);
                }
                match next_err {
                    Some(epc) => {
                        self.release_dead_on_edge(live_and_ops_written, *epc);
                        self.ops([I::I32Const(*epc as i32), I::LocalSet(self.pc_local)]);
                        self.op(I::Br(self.nesting - dispatch_nesting));
                    }
                    None => self.op(I::Br(self.nesting - err_out_nesting)),
                }
            }
            Term::Effect {
                site,
                input_slot,
                options_slot,
                dst,
                next,
            } => {
                let Some(site_imp) = &self.env.site_imports[*site as usize] else {
                    self.ops([I::I32Const(NIL), I::LocalSet(self.tested_local)]);
                    self.store_tested_into_slot(*dst);
                    let mut edge_written = live_and_ops_written.to_vec();
                    edge_written.push(*dst);
                    self.release_dead_on_edge(&edge_written, *next);
                    self.ops([I::I32Const(*next as i32), I::LocalSet(self.pc_local)]);
                    self.op(I::Br(self.nesting - dispatch_nesting));
                    return;
                };
                let status_loc = self.temp_local();
                let out = self.env.out_scratch as i32;
                self.op(I::I32Const(*site as i32));
                self.push_path(local_depth);
                self.op(I::LocalGet(self.slot_local(*input_slot)));
                match options_slot {
                    Some(o) => self.op(I::LocalGet(self.slot_local(*o))),
                    None => self.op(I::I32Const(0)),
                }
                self.rt("rt_effect_begin");
                self.ops([
                    I::LocalTee(status_loc),
                    I::I32Const(1),
                    I::I32Eq,
                    I::If(BlockType::Empty),
                ]);
                self.ops([I::I32Const(out), I::I64Const(0), store64()]);
                self.op(I::I32Const(*site as i32));
                self.push_path(local_depth);
                self.rt("rt_effect_args_ptr");
                self.rt("rt_effect_args_len");
                self.rt("rt_effect_expiry");
                self.op(I::I32Const(out));
                if let Some(place) = site_imp.handed {
                    self.op(I::I32Const(place as i32));
                }
                self.ops([I::Call(site_imp.call), I::LocalSet(status_loc)]);
                self.ops([
                    I::LocalGet(status_loc),
                    I::I32Const(out),
                    load(0),
                    I::I32Const(out),
                    load(4),
                ]);
                self.rt("rt_effect_settle");
                if self.env.ahead {
                    self.ops([
                        I::Else,
                        I::LocalGet(status_loc),
                        I::I32Const(2),
                        I::I32Eq,
                        I::If(BlockType::Empty),
                    ]);
                    match site_imp.start {
                        Some(start_fn) => {
                            self.op(I::I32Const(*site as i32));
                            self.push_path(local_depth);
                            self.rt("rt_effect_args_ptr");
                            self.rt("rt_effect_args_len");
                            self.rt("rt_effect_expiry");
                            if let Some(place) = site_imp.handed {
                                self.op(I::I32Const(place as i32));
                            }
                            self.op(I::Call(start_fn));
                            self.rt("rt_effect_started");
                        }
                        None => self.rt("rt_effect_deferred"),
                    }
                    self.op(I::End);
                }
                self.op(I::End);
                self.free_temp(&[status_loc]);

                self.rt("rt_effect_end");
                self.ops([
                    I::LocalTee(self.tested_local),
                    I::I32Eqz,
                    I::If(BlockType::Empty),
                ]);
                if self.env.has_plug || self.env.ahead {
                    self.rt("rt_suspending");
                    self.op(I::If(BlockType::Empty));
                    self.emit_capture_at(pc, blk, None);
                    self.free_live_buffers_on_suspend(blk);
                    self.op(I::LocalGet(MODE));
                    self.rt(self.branch_leave_rt());
                    self.unwind_branch_and_return_zero();
                    self.op(I::End);
                }
                self.op(I::Br(self.nesting - err_nesting));
                self.op(I::End);

                // Effect succeeded with handle in `tested_local`.
                self.store_tested_into_slot(*dst);
                let mut edge_written = live_and_ops_written.to_vec();
                edge_written.push(*dst);
                self.release_dead_on_edge(&edge_written, *next);

                if self.env.has_plug {
                    let target_pc = crate::sm::post_effect_checkpoint_pc(self.branch, *next);
                    self.ops([I::LocalGet(MODE), I::I32Eqz, I::If(BlockType::Empty)]);
                    self.rt("rt_checkpoint");
                    self.op(I::If(BlockType::Empty));
                    if target_pc == *next {
                        let next_blk = &self.branch.blocks[*next as usize];
                        self.emit_capture_at(*next, next_blk, Some(0));
                    } else {
                        self.ops([I::I32Const(1), I::LocalSet(self.checkpoint_pending_local)]);
                    }
                    self.op(I::End);
                    self.op(I::End);
                }

                self.ops([I::I32Const(*next as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - dispatch_nesting));
            }
            Term::EnterGroup {
                group,
                dst,
                body_pc,
                skip_pc,
            } => {
                if !self.env.has_plug {
                    self.release_dead_on_edge(live_and_ops_written, *body_pc);
                    self.ops([I::I32Const(*body_pc as i32), I::LocalSet(self.pc_local)]);
                    self.op(I::Br(self.nesting - dispatch_nesting));
                    return;
                }
                self.op(I::I32Const(*group as i32));
                self.push_path(local_depth);
                self.rt("rt_group_enter");
                self.op(I::If(BlockType::Empty));
                // Skipped!
                self.rt("rt_group_skipped");
                self.ops([I::LocalTee(self.tested_local), I::I32Eqz]);
                self.op(I::BrIf(self.nesting - err_nesting));
                self.store_tested_into_slot(*dst);
                let mut skip_written = live_and_ops_written.to_vec();
                skip_written.push(*dst);
                self.release_dead_on_edge(&skip_written, *skip_pc);
                self.ops([I::I32Const(*skip_pc as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - dispatch_nesting));
                self.op(I::Else);
                // Run body!
                self.release_dead_on_edge(live_and_ops_written, *body_pc);
                self.ops([I::I32Const(*body_pc as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - dispatch_nesting));
                self.op(I::End);
            }
            Term::ExitGroupOk {
                group,
                val_slot,
                next,
            } => {
                if self.env.has_plug {
                    self.op(I::I32Const(*group as i32));
                    self.push_path(local_depth);
                    self.op(I::LocalGet(self.slot_local(*val_slot)));
                    self.rt("rt_group_exit");
                }
                self.release_dead_on_edge(live_and_ops_written, *next);
                if self.env.has_plug && !crate::sm::reaches_exit_group_ok(self.branch, *next) {
                    self.ops([
                        I::LocalGet(self.checkpoint_pending_local),
                        I::If(BlockType::Empty),
                    ]);
                    self.ops([I::I32Const(0), I::LocalSet(self.checkpoint_pending_local)]);
                    let next_blk = &self.branch.blocks[*next as usize];
                    self.emit_capture_at(*next, next_blk, Some(0));
                    self.op(I::End);
                }
                self.ops([I::I32Const(*next as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - dispatch_nesting));
            }
            Term::ExitGroupErr { group, next_err } => {
                if self.env.has_plug {
                    self.op(I::I32Const(*group as i32));
                    self.push_path(local_depth);
                    self.op(I::I32Const(0));
                    self.rt("rt_group_exit");
                }
                match next_err {
                    Some(epc) => {
                        self.release_dead_on_edge(live_and_ops_written, *epc);
                        self.ops([I::I32Const(*epc as i32), I::LocalSet(self.pc_local)]);
                        self.op(I::Br(self.nesting - dispatch_nesting));
                    }
                    None => self.op(I::Br(self.nesting - err_out_nesting)),
                }
            }
            Term::EnterDeadline {
                now_slot,
                millis_slot,
                body_pc,
            } => {
                self.ops([
                    I::LocalGet(self.slot_local(*now_slot)),
                    I::LocalGet(self.slot_local(*millis_slot)),
                ]);
                self.rt("rt_deadline_enter");
                self.op(I::I32Eqz);
                self.op(I::BrIf(self.nesting - err_nesting));
                self.release_dead_on_edge(live_and_ops_written, *body_pc);
                self.ops([I::I32Const(*body_pc as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - dispatch_nesting));
            }
            Term::LeaveDeadlineOk { next } => {
                self.rt("rt_deadline_leave");
                self.release_dead_on_edge(live_and_ops_written, *next);
                self.ops([I::I32Const(*next as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - dispatch_nesting));
            }
            Term::LeaveDeadlineErr { next_err } => {
                self.rt("rt_deadline_leave");
                match next_err {
                    Some(epc) => {
                        self.release_dead_on_edge(live_and_ops_written, *epc);
                        self.ops([I::I32Const(*epc as i32), I::LocalSet(self.pc_local)]);
                        self.op(I::Br(self.nesting - dispatch_nesting));
                    }
                    None => self.op(I::Br(self.nesting - err_out_nesting)),
                }
            }
            Term::Catch {
                err_slot,
                handler_pc,
            } => {
                self.rt("rt_catch");
                self.ops([I::LocalTee(self.tested_local), I::I32Eqz]);
                self.op(I::BrIf(self.nesting - err_nesting));
                self.store_tested_into_slot(*err_slot);
                let mut catch_written = live_and_ops_written.to_vec();
                catch_written.push(*err_slot);
                self.release_dead_on_edge(&catch_written, *handler_pc);
                self.ops([I::I32Const(*handler_pc as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - dispatch_nesting));
            }
            Term::ForkPar {
                step_groups: _,
                children,
                dst,
                next,
            } => {
                let needs_waves = self.env.ahead
                    && children
                        .iter()
                        .any(|c| self.env.branch_has_startable[c.branch as usize]);
                if self.env.has_plug || self.env.ahead {
                    self.rt("rt_ahead_fork_enter");
                }
                if needs_waves {
                    self.emit_waves_ahead(|emit| {
                        for (k, child) in children.iter().enumerate() {
                            emit.store_path_entry_const(local_depth, k as i32);
                            emit.op(I::LocalGet(INPUT));
                            emit.op(I::LocalGet(PATH_PTR));
                            emit.op(I::LocalGet(PATH_BASE));
                            emit.ops([
                                I::I32Const((local_depth + 1) as i32),
                                I::I32Add,
                                I::I32Const(1),
                            ]);
                            for &cap in &child.captures {
                                emit.op(I::LocalGet(emit.slot_local(cap)));
                            }
                            emit.op(I::Call(emit.env.branch_fns[child.branch as usize]));
                            emit.op(I::Drop);
                            emit.rt("rt_ahead_stopped");
                        }
                    });
                }

                // Ordered pass (using enclosing `MODE`).
                self.rt("rt_scope_enter");
                let waiting_loc = self.temp_local();
                self.ops([I::I32Const(0), I::LocalSet(waiting_loc)]);
                let res_locs: Vec<u32> = children.iter().map(|_| self.temp_local()).collect();
                for &r in &res_locs {
                    self.ops([I::I32Const(NIL), I::LocalSet(r)]);
                }

                self.op(I::Block(BlockType::Empty)); // $par_ok
                let par_ok_nesting = self.nesting;
                self.op(I::Block(BlockType::Empty)); // $par_abort
                let par_abort_nesting = self.nesting;

                for (k, child) in children.iter().enumerate() {
                    self.store_path_entry_const(local_depth, k as i32);
                    self.op(I::LocalGet(INPUT));
                    self.op(I::LocalGet(PATH_PTR));
                    self.op(I::LocalGet(PATH_BASE));
                    self.ops([
                        I::I32Const((local_depth + 1) as i32),
                        I::I32Add,
                        I::LocalGet(MODE),
                    ]);
                    for &cap in &child.captures {
                        self.op(I::LocalGet(self.slot_local(cap)));
                    }
                    self.op(I::Call(self.env.branch_fns[child.branch as usize]));
                    self.ops([I::LocalTee(res_locs[k]), I::I32Eqz, I::If(BlockType::Empty)]);
                    self.rt("rt_suspension_hold");
                    self.op(I::I32Eqz);
                    self.op(I::BrIf(self.nesting - par_abort_nesting));
                    self.ops([
                        I::I32Const(1),
                        I::LocalSet(waiting_loc),
                        I::I32Const(NIL),
                        I::LocalSet(res_locs[k]),
                    ]);
                    self.op(I::End);
                }

                // Check if any child suspended.
                self.ops([I::LocalGet(waiting_loc), I::If(BlockType::Empty)]);
                self.rt("rt_suspension_release");
                self.ops([I::I32Const(0), I::I32Const(0)]);
                self.rt("rt_scope_leave");
                self.op(I::Drop);
                if self.env.has_plug || self.env.ahead {
                    self.ops([I::LocalGet(MODE), I::I32Const(1)]);
                    self.rt(self.ahead_clear_rt());
                    self.emit_capture_at(pc, blk, None);
                    self.free_live_buffers_on_suspend(blk);
                    self.op(I::LocalGet(MODE));
                    self.rt(self.branch_leave_rt());
                }
                self.unwind_branch_and_return_zero();
                self.op(I::End);

                // All children succeeded: build `{name: res_k, ...}` map.
                for (k, child) in children.iter().enumerate() {
                    self.op(I::I32Const(self.env.stack_scratch as i32));
                    self.text(&child.name);
                    self.rt("rt_str");
                    self.op(store((2 * k as u32) * 4));
                    self.ops([
                        I::I32Const(self.env.stack_scratch as i32),
                        I::LocalGet(res_locs[k]),
                        store((2 * k as u32 + 1) * 4),
                    ]);
                }
                self.ops([
                    I::I32Const(self.env.stack_scratch as i32),
                    I::I32Const(children.len() as i32),
                ]);
                self.rt("rt_map");
                self.ops([
                    I::LocalSet(self.tested_local),
                    I::I32Const(self.env.stack_scratch as i32),
                    I::LocalGet(self.tested_local),
                    store(0),
                    I::I32Const(self.env.stack_scratch as i32),
                    I::I32Const(1),
                ]);
                self.rt("rt_scope_leave");
                self.op(I::Drop);
                if self.env.has_plug || self.env.ahead {
                    self.ops([I::LocalGet(MODE), I::I32Const(0)]);
                    self.rt(self.ahead_clear_rt());
                }
                self.store_tested_into_slot(*dst);
                let mut edge_written = live_and_ops_written.to_vec();
                edge_written.push(*dst);
                self.release_dead_on_edge(&edge_written, *next);
                self.ops([I::I32Const(*next as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - par_ok_nesting));

                // $par_abort:
                self.op(I::End);
                debug_assert_eq!(self.nesting, par_abort_nesting - 1);
                self.op(I::LocalGet(self.branch_scope_local));
                self.rt("rt_scope_unwind");
                if self.env.has_plug || self.env.ahead {
                    self.ops([I::LocalGet(MODE), I::I32Const(0)]);
                    self.rt(self.ahead_clear_rt());
                }
                self.op(I::Br(self.nesting - err_nesting));

                // $par_ok:
                self.op(I::End);
                debug_assert_eq!(self.nesting, par_ok_nesting - 1);
                self.free_temp(&[waiting_loc]);
                self.free_temp(&res_locs);
                self.op(I::Br(self.nesting - dispatch_nesting));
            }
            Term::ForkEach {
                each_group: _,
                depth,
                branch: child_branch,
                items_slot,
                count_slot: _,
                captures,
                has_index,
                limit,
                dst,
                next,
            } => {
                debug_assert_eq!(*depth, local_depth);
                let needs_waves =
                    self.env.ahead && self.env.branch_has_startable[*child_branch as usize];
                let [
                    count_loc,
                    res_buf,
                    at_loc,
                    until_loc,
                    ahead_at,
                    waiting_loc,
                    item_h,
                    idx_h,
                    child_res,
                ] = std::array::from_fn(|_| self.temp_local());

                self.rt("rt_scope_enter");
                self.op(I::LocalGet(self.slot_local(*items_slot)));
                self.rt("rt_len");
                self.ops([I::LocalTee(count_loc), I::I32Const(4), I::I32Mul]);
                self.rt("rt_buffer_alloc");
                self.ops([
                    I::LocalSet(res_buf),
                    I::I32Const(0),
                    I::LocalSet(at_loc),
                    I::I32Const(0),
                    I::LocalSet(waiting_loc),
                ]);

                self.op(I::Block(BlockType::Empty)); // $fe_ok
                let fe_ok_nesting = self.nesting;
                self.op(I::Block(BlockType::Empty)); // $fe_abort
                let fe_abort_nesting = self.nesting;
                if self.env.has_plug || self.env.ahead {
                    self.rt("rt_ahead_fork_enter");
                }

                // Chunk loop:
                self.op(I::Block(BlockType::Empty)); // $fe_done
                let fe_done_nesting = self.nesting;
                self.op(I::Loop(BlockType::Empty)); // $fe_chunk
                let fe_chunk_nesting = self.nesting;

                self.ops([I::LocalGet(at_loc), I::LocalGet(count_loc), I::I32GeU]);
                self.op(I::BrIf(self.nesting - fe_done_nesting));
                self.ops([I::LocalGet(count_loc), I::LocalSet(until_loc)]);
                if let Some(lim) = limit {
                    let cand = self.temp_local();
                    self.ops([
                        I::LocalGet(at_loc),
                        I::I32Const((*lim).max(1) as i32),
                        I::I32Add,
                        I::LocalTee(cand),
                        I::LocalGet(count_loc),
                        I::I32LtU,
                        I::If(BlockType::Empty),
                        I::LocalGet(cand),
                        I::LocalSet(until_loc),
                        I::End,
                    ]);
                    self.free_temp(&[cand]);
                }

                // Waves pass for chunk `at_loc..until_loc`.
                if needs_waves {
                    self.emit_waves_ahead(|emit| {
                        emit.ops([
                            I::LocalGet(at_loc),
                            I::LocalSet(ahead_at),
                            I::Block(BlockType::Empty),
                            I::Loop(BlockType::Empty),
                            I::LocalGet(ahead_at),
                            I::LocalGet(until_loc),
                            I::I32GeU,
                            I::BrIf(1),
                        ]);
                        emit.store_path_entry_local(local_depth, ahead_at);
                        emit.ops([
                            I::LocalGet(emit.slot_local(*items_slot)),
                            I::LocalGet(ahead_at),
                        ]);
                        emit.rt("rt_item");
                        emit.op(I::LocalSet(item_h));
                        if *has_index {
                            emit.ops([I::LocalGet(ahead_at), I::I64ExtendI32U]);
                            emit.rt("rt_long");
                            emit.op(I::LocalSet(idx_h));
                        }
                        emit.op(I::LocalGet(INPUT));
                        emit.op(I::LocalGet(PATH_PTR));
                        emit.op(I::LocalGet(PATH_BASE));
                        emit.ops([
                            I::I32Const((local_depth + 1) as i32),
                            I::I32Add,
                            I::I32Const(1),
                            I::LocalGet(item_h),
                        ]);
                        if *has_index {
                            emit.op(I::LocalGet(idx_h));
                        }
                        for &cap in captures {
                            emit.op(I::LocalGet(emit.slot_local(cap)));
                        }
                        emit.op(I::Call(emit.env.branch_fns[*child_branch as usize]));
                        emit.op(I::Drop);
                        emit.op(I::LocalGet(item_h));
                        emit.rt("rt_release");
                        if *has_index {
                            emit.op(I::LocalGet(idx_h));
                            emit.rt("rt_release");
                        }
                        emit.rt("rt_ahead_stopped");
                        emit.ops([
                            I::LocalGet(ahead_at),
                            I::I32Const(1),
                            I::I32Add,
                            I::LocalSet(ahead_at),
                            I::Br(0),
                            I::End,
                            I::End,
                        ]);
                    });
                }

                // Ordered pass for chunk `at_loc..until_loc` (passing enclosing `MODE`).
                self.op(I::Block(BlockType::Empty)); // $chunk_done
                let chunk_done_nesting = self.nesting;
                self.op(I::Loop(BlockType::Empty)); // $chunk_items
                let chunk_items_nesting = self.nesting;
                self.ops([I::LocalGet(at_loc), I::LocalGet(until_loc), I::I32GeU]);
                self.op(I::BrIf(self.nesting - chunk_done_nesting));
                self.store_path_entry_local(local_depth, at_loc);
                self.ops([
                    I::LocalGet(self.slot_local(*items_slot)),
                    I::LocalGet(at_loc),
                ]);
                self.rt("rt_item");
                self.op(I::LocalSet(item_h));
                if *has_index {
                    self.ops([I::LocalGet(at_loc), I::I64ExtendI32U]);
                    self.rt("rt_long");
                    self.op(I::LocalSet(idx_h));
                }
                self.op(I::LocalGet(INPUT));
                self.op(I::LocalGet(PATH_PTR));
                self.op(I::LocalGet(PATH_BASE));
                self.ops([
                    I::I32Const((local_depth + 1) as i32),
                    I::I32Add,
                    I::LocalGet(MODE),
                    I::LocalGet(item_h),
                ]);
                if *has_index {
                    self.op(I::LocalGet(idx_h));
                }
                for &cap in captures {
                    self.op(I::LocalGet(self.slot_local(cap)));
                }
                self.op(I::Call(self.env.branch_fns[*child_branch as usize]));
                self.op(I::LocalSet(child_res));
                self.op(I::LocalGet(item_h));
                self.rt("rt_release");
                if *has_index {
                    self.op(I::LocalGet(idx_h));
                    self.rt("rt_release");
                }
                self.ops([I::LocalGet(child_res), I::I32Eqz, I::If(BlockType::Empty)]);
                self.rt("rt_suspension_hold");
                self.op(I::I32Eqz);
                self.op(I::BrIf(self.nesting - fe_abort_nesting));
                self.ops([
                    I::I32Const(1),
                    I::LocalSet(waiting_loc),
                    I::I32Const(NIL),
                    I::LocalSet(child_res),
                ]);
                self.op(I::End);
                self.ops([
                    I::LocalGet(res_buf),
                    I::LocalGet(at_loc),
                    I::I32Const(4),
                    I::I32Mul,
                    I::I32Add,
                    I::LocalGet(child_res),
                    store(0),
                    I::LocalGet(at_loc),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(at_loc),
                ]);
                self.op(I::Br(self.nesting - chunk_items_nesting));
                self.op(I::End); // $chunk_items
                self.op(I::End); // $chunk_done

                if limit.is_some() {
                    self.op(I::LocalGet(waiting_loc));
                    self.op(I::BrIf(self.nesting - fe_done_nesting));
                }
                self.op(I::Br(self.nesting - fe_chunk_nesting));
                self.op(I::End); // $fe_chunk
                self.op(I::End); // $fe_done

                // Check if any item suspended.
                self.ops([I::LocalGet(waiting_loc), I::If(BlockType::Empty)]);
                self.rt("rt_suspension_release");
                self.ops([
                    I::LocalGet(res_buf),
                    I::LocalGet(count_loc),
                    I::I32Const(4),
                    I::I32Mul,
                    I::I32Const(0),
                ]);
                self.rt("rt_buffer_free");
                self.ops([I::I32Const(0), I::I32Const(0)]);
                self.rt("rt_scope_leave");
                self.op(I::Drop);
                if self.env.has_plug || self.env.ahead {
                    self.ops([I::LocalGet(MODE), I::I32Const(1)]);
                    self.rt(self.ahead_clear_rt());
                    self.emit_capture_at(pc, blk, None);
                    self.free_live_buffers_on_suspend(blk);
                    self.op(I::LocalGet(MODE));
                    self.rt(self.branch_leave_rt());
                }
                self.unwind_branch_and_return_zero();
                self.op(I::End);

                // All items completed: build vector.
                self.ops([I::LocalGet(res_buf), I::LocalGet(count_loc)]);
                self.rt("rt_vector");
                self.op(I::LocalSet(self.tested_local));
                self.ops([
                    I::LocalGet(res_buf),
                    I::LocalGet(count_loc),
                    I::I32Const(4),
                    I::I32Mul,
                    I::I32Const(0),
                ]);
                self.rt("rt_buffer_free");
                self.ops([
                    I::I32Const(self.env.stack_scratch as i32),
                    I::LocalGet(self.tested_local),
                    store(0),
                    I::I32Const(self.env.stack_scratch as i32),
                    I::I32Const(1),
                ]);
                self.rt("rt_scope_leave");
                self.op(I::Drop);
                if self.env.has_plug || self.env.ahead {
                    self.ops([I::LocalGet(MODE), I::I32Const(0)]);
                    self.rt(self.ahead_clear_rt());
                }
                self.store_tested_into_slot(*dst);
                let mut edge_written = live_and_ops_written.to_vec();
                edge_written.push(*dst);
                self.release_dead_on_edge(&edge_written, *next);
                self.ops([I::I32Const(*next as i32), I::LocalSet(self.pc_local)]);
                self.op(I::Br(self.nesting - fe_ok_nesting));

                // $fe_abort:
                self.op(I::End);
                debug_assert_eq!(self.nesting, fe_abort_nesting - 1);
                self.ops([
                    I::LocalGet(res_buf),
                    I::LocalGet(count_loc),
                    I::I32Const(4),
                    I::I32Mul,
                    I::I32Const(0),
                ]);
                self.rt("rt_buffer_free");
                self.op(I::LocalGet(self.branch_scope_local));
                self.rt("rt_scope_unwind");
                if self.env.has_plug || self.env.ahead {
                    self.ops([I::LocalGet(MODE), I::I32Const(0)]);
                    self.rt(self.ahead_clear_rt());
                }
                self.op(I::Br(self.nesting - err_nesting));

                // $fe_ok:
                self.op(I::End);
                debug_assert_eq!(self.nesting, fe_ok_nesting - 1);
                self.free_temp(&[
                    count_loc,
                    res_buf,
                    at_loc,
                    until_loc,
                    ahead_at,
                    waiting_loc,
                    item_h,
                    idx_h,
                    child_res,
                ]);
                self.op(I::Br(self.nesting - dispatch_nesting));
            }
            Term::Fail { err_slot } => {
                self.ops([
                    I::I32Const(self.env.stack_scratch as i32),
                    I::LocalGet(self.slot_local(*err_slot)),
                    store(0),
                    I::I32Const(self.env.stack_scratch as i32),
                    I::I32Const(1),
                ]);
                self.rt("rt_op_fail");
                self.op(I::Drop);
                self.op(I::Br(self.nesting - err_nesting));
            }
            Term::Return { val_slot } => {
                if *val_slot < self.branch.num_params {
                    self.op(I::LocalGet(self.slot_local(*val_slot)));
                    self.rt("rt_dup");
                    self.op(I::LocalSet(self.tested_local));
                } else {
                    self.ops([
                        I::LocalGet(self.slot_local(*val_slot)),
                        I::LocalSet(self.tested_local),
                    ]);
                }
                if self.env.has_plug || self.env.ahead {
                    self.ops([
                        I::I32Const(self.branch.id as i32),
                        I::LocalGet(PATH_PTR),
                        I::LocalGet(PATH_BASE),
                        I::LocalGet(self.tested_local),
                        I::LocalGet(MODE),
                    ]);
                    self.rt(self.branch_end_rt());
                }
                self.return_keeping(self.tested_local);
            }
        }
    }

    fn emit_waves_ahead(&mut self, bodies: impl FnOnce(&mut Self)) {
        let (wait, take) = self
            .env
            .waits
            .expect("waits must be declared when needs_waves");
        let [outside, started, ticket, probing] = std::array::from_fn(|_| self.temp_local());
        let out = self.env.out_scratch as i32;
        self.rt("rt_scope_depth");
        self.ops([
            I::LocalSet(outside),
            I::I32Const(1),
            I::LocalSet(probing),
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
        ]);
        self.rt("rt_scope_enter");
        self.op(I::LocalGet(probing));
        self.rt("rt_ahead_begin");
        bodies(self);
        self.rt("rt_ahead_end");
        self.op(I::LocalSet(started));
        self.op(I::LocalGet(outside));
        self.rt("rt_scope_unwind");
        self.ops([I::LocalGet(started), I::I32Eqz, I::BrIf(1)]);
        self.ops([
            I::LocalGet(probing),
            I::If(BlockType::Empty),
            I::I32Const(0),
            I::LocalSet(probing),
            I::Br(1),
            I::End,
        ]);
        self.rt("rt_tickets_ptr");
        self.ops([I::LocalGet(started), I::Call(wait)]);
        self.ops([I::Block(BlockType::Empty), I::Loop(BlockType::Empty)]);
        self.rt("rt_ticket_next");
        self.ops([
            I::LocalTee(ticket),
            I::I32Const(0),
            I::I32LtS,
            I::BrIf(1),
            I::I32Const(out),
            I::I64Const(0),
            store64(),
            I::LocalGet(ticket),
            I::LocalGet(ticket),
            I::I32Const(out),
            I::Call(take),
            I::I32Const(out),
            load(0),
            I::I32Const(out),
            load(4),
        ]);
        self.rt("rt_ticket_settle");
        self.ops([
            I::Br(0),
            I::End,
            I::End,
            I::I32Const(1),
            I::LocalSet(probing),
            I::Br(0),
            I::End,
            I::End,
        ]);
        self.free_temp(&[outside, started, ticket, probing]);
    }
}

fn find_buffer_items_slot(branch: &CompiledBranch, buf: BufferId) -> Option<SlotId> {
    for blk in &branch.blocks {
        for op in &blk.ops {
            if let PureOp::InitEachBuffer {
                buf: b, items_slot, ..
            } = op
                && *b == buf
            {
                return Some(*items_slot);
            }
        }
        for bl in &blk.live_buffers_in {
            if bl.buf == buf {
                return Some(bl.items_slot);
            }
        }
    }
    None
}

fn op_written_slots(op: &PureOp) -> Vec<SlotId> {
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

fn emit_branch(
    program: &mut Program,
    env: &SharedEnv,
    compiled: &CompiledProgram,
    branch: &CompiledBranch,
) -> Function {
    let param_count = FIRST_SLOT_LOCAL + branch.num_params;
    let slots_end = FIRST_SLOT_LOCAL + branch.num_slots;
    let pc_local = slots_end;
    let tested_local = slots_end + 1;
    let branch_scope_local = slots_end + 2;
    let checkpoint_pending_local = slots_end + 3;
    let pass_start = slots_end + 4;
    let pass_locals: Vec<u32> = (0..branch.max_local_path_depth)
        .map(|d| pass_start + d)
        .collect();
    let buf_start = pass_start + branch.max_local_path_depth;
    let buf_locals: Vec<u32> = (0..branch.num_buffers).map(|b| buf_start + b).collect();
    let each_at_start = buf_start + branch.num_buffers;
    let each_at_locals: Vec<u32> = (0..branch.num_buffers).map(|b| each_at_start + b).collect();
    let next_local = each_at_start + branch.num_buffers;

    let mut emit = BranchEmit {
        program,
        env,
        compiled,
        branch,
        code: Vec::new(),
        nesting: 0,
        pc_local,
        tested_local,
        branch_scope_local,
        checkpoint_pending_local,
        pass_locals,
        buf_locals,
        each_at_locals,
        next_local,
        free_locals: Vec::new(),
        current_live: BTreeSet::new(),
    };

    emit.emit_prologue();
    emit.emit_blocks();
    emit.code.push(I::End);

    let added_locals = emit.next_local - param_count;
    let mut function = Function::new([(added_locals, I32)]);
    for instruction in &emit.code {
        function.instruction(instruction);
    }
    function
}

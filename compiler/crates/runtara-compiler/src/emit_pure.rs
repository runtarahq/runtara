// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure-expression, pattern, literal, collection-form, pure-loop, `try`, and `fail` Wasm
//! emission shared by [`crate::pure`] and [`crate::emit_sm`].

use std::collections::{BTreeMap, HashMap, VecDeque};

use runtara_lisp::pure_expr::{CollOp, PureExprOp};
use runtara_lisp_forms::{GBinding, GExpr, GPattern, Handler};
use serde_json::Value;
use wasm_encoder::{BlockType, Function, Instruction as I, MemArg, ValType};

use crate::link::Program;
pub use crate::link::RUNTARA;

/// `nil`'s handle, and the booleans': see `runtara_lisp_rt::handles`.
pub(crate) const NIL: i32 = 1;
pub(crate) const TRUE: i32 = 2;
pub(crate) const FALSE: i32 = 3;

pub(crate) const I32: ValType = ValType::I32;
pub(crate) const I64: ValType = ValType::I64;

pub(crate) fn store(offset: u32) -> I<'static> {
    I::I32Store(MemArg {
        offset: u64::from(offset),
        align: 2,
        memory_index: 0,
    })
}

pub(crate) fn store64() -> I<'static> {
    I::I64Store(MemArg {
        offset: 0,
        align: 2,
        memory_index: 0,
    })
}

pub(crate) fn load(offset: u32) -> I<'static> {
    I::I32Load(MemArg {
        offset: u64::from(offset),
        align: 2,
        memory_index: 0,
    })
}

/// What an imported function is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// The runtime module's plug imports it.
    Plug,
    /// Calls an effect and returns its outcome.
    Call,
    /// Begins a call of an effect and returns a ticket.
    Start,
    /// Waits until every ticket given has an answer, or can only have one after a suspension.
    Wait,
    /// Gives the answer of the call started under a ticket.
    Take,
    /// Handed to an effect's call, by its index in the function table.
    Handed,
}

#[derive(Clone, Copy)]
enum StackAddr {
    Local(u32),
    Const(u32),
}

#[derive(Clone, Copy)]
enum PathRef {
    None,
    LocalBase {
        path_ptr: u32,
        path_base: u32,
        branch_depth: u32,
    },
}

struct Iterating {
    opened_at: u32,
    carried: Vec<u32>,
}

/// Pure-expression Wasm emitter. Used standalone by [`crate::pure`] (emitting a complete
/// function) and inline by [`crate::emit_sm`] (emitting `PureOp::EvalPure` inside a branch
/// state machine).
pub(crate) struct PureEmit<'a> {
    pub(crate) program: &'a mut Program,
    pub(crate) code: Vec<I<'static>>,
    input_local: u32,
    stack_addr: StackAddr,
    path_ref: PathRef,
    tested_local: u32,
    next_local: u32,
    free_locals: Vec<u32>,
    pub(crate) deepest: u32,
    bound: Vec<(String, u32)>,
    nesting: u32,
    catching: Vec<u32>,
    iterating: Vec<Iterating>,
    cached_roots: HashMap<String, u32>,
    has_plug: bool,
    fail_ids: VecDeque<u32>,
    /// When `Some(err_nesting)`, uncaught failures branch to `err_nesting` instead of
    /// returning `0` from the function.
    err_target: Option<u32>,
}

impl<'a> PureEmit<'a> {
    /// Construct an emitter for a standalone pure function `(input: 0, stack: 1, path: 2) -> i32`.
    pub(crate) fn for_function(program: &'a mut Program) -> Self {
        Self {
            program,
            code: Vec::new(),
            input_local: 0,
            stack_addr: StackAddr::Local(1),
            path_ref: PathRef::None,
            tested_local: 3,
            next_local: 4,
            free_locals: Vec::new(),
            deepest: 0,
            bound: Vec::new(),
            nesting: 0,
            catching: Vec::new(),
            iterating: Vec::new(),
            cached_roots: HashMap::new(),
            has_plug: false,
            fail_ids: VecDeque::new(),
            err_target: None,
        }
    }

    /// Construct an emitter for `PureOp::EvalPure` inline inside a branch function.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn for_block(
        program: &'a mut Program,
        code: Vec<I<'static>>,
        input_local: u32,
        stack_scratch: u32,
        path_ptr: u32,
        path_base: u32,
        branch_depth: u32,
        tested_local: u32,
        next_local: u32,
        free_locals: Vec<u32>,
        nesting: u32,
        err_nesting: u32,
        has_plug: bool,
        bound: Vec<(String, u32)>,
        fail_ids: Vec<u32>,
    ) -> Self {
        Self {
            program,
            code,
            input_local,
            stack_addr: StackAddr::Const(stack_scratch),
            path_ref: PathRef::LocalBase {
                path_ptr,
                path_base,
                branch_depth,
            },
            tested_local,
            next_local,
            free_locals,
            deepest: 0,
            bound,
            nesting,
            catching: vec![err_nesting],
            iterating: Vec::new(),
            cached_roots: HashMap::new(),
            has_plug,
            fail_ids: fail_ids.into(),
            err_target: Some(err_nesting),
        }
    }

    /// Finish inline `EvalPure` emission, returning `(code, next_local, free_locals, deepest)`.
    pub(crate) fn finish_inline(self) -> (Vec<I<'static>>, u32, Vec<u32>, u32) {
        (self.code, self.next_local, self.free_locals, self.deepest)
    }

    /// Emit the root expression of a standalone pure function, hoisting repeated top-level
    /// `Ref` roots into locals.
    pub(crate) fn expr_root(&mut self, expr: &GExpr) {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        count_ref_roots(expr, false, &mut counts);
        for (root, count) in counts {
            if count >= 2 {
                let local = self.local();
                self.op(I::LocalGet(self.input_local));
                self.text(root);
                self.op(I::I32Const(NIL));
                self.rt("rt_field");
                self.op(I::LocalSet(local));
                self.cached_roots.insert(root.to_string(), local);
            }
        }
        self.expr(expr, 0);
    }

    /// Finish a standalone pure function, returning `(Function, deepest_stack)`.
    pub(crate) fn finish_function(mut self) -> (Function, u32) {
        self.code.push(I::End);
        let mut function = Function::new([(self.next_local - 4 + 1, I32)]);
        for instruction in &self.code {
            function.instruction(instruction);
        }
        (function, self.deepest)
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

    fn local(&mut self) -> u32 {
        self.free_locals.pop().unwrap_or_else(|| {
            self.next_local += 1;
            self.next_local - 1
        })
    }

    fn free(&mut self, locals: &[u32]) {
        self.free_locals.extend_from_slice(locals);
    }

    fn uses(&mut self, depth: u32) {
        self.deepest = self.deepest.max(depth);
    }

    fn push_stack_addr(&mut self) {
        match self.stack_addr {
            StackAddr::Local(l) => self.op(I::LocalGet(l)),
            StackAddr::Const(addr) => self.op(I::I32Const(addr as i32)),
        }
    }

    fn place(&mut self, depth: u32) {
        self.uses(depth + 1);
        self.push_stack_addr();
        if depth > 0 {
            self.ops([I::I32Const((depth * 4) as i32), I::I32Add]);
        }
    }

    fn survivor(&mut self, local: u32, depth: u32) {
        self.uses(depth + 1);
        self.push_stack_addr();
        self.op(I::LocalGet(local));
        self.op(store(depth * 4));
        self.place(depth);
        self.op(I::I32Const(1));
    }

    fn leave_scope(&mut self) {
        self.rt("rt_scope_leave");
        self.op(I::Drop);
    }

    fn leave_scope_with_nothing(&mut self) {
        self.ops([I::I32Const(0), I::I32Const(0)]);
        self.leave_scope();
    }

    fn places_of<'e>(&mut self, items: impl IntoIterator<Item = &'e GExpr>, depth: u32) {
        for (k, item) in items.into_iter().enumerate() {
            let at = depth + k as u32;
            self.uses(at + 1);
            self.push_stack_addr();
            self.expr(item, at);
            self.op(store(at * 4));
        }
    }

    fn fail(&mut self) {
        match self.catching.last().copied().or(self.err_target) {
            Some(opened_at) => self.op(I::Br(self.nesting - opened_at)),
            None => self.ops([I::I32Const(0), I::Return]),
        }
    }

    fn catch(&mut self) {
        self.op(I::Block(BlockType::Empty));
        self.catching.push(self.nesting);
    }

    fn end_catching(&mut self) {
        self.catching.pop();
    }

    fn test(&mut self) {
        self.ops([
            I::LocalTee(self.tested_local),
            I::I32Eqz,
            I::If(BlockType::Empty),
        ]);
        self.fail();
        self.ops([I::End, I::LocalGet(self.tested_local)]);
    }

    fn text(&mut self, text: &str) {
        let address = self.program.constant(text.as_bytes());
        self.ops([I::I32Const(address as i32), I::I32Const(text.len() as i32)]);
    }

    fn string(&mut self, text: &str) {
        self.text(text);
        self.rt("rt_str");
    }

    fn emit_path(&mut self) {
        match self.path_ref {
            PathRef::None => self.ops([I::I32Const(0), I::I32Const(0)]),
            PathRef::LocalBase {
                path_ptr,
                path_base,
                branch_depth,
            } => {
                self.ops([I::LocalGet(path_ptr), I::LocalGet(path_base)]);
                if branch_depth > 0 {
                    self.ops([I::I32Const(branch_depth as i32), I::I32Add]);
                }
            }
        }
    }

    fn emit_truthy(&mut self) {
        self.ops([I::I32Const(-3), I::I32And, I::I32Const(1), I::I32Ne]);
    }

    fn emit_falsy(&mut self) {
        self.ops([I::I32Const(-3), I::I32And, I::I32Const(1), I::I32Eq]);
    }

    fn emit_branch_cond(&mut self, cond: &GExpr, depth: u32) {
        if let GExpr::Call { op, args } = cond {
            match (op, args.as_slice()) {
                (PureExprOp::Not, [inner]) => {
                    self.expr(inner, depth);
                    self.emit_falsy();
                    return;
                }
                (PureExprOp::Boolean, [inner]) => {
                    self.expr(inner, depth);
                    self.emit_truthy();
                    return;
                }
                (PureExprOp::NilPred, [inner]) => {
                    self.expr(inner, depth);
                    self.ops([I::I32Const(NIL), I::I32Eq]);
                    return;
                }
                (PureExprOp::Some, [inner]) => {
                    self.expr(inner, depth);
                    self.ops([I::I32Const(NIL), I::I32Ne]);
                    return;
                }
                (PureExprOp::Eq | PureExprOp::Ne, [a, b]) => {
                    if let Some((other, target_handle)) = fixed_handle_lit(b)
                        .map(|h| (a, h))
                        .or_else(|| fixed_handle_lit(a).map(|h| (b, h)))
                    {
                        self.expr(other, depth);
                        let cmp = if *op == PureExprOp::Eq {
                            I::I32Eq
                        } else {
                            I::I32Ne
                        };
                        self.ops([I::I32Const(target_handle), cmp]);
                        return;
                    }
                }
                _ => {}
            }
        }
        self.expr(cond, depth);
        self.emit_truthy();
    }

    fn emit_call(&mut self, op: PureExprOp, args: &[GExpr], depth: u32) {
        match (op, args) {
            (PureExprOp::Not, [inner]) => {
                self.expr(inner, depth);
                self.emit_truthy();
                self.ops([I::I32Const(TRUE), I::I32Add]);
                return;
            }
            (PureExprOp::Boolean, [inner]) => {
                self.expr(inner, depth);
                self.emit_falsy();
                self.ops([I::I32Const(TRUE), I::I32Add]);
                return;
            }
            (PureExprOp::NilPred, [inner]) => {
                self.expr(inner, depth);
                self.ops([I::I32Const(NIL), I::I32Ne, I::I32Const(TRUE), I::I32Add]);
                return;
            }
            (PureExprOp::Some, [inner]) => {
                self.expr(inner, depth);
                self.ops([I::I32Const(NIL), I::I32Eq, I::I32Const(TRUE), I::I32Add]);
                return;
            }
            (PureExprOp::BooleanPred, [inner]) => {
                self.expr(inner, depth);
                self.ops([
                    I::I32Const(-2),
                    I::I32And,
                    I::I32Const(TRUE),
                    I::I32Ne,
                    I::I32Const(TRUE),
                    I::I32Add,
                ]);
                return;
            }
            (PureExprOp::Eq | PureExprOp::Ne, [a, b]) => {
                if let Some((other, target_handle)) = fixed_handle_lit(b)
                    .map(|h| (a, h))
                    .or_else(|| fixed_handle_lit(a).map(|h| (b, h)))
                {
                    self.expr(other, depth);
                    let cmp = if op == PureExprOp::Eq {
                        I::I32Ne
                    } else {
                        I::I32Eq
                    };
                    self.ops([
                        I::I32Const(target_handle),
                        cmp,
                        I::I32Const(TRUE),
                        I::I32Add,
                    ]);
                    return;
                }
            }
            (PureExprOp::Get, [target, key]) => {
                if let Some(name) = static_string_key(key) {
                    self.expr(target, depth);
                    self.text(name);
                    self.op(I::I32Const(NIL));
                    self.rt("rt_get_key");
                    return;
                }
            }
            (PureExprOp::Get, [target, key, default]) => {
                if let Some(name) = static_string_key(key) {
                    let (target_local, default_local) = (self.local(), self.local());
                    self.expr(target, depth);
                    self.op(I::LocalSet(target_local));
                    self.expr(default, depth);
                    self.op(I::LocalSet(default_local));
                    self.op(I::LocalGet(target_local));
                    self.text(name);
                    self.op(I::LocalGet(default_local));
                    self.rt("rt_get_key");
                    self.free(&[target_local, default_local]);
                    return;
                }
            }
            _ => {}
        }
        self.places_of(args, depth);
        self.place(depth);
        self.op(I::I32Const(args.len() as i32));
        self.rt(&format!("rt_op_{}", op.rt_op().function_name()));
        if !infallible_op(op, args.len()) {
            self.test();
        }
    }

    /// Emit code that leaves the handle value of `expr` on top of the Wasm stack.
    pub(crate) fn expr(&mut self, expr: &GExpr, depth: u32) {
        match expr {
            GExpr::Lit { value } => self.literal(value),
            GExpr::Kw { name } => self.string(name),
            GExpr::Big { digits } => {
                self.text(digits);
                self.rt("rt_big");
                self.test();
            }
            GExpr::Ref { path } => {
                let mut parts = path.split('.');
                let first = parts.next().unwrap_or("");
                if let Some(&cached) = self.cached_roots.get(first) {
                    self.op(I::LocalGet(cached));
                } else {
                    self.op(I::LocalGet(self.input_local));
                    self.text(first);
                    self.op(I::I32Const(NIL));
                    self.rt("rt_field");
                }
                for name in parts {
                    self.text(name);
                    self.op(I::I32Const(NIL));
                    self.rt("rt_field");
                }
            }
            GExpr::Local { name } => {
                match self.bound.iter().rev().find(|(bound, _)| bound == name) {
                    Some((_, local)) => self.op(I::LocalGet(*local)),
                    None => self.op(I::I32Const(NIL)),
                }
            }
            GExpr::Vector { items } => {
                self.places_of(items, depth);
                self.place(depth);
                self.op(I::I32Const(items.len() as i32));
                self.rt("rt_vector");
            }
            GExpr::Set { items } => {
                self.places_of(items, depth);
                self.place(depth);
                self.op(I::I32Const(items.len() as i32));
                self.rt("rt_set");
            }
            GExpr::Entries { entries } => {
                self.places_of(entries.iter().flat_map(|(k, v)| [k, v]), depth);
                self.place(depth);
                self.op(I::I32Const(entries.len() as i32));
                self.rt("rt_map");
            }
            GExpr::Call { op, args } => self.emit_call(*op, args, depth),
            GExpr::Fail { args, .. } => self.fail_at(args, depth),
            GExpr::Coll {
                op,
                params,
                body,
                collection,
                init,
            } => self.coll(op, params, body, collection, init.as_deref(), depth),
            GExpr::Let { bindings, body } => {
                let in_scope = self.bound.len();
                let mut locals = Vec::new();
                for binding in bindings {
                    let value = self.local();
                    self.expr(&binding.value, depth);
                    self.op(I::LocalSet(value));
                    locals.push(value);
                    self.bind(&binding.pattern, value, depth, &mut locals);
                }
                self.expr(body, depth);
                self.bound.truncate(in_scope);
                self.free(&locals);
            }
            GExpr::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.emit_branch_cond(cond, depth);
                self.op(I::If(BlockType::Result(I32)));
                self.expr(then_branch, depth);
                self.op(I::Else);
                match else_branch {
                    Some(otherwise) => self.expr(otherwise, depth),
                    None => self.op(I::I32Const(NIL)),
                }
                self.op(I::End);
            }
            GExpr::Loop {
                bindings,
                body,
                track_path,
            } => {
                debug_assert!(!track_path, "PureEmit cannot emit effectful tracked loop");
                self.iterate_pure(bindings, body, depth);
            }
            GExpr::Recur { args } => self.recur_pure(args, depth),
            GExpr::Group {
                step,
                handler,
                body,
            } => {
                debug_assert!(step.is_none(), "PureEmit cannot emit named step Group");
                self.handled(body, handler.as_ref(), depth);
            }
            GExpr::Effect(_)
            | GExpr::Deadline { .. }
            | GExpr::Each { .. }
            | GExpr::Parallel { .. } => {
                unreachable!("PureEmit reached non-pure node")
            }
        }
    }

    fn fail_at(&mut self, args: &[GExpr], depth: u32) {
        let id = self.fail_ids.pop_front();
        self.places_of(args, depth);
        self.place(depth);
        self.op(I::I32Const(args.len() as i32));
        self.rt("rt_op_fail");
        if self.has_plug {
            let id = id.expect("fail_id pre-assigned for EvalPure");
            self.op(I::I32Const(id as i32));
            self.emit_path();
            self.rt("rt_fail_report");
        }
        self.test();
    }

    fn handled(&mut self, body: &GExpr, handler: Option<&Handler>, depth: u32) {
        let Some(handler) = handler else {
            self.expr(body, depth);
            return;
        };
        let (scopes, caught) = (self.local(), self.local());
        self.rt("rt_scope_depth");
        self.op(I::LocalSet(scopes));
        self.op(I::Block(BlockType::Result(I32)));
        self.catch();
        self.expr(body, depth);
        self.end_catching();
        self.ops([I::Br(1), I::End]);
        self.op(I::LocalGet(scopes));
        self.rt("rt_scope_unwind");
        self.rt("rt_catch");
        self.ops([I::LocalTee(caught), I::I32Eqz, I::If(BlockType::Empty)]);
        self.fail();
        self.op(I::End);
        let in_scope = self.bound.len();
        if handler.error != "_" {
            self.bound.push((handler.error.clone(), caught));
        }
        self.expr(&handler.body, depth);
        self.bound.truncate(in_scope);
        self.op(I::End);
        self.free(&[scopes, caught]);
    }

    fn iterate_pure(&mut self, bindings: &[GBinding], body: &GExpr, depth: u32) {
        let in_scope = self.bound.len();
        let mut locals = Vec::new();
        let carried: Vec<u32> = bindings.iter().map(|_| self.local()).collect();
        let first = self.local();
        let result = self.local();
        self.rt("rt_scope_enter");
        self.ops([I::I32Const(1), I::LocalSet(first)]);
        for value in &carried {
            self.ops([I::I32Const(NIL), I::LocalSet(*value)]);
        }
        self.ops([I::Block(BlockType::Result(I32)), I::Loop(BlockType::Empty)]);
        self.rt("rt_scope_enter");
        for (binding, carried_local) in bindings.iter().zip(&carried) {
            let val = self.local();
            locals.push(val);
            self.ops([I::LocalGet(first), I::If(BlockType::Result(I32))]);
            self.expr(&binding.value, depth);
            self.ops([I::Else, I::LocalGet(*carried_local), I::End]);
            self.op(I::LocalSet(val));
            self.bind(&binding.pattern, val, depth, &mut locals);
        }
        self.ops([I::I32Const(0), I::LocalSet(first)]);
        self.iterating.push(Iterating {
            opened_at: self.nesting,
            carried: carried.clone(),
        });
        self.expr(body, depth);
        self.iterating.pop();
        self.bound.truncate(in_scope);
        self.rt("rt_dup");
        self.op(I::LocalSet(result));
        self.survivor(result, depth);
        self.leave_scope();
        self.ops([
            I::LocalGet(result),
            I::Br(1),
            I::End,
            I::Unreachable,
            I::End,
        ]);
        self.op(I::LocalSet(result));
        self.survivor(result, depth);
        self.leave_scope();
        self.op(I::LocalGet(result));
        locals.extend(carried);
        locals.push(first);
        locals.push(result);
        self.free(&locals);
    }

    fn literal(&mut self, value: &Value) {
        match value {
            Value::Null => self.op(I::I32Const(NIL)),
            Value::Bool(true) => self.op(I::I32Const(TRUE)),
            Value::Bool(false) => self.op(I::I32Const(FALSE)),
            Value::String(text) => self.string(text),
            Value::Number(n) => match (n.as_i64(), n.as_u64()) {
                (Some(long), _) => {
                    self.op(I::I64Const(long));
                    self.rt("rt_long");
                }
                (None, Some(big)) => {
                    self.text(&big.to_string());
                    self.rt("rt_big");
                    self.test();
                }
                _ => {
                    self.op(I::F64Const(n.as_f64().unwrap_or(f64::NAN).into()));
                    self.rt("rt_double");
                }
            },
            Value::Array(_) | Value::Object(_) => {
                self.text(&value.to_string());
                self.rt("rt_json_literal");
                self.test();
            }
        }
    }

    fn bind(&mut self, pattern: &GPattern, value: u32, depth: u32, taken: &mut Vec<u32>) {
        match pattern {
            GPattern::Wildcard => {}
            GPattern::Ident { name } => {
                if name != "_" {
                    self.bound.push((name.clone(), value));
                }
            }
            GPattern::Keys {
                keys,
                defaults,
                as_name,
            } => {
                let mut bound_keys = Vec::with_capacity(keys.len());
                for key in keys {
                    let local = self.local();
                    taken.push(local);
                    self.op(I::LocalGet(value));
                    self.text(key);
                    match defaults.get(key) {
                        None => {
                            self.op(I::I32Const(NIL));
                            self.rt("rt_field");
                        }
                        Some(default) => {
                            self.op(I::I32Const(0));
                            self.rt("rt_field");
                            self.ops([
                                I::LocalTee(local),
                                I::I32Eqz,
                                I::If(BlockType::Result(I32)),
                            ]);
                            self.expr(default, depth);
                            self.ops([I::Else, I::LocalGet(local), I::End]);
                        }
                    }
                    self.op(I::LocalSet(local));
                    if key != "_" {
                        bound_keys.push((key.clone(), local));
                    }
                }
                if let Some(name) = as_name
                    && name != "_"
                {
                    self.bound.push((name.clone(), value));
                }
                self.bound.extend(bound_keys);
            }
            GPattern::Vector {
                items,
                rest,
                as_name,
            } => {
                self.op(I::LocalGet(value));
                self.rt("rt_positional");
                self.test();
                self.op(I::Drop);
                for (index, item) in items.iter().enumerate() {
                    if matches!(item, GPattern::Wildcard) {
                        continue;
                    }
                    let local = self.local();
                    taken.push(local);
                    self.ops([I::LocalGet(value), I::I32Const(index as i32)]);
                    self.rt("rt_item");
                    self.op(I::LocalSet(local));
                    self.bind(item, local, depth, taken);
                }
                if let Some(rest) = rest
                    && !matches!(**rest, GPattern::Wildcard)
                {
                    let local = self.local();
                    taken.push(local);
                    self.ops([I::LocalGet(value), I::I32Const(items.len() as i32)]);
                    self.rt("rt_tail");
                    self.op(I::LocalSet(local));
                    self.bind(rest, local, depth, taken);
                }
                if let Some(name) = as_name
                    && name != "_"
                {
                    self.bound.push((name.clone(), value));
                }
            }
        }
    }

    fn coll(
        &mut self,
        op: &CollOp,
        params: &[String],
        body: &GExpr,
        collection: &GExpr,
        init: Option<&GExpr>,
        depth: u32,
    ) {
        let param = |i: usize| params.get(i).map(String::as_str).unwrap_or("_");
        let gathered: u32 = match op {
            CollOp::Filter | CollOp::Mapv { .. } | CollOp::MapIndexed { .. } | CollOp::Mapcat => 1,
            CollOp::GroupBy | CollOp::SortBy => 2,
            CollOp::Some | CollOp::Every | CollOp::Reduce { .. } => 0,
        };
        let [items, count, index, item, result, buffer, kept, at] =
            std::array::from_fn(|_| self.local());
        let all = [items, count, index, item, result, buffer, kept, at];

        self.rt("rt_scope_enter");
        self.expr(collection, depth);
        self.rt("rt_seq_items");
        self.test();
        self.op(I::LocalSet(items));
        self.op(I::LocalGet(items));
        self.rt("rt_len");
        self.op(I::LocalSet(count));
        self.ops([I::I32Const(0), I::LocalSet(index)]);
        if gathered > 0 {
            self.ops([
                I::LocalGet(count),
                I::I32Const((gathered * 4) as i32),
                I::I32Mul,
            ]);
            self.rt("rt_scope_alloc");
            self.ops([I::LocalSet(buffer), I::I32Const(0), I::LocalSet(kept)]);
        }
        match op {
            CollOp::Some => self.ops([I::I32Const(NIL), I::LocalSet(result)]),
            CollOp::Every => self.ops([I::I32Const(TRUE), I::LocalSet(result)]),
            CollOp::Reduce { empty_identity } => {
                match init {
                    Some(init) => {
                        self.expr(init, depth);
                        self.op(I::LocalSet(result));
                    }
                    None => {
                        self.ops([I::LocalGet(count), I::I32Eqz, I::If(BlockType::Empty)]);
                        match empty_identity {
                            Some(identity) => {
                                self.literal(identity);
                                self.op(I::LocalSet(result));
                            }
                            None => {
                                self.text(
                                    "`reduce`: an empty collection with no initial value and \
                                     a function that has no identity",
                                );
                                self.rt("rt_refuse");
                                self.op(I::Drop);
                                self.fail();
                            }
                        }
                        self.ops([I::Else, I::LocalGet(items), I::I32Const(0)]);
                        self.rt("rt_item");
                        self.ops([
                            I::LocalSet(result),
                            I::I32Const(1),
                            I::LocalSet(index),
                            I::End,
                        ]);
                    }
                }
                self.op(I::LocalGet(result));
                self.rt("rt_dup");
                self.op(I::LocalSet(result));
            }
            _ => {}
        }

        self.ops([
            I::Block(BlockType::Empty),
            I::Loop(BlockType::Empty),
            I::LocalGet(index),
            I::LocalGet(count),
            I::I32GeU,
            I::BrIf(1),
        ]);
        self.rt("rt_scope_enter");
        self.ops([I::LocalGet(items), I::LocalGet(index)]);
        self.rt("rt_item");
        self.op(I::LocalSet(item));

        let in_scope = self.bound.len();
        let bind = |emit: &mut Self, name: &str, local: u32| {
            if name != "_" {
                emit.bound.push((name.to_string(), local));
            }
        };
        let position = match op {
            CollOp::MapIndexed { .. } => {
                let position = self.local();
                self.ops([I::LocalGet(index), I::I64ExtendI32U]);
                self.rt("rt_long");
                self.op(I::LocalSet(position));
                bind(self, param(0), position);
                bind(self, param(1), item);
                Some(position)
            }
            CollOp::Reduce { .. } => {
                bind(self, param(0), result);
                bind(self, param(1), item);
                None
            }
            _ => {
                bind(self, param(0), item);
                None
            }
        };
        self.expr(body, depth);
        self.bound.truncate(in_scope);
        if let Some(position) = position {
            self.free(&[position]);
        }

        let slot = |emit: &mut Self, counter: u32, width: u32| {
            emit.ops([
                I::LocalGet(buffer),
                I::LocalGet(counter),
                I::I32Const((width * 4) as i32),
                I::I32Mul,
                I::I32Add,
                I::LocalSet(at),
            ]);
        };
        match op {
            CollOp::Mapv { .. } | CollOp::MapIndexed { .. } | CollOp::Mapcat => {
                let value = self.local();
                self.op(I::LocalSet(value));
                slot(self, index, 1);
                self.ops([I::LocalGet(at), I::LocalGet(value), store(0)]);
                self.ops([I::LocalGet(at), I::I32Const(1)]);
                self.leave_scope();
                self.free(&[value]);
            }
            CollOp::GroupBy | CollOp::SortBy => {
                let value = self.local();
                self.op(I::LocalSet(value));
                slot(self, index, 2);
                self.ops([I::LocalGet(at), I::LocalGet(value), store(0)]);
                self.ops([I::LocalGet(at), I::LocalGet(item), store(4)]);
                self.ops([I::LocalGet(at), I::I32Const(2)]);
                self.leave_scope();
                self.free(&[value]);
            }
            CollOp::Filter => {
                self.emit_truthy();
                self.op(I::If(BlockType::Empty));
                slot(self, kept, 1);
                self.ops([I::LocalGet(at), I::LocalGet(item), store(0)]);
                self.ops([I::LocalGet(at), I::I32Const(1)]);
                self.leave_scope();
                self.ops([
                    I::LocalGet(kept),
                    I::I32Const(1),
                    I::I32Add,
                    I::LocalSet(kept),
                ]);
                self.op(I::Else);
                self.leave_scope_with_nothing();
                self.op(I::End);
            }
            CollOp::Some => {
                let value = self.local();
                self.op(I::LocalTee(value));
                self.emit_truthy();
                self.op(I::If(BlockType::Empty));
                self.survivor(value, depth);
                self.leave_scope();
                self.ops([I::LocalGet(value), I::LocalSet(result), I::Br(2), I::End]);
                self.leave_scope_with_nothing();
                self.free(&[value]);
            }
            CollOp::Every => {
                self.emit_falsy();
                self.op(I::If(BlockType::Empty));
                self.leave_scope_with_nothing();
                self.ops([I::I32Const(FALSE), I::LocalSet(result), I::Br(2), I::End]);
                self.leave_scope_with_nothing();
            }
            CollOp::Reduce { .. } => {
                let value = self.local();
                self.op(I::LocalSet(value));
                self.ops([I::LocalGet(result), I::LocalGet(value)]);
                self.rt("rt_scope_leave_replace");
                self.op(I::LocalSet(result));
                self.free(&[value]);
            }
        }
        self.ops([
            I::LocalGet(index),
            I::I32Const(1),
            I::I32Add,
            I::LocalSet(index),
            I::Br(0),
            I::End,
            I::End,
        ]);

        let finish = match op {
            CollOp::Mapv { .. } | CollOp::MapIndexed { .. } => Some(("rt_vector", count)),
            CollOp::Filter => Some(("rt_vector", kept)),
            CollOp::Mapcat => Some(("rt_concat_items", count)),
            CollOp::GroupBy => Some(("rt_group", count)),
            CollOp::SortBy => Some(("rt_sort_by", count)),
            CollOp::Some | CollOp::Every | CollOp::Reduce { .. } => None,
        };
        if let Some((export, length)) = finish {
            self.ops([I::LocalGet(buffer), I::LocalGet(length)]);
            self.rt(export);
            self.op(I::LocalSet(result));
            self.op(I::LocalGet(result));
            self.test();
            self.op(I::Drop);
        }
        self.survivor(result, depth);
        self.leave_scope();
        self.op(I::LocalGet(result));
        self.free(&all);
    }

    fn recur_pure(&mut self, args: &[GExpr], depth: u32) {
        let Some(looped) = self.iterating.last() else {
            self.text("`recur` outside a loop");
            self.rt("rt_refuse");
            self.op(I::Drop);
            self.fail();
            self.op(I::I32Const(NIL));
            return;
        };
        let (opened_at, carried) = (looped.opened_at, looped.carried.clone());
        if args.len() != carried.len() {
            self.text(&format!(
                "`recur` expected {} argument(s), got {}",
                carried.len(),
                args.len()
            ));
            self.rt("rt_refuse");
            self.op(I::Drop);
            self.fail();
            self.op(I::I32Const(NIL));
            return;
        }
        let count = args.len();
        if count == 0 {
            self.leave_scope_with_nothing();
            self.op(I::Br(self.nesting - opened_at));
            return;
        }
        if count == 1 {
            let next = self.local();
            self.expr(&args[0], depth);
            self.op(I::LocalSet(next));
            self.ops([I::LocalGet(carried[0]), I::LocalGet(next)]);
            self.rt("rt_scope_leave_replace");
            self.op(I::LocalSet(carried[0]));
            self.op(I::Br(self.nesting - opened_at));
            self.free(&[next]);
            return;
        }
        self.places_of(args, depth);
        let next: Vec<u32> = (0..count).map(|_| self.local()).collect();
        for (k, local) in next.iter().enumerate() {
            let at = (depth + k as u32) * 4;
            self.push_stack_addr();
            self.push_stack_addr();
            self.op(load(at));
            self.rt("rt_dup");
            self.ops([I::LocalTee(*local), store(at)]);
        }
        self.place(depth);
        self.op(I::I32Const(count as i32));
        self.leave_scope();
        for (old, new) in carried.iter().zip(&next) {
            self.op(I::LocalGet(*old));
            self.rt("rt_release");
            self.ops([I::LocalGet(*new), I::LocalSet(*old)]);
        }
        self.op(I::Br(self.nesting - opened_at));
        self.free(&next);
    }
}

fn fixed_handle_lit(expr: &GExpr) -> Option<i32> {
    match expr {
        GExpr::Lit { value: Value::Null } => Some(NIL),
        GExpr::Lit {
            value: Value::Bool(true),
        } => Some(TRUE),
        GExpr::Lit {
            value: Value::Bool(false),
        } => Some(FALSE),
        _ => None,
    }
}

fn static_string_key(expr: &GExpr) -> Option<&str> {
    match expr {
        GExpr::Kw { name } => Some(name.as_str()),
        GExpr::Lit {
            value: Value::String(name),
        } => Some(name.as_str()),
        _ => None,
    }
}

/// Whether calling `op` with `argc` live handles can never return an `OpError`.
fn infallible_op(op: PureExprOp, argc: usize) -> bool {
    match op {
        PureExprOp::Not | PureExprOp::Eq | PureExprOp::Ne | PureExprOp::PrStr => true,
        PureExprOp::Some
        | PureExprOp::NilPred
        | PureExprOp::Boolean
        | PureExprOp::StringPred
        | PureExprOp::NumberPred
        | PureExprOp::BooleanPred
        | PureExprOp::MapPred
        | PureExprOp::VectorPred
        | PureExprOp::SetPred
        | PureExprOp::CollPred
        | PureExprOp::IntegerPred
        | PureExprOp::IntPred
        | PureExprOp::DoublePred
        | PureExprOp::Flatten => argc >= 1,
        _ => false,
    }
}

fn count_ref_roots<'a>(expr: &'a GExpr, in_loop: bool, counts: &mut BTreeMap<&'a str, usize>) {
    match expr {
        GExpr::Lit { .. } | GExpr::Kw { .. } | GExpr::Big { .. } | GExpr::Local { .. } => {}
        GExpr::Ref { path } => {
            let root = path.split('.').next().unwrap_or(path);
            *counts.entry(root).or_default() += if in_loop { 2 } else { 1 };
        }
        GExpr::Vector { items } | GExpr::Set { items } | GExpr::Recur { args: items } => {
            for item in items {
                count_ref_roots(item, in_loop, counts);
            }
        }
        GExpr::Entries { entries } => {
            for (k, v) in entries {
                count_ref_roots(k, in_loop, counts);
                count_ref_roots(v, in_loop, counts);
            }
        }
        GExpr::Call { args, .. } | GExpr::Fail { args, .. } => {
            for arg in args {
                count_ref_roots(arg, in_loop, counts);
            }
        }
        GExpr::Coll {
            body,
            collection,
            init,
            ..
        } => {
            count_ref_roots(collection, in_loop, counts);
            if let Some(init) = init {
                count_ref_roots(init, in_loop, counts);
            }
            count_ref_roots(body, true, counts);
        }
        GExpr::Let { bindings, body } => {
            for binding in bindings {
                count_ref_roots(&binding.value, in_loop, counts);
                count_pattern_ref_roots(&binding.pattern, in_loop, counts);
            }
            count_ref_roots(body, in_loop, counts);
        }
        GExpr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            count_ref_roots(cond, in_loop, counts);
            count_ref_roots(then_branch, in_loop, counts);
            if let Some(else_branch) = else_branch {
                count_ref_roots(else_branch, in_loop, counts);
            }
        }
        GExpr::Effect(call) => {
            count_ref_roots(&call.input, in_loop, counts);
            if let Some(options) = &call.options {
                count_ref_roots(options, in_loop, counts);
            }
        }
        GExpr::Group { handler, body, .. } => {
            count_ref_roots(body, in_loop, counts);
            if let Some(handler) = handler {
                count_ref_roots(&handler.body, in_loop, counts);
            }
        }
        GExpr::Loop { bindings, body, .. } => {
            for binding in bindings {
                count_ref_roots(&binding.value, in_loop, counts);
                count_pattern_ref_roots(&binding.pattern, in_loop, counts);
            }
            count_ref_roots(body, true, counts);
        }
        GExpr::Each {
            collection, body, ..
        } => {
            count_ref_roots(collection, in_loop, counts);
            count_ref_roots(body, true, counts);
        }
        GExpr::Parallel { bodies } => {
            for b in bodies {
                count_ref_roots(&b.body, in_loop, counts);
            }
        }
        GExpr::Deadline { millis, body } => {
            count_ref_roots(millis, in_loop, counts);
            count_ref_roots(body, in_loop, counts);
        }
    }
}

fn count_pattern_ref_roots<'a>(
    pattern: &'a GPattern,
    in_loop: bool,
    counts: &mut BTreeMap<&'a str, usize>,
) {
    match pattern {
        GPattern::Wildcard | GPattern::Ident { .. } => {}
        GPattern::Keys { defaults, .. } => {
            for expr in defaults.values() {
                count_ref_roots(expr, in_loop, counts);
            }
        }
        GPattern::Vector { items, rest, .. } => {
            for item in items {
                count_pattern_ref_roots(item, in_loop, counts);
            }
            if let Some(rest) = rest {
                count_pattern_ref_roots(rest, in_loop, counts);
            }
        }
    }
}

/// Conservative upper bound on the number of handle-stack slots (`4` bytes each) used by
/// [`PureEmit::expr`] for `expr` starting at `depth`.
pub(crate) fn pure_stack_depth(expr: &GExpr, depth: u32) -> u32 {
    fn pat_depth(p: &GPattern, depth: u32) -> u32 {
        match p {
            GPattern::Wildcard | GPattern::Ident { .. } => 0,
            GPattern::Keys { defaults, .. } => defaults
                .values()
                .map(|d| pure_stack_depth(d, depth))
                .max()
                .unwrap_or(0),
            GPattern::Vector { items, rest, .. } => items
                .iter()
                .map(|i| pat_depth(i, depth))
                .chain(rest.as_deref().map(|r| pat_depth(r, depth)))
                .max()
                .unwrap_or(0),
        }
    }
    fn list_depth<'e>(items: impl IntoIterator<Item = &'e GExpr>, depth: u32) -> u32 {
        let mut max_d = 0;
        let mut count = 0u32;
        for (k, item) in items.into_iter().enumerate() {
            let at = depth + k as u32;
            max_d = max_d.max(at + 1).max(pure_stack_depth(item, at));
            count = k as u32 + 1;
        }
        max_d.max(depth + count.max(1))
    }
    match expr {
        GExpr::Lit { .. }
        | GExpr::Kw { .. }
        | GExpr::Big { .. }
        | GExpr::Ref { .. }
        | GExpr::Local { .. } => 0,
        GExpr::Vector { items } | GExpr::Set { items } => list_depth(items, depth),
        GExpr::Entries { entries } => list_depth(entries.iter().flat_map(|(k, v)| [k, v]), depth),
        GExpr::Call { op, args } => match (op, args.as_slice()) {
            (PureExprOp::Get, [t, k]) if static_string_key(k).is_some() => {
                pure_stack_depth(t, depth)
            }
            (PureExprOp::Get, [t, k, d]) if static_string_key(k).is_some() => {
                pure_stack_depth(t, depth).max(pure_stack_depth(d, depth))
            }
            _ => list_depth(args, depth),
        },
        GExpr::Fail { args, .. } => list_depth(args, depth),
        GExpr::Coll {
            body,
            collection,
            init,
            ..
        } => (depth + 1)
            .max(pure_stack_depth(collection, depth))
            .max(init.as_deref().map_or(0, |i| pure_stack_depth(i, depth)))
            .max(pure_stack_depth(body, depth)),
        GExpr::Let { bindings, body } => bindings
            .iter()
            .map(|b| pure_stack_depth(&b.value, depth).max(pat_depth(&b.pattern, depth)))
            .max()
            .unwrap_or(0)
            .max(pure_stack_depth(body, depth)),
        GExpr::If {
            cond,
            then_branch,
            else_branch,
        } => pure_stack_depth(cond, depth)
            .max(pure_stack_depth(then_branch, depth))
            .max(
                else_branch
                    .as_deref()
                    .map_or(0, |e| pure_stack_depth(e, depth)),
            ),
        GExpr::Loop { bindings, body, .. } => (depth + 1)
            .max(
                bindings
                    .iter()
                    .map(|b| pure_stack_depth(&b.value, depth).max(pat_depth(&b.pattern, depth)))
                    .max()
                    .unwrap_or(0),
            )
            .max(pure_stack_depth(body, depth)),
        GExpr::Recur { args } => list_depth(args, depth).max(depth + 1),
        GExpr::Group { handler, body, .. } => pure_stack_depth(body, depth).max(
            handler
                .as_ref()
                .map_or(0, |h| pure_stack_depth(&h.body, depth)),
        ),
        GExpr::Effect(_) | GExpr::Deadline { .. } | GExpr::Each { .. } | GExpr::Parallel { .. } => {
            0
        }
    }
}

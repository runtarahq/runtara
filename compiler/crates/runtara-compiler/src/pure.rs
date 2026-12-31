// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pure expressions compiled to wasm.
//!
//! [`compile`] takes pure expressions ([`PureExprIr`]) and a runtime module and gives one
//! wasm core module. The module exports, beside its memory:
//!
//! - `alloc(len: i32) -> i32`: memory for the embedder to write an input into;
//! - one function for each expression, under the name it was given:
//!   `(input: i32, len: i32) -> i32`. The input is JSON text, an object; a reference in the
//!   expression (`data.a`) names a path into it. The function gives the address of three
//!   32-bit integers: a status (1 for a value, 0 for an error), then the address and the
//!   length of a text. After 1 the text is the result as JSON; after 0 it is the error as
//!   JSON (the same shape `workflow::compile` returns).
//!
//! An instance runs one expression once: a refusal leaves what the run held in place.
//!
//! # What is emitted
//!
//! A value is a handle, an `i32`, and never 0: every call that can refuse is followed by a
//! test, and a refusal returns 0 from the expression's function at once.
//!
//! The arguments of a call are written into a stack of handles in memory, not kept in wasm
//! locals. How deep an expression is in that stack is known when it is emitted, so each
//! argument has a fixed place: a call at depth `d` with `n` arguments uses places `d` to
//! `d + n`, and its argument `k` is evaluated at depth `d + k`. Nothing in the runtime calls
//! back into emitted code, so the places below are untouched while an operator runs.
//!
//! The function of a collection form (`filter`, `mapv`, `reduce` and the rest) is emitted in
//! place as a loop over the collection's items. Each iteration runs in a handle scope of its
//! own that only its result survives, and the whole form in another that only the form's
//! result survives.

use std::fmt;

use runtara_lisp::pure_expr::PureExprIr;
use runtara_lisp_forms::GExpr;
use wasm_encoder::{BlockType, Function, Instruction as I};

use crate::emit_pure::{I32, PureEmit, store};
use crate::link::{LinkError, Linked, Program, Runtime, Signature, link};

/// Why expressions did not compile.
#[derive(Debug)]
pub enum CompileError {
    /// Two expressions were given the same name, or one was given a name the module uses.
    Name(String),
    /// The emitted code did not link with the runtime module.
    Link(LinkError),
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name(name) => write!(f, "the name `{name}` is taken"),
            Self::Link(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for CompileError {}

impl From<LinkError> for CompileError {
    fn from(e: LinkError) -> Self {
        Self::Link(e)
    }
}

/// Whether `expr` calls any `runtara.time` operator (after optimization).
pub fn uses_time(expr: &PureExprIr) -> bool {
    let optimized = crate::opt::optimize(&GExpr::from(expr));
    crate::workflow::uses_time(&optimized)
}

/// Compile each expression to a function exported under its name, linked with `runtime`.
pub fn compile(
    runtime: &Runtime<'_>,
    expressions: &[(&str, &PureExprIr)],
) -> Result<Linked, CompileError> {
    let mut program = Program::new(runtime);
    emit_alloc(&mut program);
    let record = program.scratch(12);
    let mut names = vec!["alloc", "memory"];
    for (name, expr) in expressions {
        if names.contains(name) {
            return Err(CompileError::Name((*name).to_string()));
        }
        names.push(name);
        let optimized = crate::opt::optimize(&GExpr::from(*expr));
        emit_expression(&mut program, name, &optimized, record);
    }
    Ok(link(runtime, &program, true)?)
}

/// `alloc`: the runtime's allocator, for the embedder.
pub(crate) fn emit_alloc(program: &mut Program) {
    let alloc = program.runtime("rt_alloc");
    let function = program.declare(Signature::new(&[I32], &[I32]));
    let mut f = Function::new([]);
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::Call(alloc));
    f.instruction(&I::End);
    program.define(function, f, Some("alloc"));
}

/// The expression's own function, and the exported one that decodes the input, calls it and
/// writes the result's record.
fn emit_expression(program: &mut Program, name: &str, expr: &GExpr, record: u32) {
    let body = emit_body(program, expr);
    let (body, stack, path) = body;
    let decode = program.runtime("rt_json_decode");
    let encode = program.runtime("rt_json_encode");
    let status = program.runtime("rt_failure_status");
    let text = program.runtime("rt_failure_text");
    let str_ptr = program.runtime("rt_str_ptr");
    let str_len = program.runtime("rt_str_len");
    let entry = program.declare(Signature::new(&[I32, I32], &[I32]));
    // Locals: 0 and 1 the input's text, 2 a handle, 3 the status.
    let mut f = Function::new([(2, I32)]);
    let text_of_2_into_record = |f: &mut Function| {
        f.instruction(&I::I32Const(record as i32));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::Call(str_ptr));
        f.instruction(&store(4));
        f.instruction(&I::I32Const(record as i32));
        f.instruction(&I::LocalGet(2));
        f.instruction(&I::Call(str_len));
        f.instruction(&store(8));
    };
    // Each step gives a handle, or 0: the input, the value, its JSON text.
    f.instruction(&I::Block(BlockType::Empty));
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::Call(decode));
    f.instruction(&I::LocalTee(2));
    f.instruction(&I::I32Eqz);
    f.instruction(&I::BrIf(0));
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::I32Const(stack as i32));
    f.instruction(&I::I32Const(path as i32));
    f.instruction(&I::Call(body));
    f.instruction(&I::LocalTee(2));
    f.instruction(&I::I32Eqz);
    f.instruction(&I::BrIf(0));
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::Call(encode));
    f.instruction(&I::LocalTee(2));
    f.instruction(&I::I32Eqz);
    f.instruction(&I::BrIf(0));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::LocalSet(3));
    f.instruction(&I::End);
    f.instruction(&I::LocalGet(3));
    f.instruction(&I::I32Eqz);
    f.instruction(&I::If(BlockType::Empty));
    f.instruction(&I::Call(status));
    f.instruction(&I::LocalSet(3));
    f.instruction(&I::Call(text));
    f.instruction(&I::LocalSet(2));
    f.instruction(&I::End);
    f.instruction(&I::I32Const(record as i32));
    f.instruction(&I::LocalGet(3));
    f.instruction(&store(0));
    text_of_2_into_record(&mut f);
    f.instruction(&I::I32Const(record as i32));
    f.instruction(&I::End);
    program.define(entry, f, Some(name));
}

/// The function of an expression, taking the input's handle, the address of the stack of
/// handles and the address of the path; and that stack and that path, which the caller
/// passes.
pub(crate) fn emit_body(program: &mut Program, expr: &GExpr) -> (u32, u32, u32) {
    let mut emit = PureEmit::for_function(program);
    emit.expr_root(expr);
    let (function, deepest) = emit.finish_function();
    let body = program.declare(Signature::new(&[I32, I32, I32], &[I32]));
    program.define(body, function, None);
    (
        body,
        program.scratch(deepest.max(1) * 4),
        program.scratch(4),
    )
}

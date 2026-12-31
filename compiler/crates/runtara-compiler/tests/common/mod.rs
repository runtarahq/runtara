// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the linking tests and the linking measurements share: the runtime module's bytes,
//! and small programs emitted by hand, as the compiler will emit them.

#![allow(dead_code)]

pub mod drive;

use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

use runtara_compiler::link::{Program, Runtime, Signature};
use wasm_encoder::{BlockType, Function, Instruction as I, MemArg, ValType};
use wasmtime::{Engine, Instance, Module, Store};

/// What a compiled expression gave.
pub struct Ran {
    /// The result's JSON text, or the reason the expression was refused.
    pub outcome: Result<String, String>,
    /// The size of the instance's memory when the expression ended, in bytes.
    pub memory: usize,
}

/// Run the expression `export` of a module `runtara_compiler::pure::compile` made, in an
/// instance of its own with no imports, against `input`.
pub fn run_expression(engine: &Engine, module: &Module, export: &str, input: &str) -> Ran {
    let mut store = Store::new(engine, ());
    let instance = Instance::new(&mut store, module, &[]).expect("instantiates with no imports");
    let memory = instance.get_memory(&mut store, "memory").unwrap();
    let alloc = instance
        .get_typed_func::<i32, i32>(&mut store, "alloc")
        .unwrap();
    let at = alloc.call(&mut store, input.len() as i32).unwrap();
    memory
        .write(&mut store, at as usize, input.as_bytes())
        .unwrap();
    let function = instance
        .get_typed_func::<(i32, i32), i32>(&mut store, export)
        .unwrap();
    let record = function
        .call(&mut store, (at, input.len() as i32))
        .unwrap_or_else(|e| panic!("`{export}` trapped: {e}")) as usize;
    let word = |store: &Store<()>, at: usize| {
        let mut bytes = [0; 4];
        memory.read(store, at, &mut bytes).unwrap();
        u32::from_le_bytes(bytes) as usize
    };
    let (ok, ptr, len) = (
        word(&store, record),
        word(&store, record + 4),
        word(&store, record + 8),
    );
    let mut text = vec![0; len];
    memory.read(&store, ptr, &mut text).unwrap();
    let text = String::from_utf8(text).unwrap();
    Ran {
        outcome: if ok == 1 { Ok(text) } else { Err(text) },
        memory: memory.data_size(&store),
    }
}

/// Both runtime modules, built once: the plain one and the durable one.
fn runtime_modules() -> &'static (Vec<u8>, Vec<u8>) {
    static BYTES: OnceLock<(Vec<u8>, Vec<u8>)> = OnceLock::new();
    BYTES.get_or_init(|| {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let status = Command::new(cargo)
            .current_dir(&workspace)
            .args(["build", "--locked"])
            .args(["-p", "runtara-rt-plain", "-p", "runtara-rt-durable"])
            .args([
                "--target",
                "wasm32-unknown-unknown",
                "--profile",
                "wasm-release",
            ])
            .status()
            .expect("run cargo");
        assert!(status.success(), "the runtime modules failed to build");
        let read = |name: &str| {
            let path = workspace
                .join("target/wasm32-unknown-unknown/wasm-release")
                .join(name);
            std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        };
        (
            read("runtara_rt_plain.wasm"),
            read("runtara_rt_durable.wasm"),
        )
    })
}

/// The plain runtime module's bytes.
pub fn runtime_bytes() -> &'static [u8] {
    &runtime_modules().0
}

/// The durable runtime module's bytes.
pub fn durable_runtime_bytes() -> &'static [u8] {
    &runtime_modules().1
}

const I32: ValType = ValType::I32;
const I64: ValType = ValType::I64;

fn store_handle(offset: u64) -> I<'static> {
    I::I32Store(MemArg {
        offset,
        align: 2,
        memory_index: 0,
    })
}

/// Emits code that leaves, as an `i64`, where the JSON text of the value in `local` is: its
/// address in the high half and its length in the low half.
fn emit_json_of(program: &mut Program, f: &mut Function, local: u32, scratch_local: u32) {
    let encode = program.runtime("rt_json_encode");
    let ptr = program.runtime("rt_str_ptr");
    let len = program.runtime("rt_str_len");
    f.instruction(&I::LocalGet(local));
    f.instruction(&I::Call(encode));
    f.instruction(&I::LocalSet(scratch_local));
    f.instruction(&I::LocalGet(scratch_local));
    f.instruction(&I::Call(ptr));
    f.instruction(&I::I64ExtendI32U);
    f.instruction(&I::I64Const(32));
    f.instruction(&I::I64Shl);
    f.instruction(&I::LocalGet(scratch_local));
    f.instruction(&I::Call(len));
    f.instruction(&I::I64ExtendI32U);
    f.instruction(&I::I64Or);
}

/// The functions a test program can hold. Each is exported under its name and gives the
/// JSON text of its result as an address and a length in one `i64`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Piece {
    /// `sum()`: `(+ 20 22)`.
    Sum,
    /// `zone()`: `(time/format-iso 1705314600000 "Europe/Warsaw")`, the zone a constant.
    Zone,
    /// `count(n)`: adds 1 to 0 `n` times, a scope around each iteration.
    Count,
    /// `churn(n)`: builds `n` strings of 1 KiB and keeps them all, so the heap grows.
    Churn,
    /// `effect()`: `(+ 1 (host/seven))`, where `host.seven` is an import.
    Effect,
    /// `big(n)`: `(count v)` `n` times over a vector of 10,000 integers, a scope around
    /// each call.
    Big,
}

/// Emit the given pieces into a program for `runtime`.
pub fn emit(runtime: &Runtime<'_>, pieces: &[Piece]) -> Program {
    let mut program = Program::new(runtime);
    let args = program.scratch(16);
    let no_args_i64 = Signature::new(&[], &[I64]);
    let count_i64 = Signature::new(&[I32], &[I64]);
    for piece in pieces {
        match piece {
            Piece::Sum => {
                let long = program.runtime("rt_long");
                let add = program.runtime("rt_op_add");
                let function = program.declare(no_args_i64.clone());
                // Locals: 0 the result, 1 a temporary.
                let mut f = Function::new([(2, I32)]);
                f.instruction(&I::I32Const(args as i32));
                f.instruction(&I::I64Const(20));
                f.instruction(&I::Call(long));
                f.instruction(&store_handle(0));
                f.instruction(&I::I32Const(args as i32));
                f.instruction(&I::I64Const(22));
                f.instruction(&I::Call(long));
                f.instruction(&store_handle(4));
                f.instruction(&I::I32Const(args as i32));
                f.instruction(&I::I32Const(2));
                f.instruction(&I::Call(add));
                f.instruction(&I::LocalSet(0));
                emit_json_of(&mut program, &mut f, 0, 1);
                f.instruction(&I::End);
                program.define(function, f, Some("sum"));
            }
            Piece::Zone => {
                let long = program.runtime("rt_long");
                let string = program.runtime("rt_str");
                let format = program.runtime("rt_op_time_format_iso");
                let zone = b"Europe/Warsaw";
                let zone_at = program.constant(zone);
                let function = program.declare(no_args_i64.clone());
                let mut f = Function::new([(2, I32)]);
                f.instruction(&I::I32Const(args as i32));
                f.instruction(&I::I64Const(1_705_314_600_000));
                f.instruction(&I::Call(long));
                f.instruction(&store_handle(0));
                f.instruction(&I::I32Const(args as i32));
                f.instruction(&I::I32Const(zone_at as i32));
                f.instruction(&I::I32Const(zone.len() as i32));
                f.instruction(&I::Call(string));
                f.instruction(&store_handle(4));
                f.instruction(&I::I32Const(args as i32));
                f.instruction(&I::I32Const(2));
                f.instruction(&I::Call(format));
                f.instruction(&I::LocalSet(0));
                emit_json_of(&mut program, &mut f, 0, 1);
                f.instruction(&I::End);
                program.define(function, f, Some("zone"));
            }
            Piece::Count => {
                let long = program.runtime("rt_long");
                let add = program.runtime("rt_op_add");
                let enter = program.runtime("rt_scope_enter");
                let leave = program.runtime("rt_scope_leave");
                let release = program.runtime("rt_release");
                let function = program.declare(count_i64.clone());
                // Locals: 0 `n` (the parameter), 1 the count so far, 2 one, 3 the next
                // count, 4 a temporary.
                let mut f = Function::new([(4, I32)]);
                f.instruction(&I::I64Const(0));
                f.instruction(&I::Call(long));
                f.instruction(&I::LocalSet(1));
                f.instruction(&I::I64Const(1));
                f.instruction(&I::Call(long));
                f.instruction(&I::LocalSet(2));
                f.instruction(&I::Block(BlockType::Empty));
                f.instruction(&I::Loop(BlockType::Empty));
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::I32Eqz);
                f.instruction(&I::BrIf(1));
                f.instruction(&I::Call(enter));
                f.instruction(&I::I32Const(args as i32));
                f.instruction(&I::LocalGet(1));
                f.instruction(&store_handle(0));
                f.instruction(&I::I32Const(args as i32));
                f.instruction(&I::LocalGet(2));
                f.instruction(&store_handle(4));
                f.instruction(&I::I32Const(args as i32));
                f.instruction(&I::I32Const(2));
                f.instruction(&I::Call(add));
                f.instruction(&I::LocalSet(3));
                // Leave the scope keeping the next count, and release the one it replaces.
                f.instruction(&I::I32Const(args as i32));
                f.instruction(&I::LocalGet(3));
                f.instruction(&store_handle(8));
                f.instruction(&I::I32Const(args as i32 + 8));
                f.instruction(&I::I32Const(1));
                f.instruction(&I::Call(leave));
                f.instruction(&I::Drop);
                f.instruction(&I::LocalGet(1));
                f.instruction(&I::Call(release));
                f.instruction(&I::LocalGet(3));
                f.instruction(&I::LocalSet(1));
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::I32Const(1));
                f.instruction(&I::I32Sub);
                f.instruction(&I::LocalSet(0));
                f.instruction(&I::Br(0));
                f.instruction(&I::End);
                f.instruction(&I::End);
                emit_json_of(&mut program, &mut f, 1, 4);
                f.instruction(&I::End);
                program.define(function, f, Some("count"));
            }
            Piece::Churn => {
                let string = program.runtime("rt_str");
                let long = program.runtime("rt_long");
                let filler = program.constant(&[b'x'; 1024]);
                let function = program.declare(count_i64.clone());
                // Locals: 0 `n`, 1 the result, 2 a temporary.
                let mut f = Function::new([(2, I32)]);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::I64ExtendI32U);
                f.instruction(&I::Call(long));
                f.instruction(&I::LocalSet(1));
                f.instruction(&I::Block(BlockType::Empty));
                f.instruction(&I::Loop(BlockType::Empty));
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::I32Eqz);
                f.instruction(&I::BrIf(1));
                f.instruction(&I::I32Const(filler as i32));
                f.instruction(&I::I32Const(1024));
                f.instruction(&I::Call(string));
                f.instruction(&I::Drop);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::I32Const(1));
                f.instruction(&I::I32Sub);
                f.instruction(&I::LocalSet(0));
                f.instruction(&I::Br(0));
                f.instruction(&I::End);
                f.instruction(&I::End);
                emit_json_of(&mut program, &mut f, 1, 2);
                f.instruction(&I::End);
                program.define(function, f, Some("churn"));
            }
            Piece::Big => {
                let long = program.runtime("rt_long");
                let range = program.runtime("rt_op_range");
                let count = program.runtime("rt_op_count");
                let enter = program.runtime("rt_scope_enter");
                let leave = program.runtime("rt_scope_leave");
                let function = program.declare(count_i64.clone());
                // Locals: 0 `n`, 1 the vector, 2 the last count, 3 a temporary.
                let mut f = Function::new([(3, I32)]);
                f.instruction(&I::I32Const(args as i32));
                f.instruction(&I::I64Const(10_000));
                f.instruction(&I::Call(long));
                f.instruction(&store_handle(0));
                f.instruction(&I::I32Const(args as i32));
                f.instruction(&I::I32Const(1));
                f.instruction(&I::Call(range));
                f.instruction(&I::LocalSet(1));
                f.instruction(&I::LocalGet(1));
                f.instruction(&I::LocalSet(2));
                f.instruction(&I::Block(BlockType::Empty));
                f.instruction(&I::Loop(BlockType::Empty));
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::I32Eqz);
                f.instruction(&I::BrIf(1));
                f.instruction(&I::Call(enter));
                f.instruction(&I::I32Const(args as i32));
                f.instruction(&I::LocalGet(1));
                f.instruction(&store_handle(0));
                f.instruction(&I::I32Const(args as i32));
                f.instruction(&I::I32Const(1));
                f.instruction(&I::Call(count));
                f.instruction(&I::Drop);
                f.instruction(&I::I32Const(0));
                f.instruction(&I::I32Const(0));
                f.instruction(&I::Call(leave));
                f.instruction(&I::Drop);
                f.instruction(&I::LocalGet(0));
                f.instruction(&I::I32Const(1));
                f.instruction(&I::I32Sub);
                f.instruction(&I::LocalSet(0));
                f.instruction(&I::Br(0));
                f.instruction(&I::End);
                f.instruction(&I::End);
                // The count once more, kept, as the result.
                f.instruction(&I::I32Const(args as i32));
                f.instruction(&I::LocalGet(1));
                f.instruction(&store_handle(0));
                f.instruction(&I::I32Const(args as i32));
                f.instruction(&I::I32Const(1));
                f.instruction(&I::Call(count));
                f.instruction(&I::LocalSet(2));
                emit_json_of(&mut program, &mut f, 2, 3);
                f.instruction(&I::End);
                program.define(function, f, Some("big"));
            }
            Piece::Effect => {
                let seven = program.import("host", "seven", Signature::new(&[], &[I64]));
                let long = program.runtime("rt_long");
                let inc = program.runtime("rt_op_inc");
                let function = program.declare(no_args_i64.clone());
                let mut f = Function::new([(2, I32)]);
                f.instruction(&I::I32Const(args as i32));
                f.instruction(&I::Call(seven));
                f.instruction(&I::Call(long));
                f.instruction(&store_handle(0));
                f.instruction(&I::I32Const(args as i32));
                f.instruction(&I::I32Const(1));
                f.instruction(&I::Call(inc));
                f.instruction(&I::LocalSet(0));
                emit_json_of(&mut program, &mut f, 0, 1);
                f.instruction(&I::End);
                program.define(function, f, Some("effect"));
            }
        }
    }
    program
}

/// A program that calls every operator's export once, so that linking keeps them all.
pub fn emit_everything(runtime: &Runtime<'_>) -> Program {
    let mut program = emit(runtime, &[Piece::Sum]);
    let args = program.scratch(8);
    let function = program.declare(Signature::new(&[], &[]));
    let mut f = Function::new([]);
    for export in runtara_lisp_rt::abi::OPERATOR_EXPORTS {
        let op = program.runtime(export);
        f.instruction(&I::I32Const(args as i32));
        f.instruction(&I::I32Const(0));
        f.instruction(&I::Call(op));
        f.instruction(&I::Drop);
    }
    f.instruction(&I::End);
    program.define(function, f, Some("everything"));
    program
}

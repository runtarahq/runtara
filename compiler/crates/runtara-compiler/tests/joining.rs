// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The two halves of a linked module joined where each would otherwise ask the embedder: a
//! function the program would import answered by the runtime module, the program's `run`
//! called by the runtime module, an export of the runtime module kept, and a function the
//! program imports handed to the runtime module through its function table.
//!
//! The runtime modules here are written by hand, and small: one with an entry of its own, a
//! function that answers an import and an import of the embedder's; one with a table and a
//! function that calls through it.

use std::sync::atomic::{AtomicU32, Ordering};

use runtara_compiler::link::{LinkError, Program, RUNTARA, Runtime, Signature, link};
use wasm_encoder::{
    CodeSection, ConstExpr, ElementSection, Elements, EntityType, ExportKind, ExportSection,
    Function, FunctionSection, ImportSection, Instruction as I, MemorySection, MemoryType, Module,
    RefType, TableSection, TableType, TypeSection, ValType,
};
use wasmtime::{Engine, Linker, Store};

const I32: ValType = ValType::I32;

/// A runtime module that:
///
/// - imports `host.tick`, the embedder's, and `run` from the compiler's namespace, which is
///   the program's (unless `calls_program` is false);
/// - exports `entry(a, b)`: it calls `host.tick`, then gives the program's `run(a, b)` and
///   one more;
/// - exports `fx.double(x)`, which answers what a program would import as `fx.double`;
/// - exports `rt_unused`, which nothing reaches.
fn runtime_module(calls_program: bool) -> Vec<u8> {
    let mut module = Module::new();
    let mut types = TypeSection::new();
    types.ty().function([], []); // 0
    types.ty().function([I32, I32], [I32]); // 1
    types.ty().function([I32], [I32]); // 2
    module.section(&types);

    let mut imports = ImportSection::new();
    imports.import("host", "tick", EntityType::Function(0));
    let run = calls_program.then(|| {
        imports.import(RUNTARA, "run", EntityType::Function(1));
        1
    });
    module.section(&imports);
    let first = 1 + u32::from(calls_program);

    let mut functions = FunctionSection::new();
    functions.function(1); // entry
    functions.function(2); // fx.double
    functions.function(0); // rt_unused
    module.section(&functions);

    let mut memories = MemorySection::new();
    memories.memory(MemoryType {
        minimum: 1,
        maximum: None,
        memory64: false,
        shared: false,
        page_size_log2: None,
    });
    module.section(&memories);

    let mut exports = ExportSection::new();
    exports.export("memory", ExportKind::Memory, 0);
    exports.export("entry", ExportKind::Func, first);
    exports.export("fx.double", ExportKind::Func, first + 1);
    exports.export("rt_unused", ExportKind::Func, first + 2);
    module.section(&exports);

    let mut code = CodeSection::new();
    let mut entry = Function::new([]);
    entry.instruction(&I::Call(0));
    match run {
        Some(run) => {
            entry.instruction(&I::LocalGet(0));
            entry.instruction(&I::LocalGet(1));
            entry.instruction(&I::Call(run));
        }
        None => {
            entry.instruction(&I::I32Const(0));
        }
    }
    entry.instruction(&I::I32Const(1));
    entry.instruction(&I::I32Add);
    entry.instruction(&I::End);
    code.function(&entry);
    let mut double = Function::new([]);
    double.instruction(&I::LocalGet(0));
    double.instruction(&I::I32Const(2));
    double.instruction(&I::I32Mul);
    double.instruction(&I::End);
    code.function(&double);
    let mut unused = Function::new([]);
    unused.instruction(&I::End);
    code.function(&unused);
    module.section(&code);
    module.finish()
}

/// A program whose `run(a, b)` gives `fx.double(a) + b`, calling `fx.double` as a function
/// of `double`'s signature.
fn program(runtime: &Runtime<'_>, double: Signature) -> Program {
    let mut program = Program::new(runtime);
    let double = program
        .answered("fx", "double", &double)
        .expect("the runtime module answers `fx.double`");
    let run = program.declare(Signature::new(&[I32, I32], &[I32]));
    let mut f = Function::new([]);
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::Call(double));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::I32Add);
    f.instruction(&I::End);
    program.define(run, f, Some("run"));
    program
}

fn double() -> Signature {
    Signature::new(&[I32], &[I32])
}

#[test]
fn a_kept_entry_calls_the_program_which_calls_what_the_runtime_answers() {
    let bytes = runtime_module(true);
    let runtime = Runtime::parse(&bytes).expect("parses");
    for prune in [false, true] {
        let mut program = program(&runtime, double());
        program.keep("entry");
        let linked = link(&runtime, &program, prune).expect("links");
        wasmparser::Validator::new()
            .validate_all(&linked.bytes)
            .unwrap_or_else(|e| panic!("the linked module is not valid: {e}"));

        let engine = Engine::default();
        let module = wasmtime::Module::new(&engine, &linked.bytes).expect("compiles");
        // Only the embedder's import is left: `fx.double` is answered inside, and the
        // runtime's `run` is the program's.
        let imports: Vec<String> = module
            .imports()
            .map(|import| format!("{}.{}", import.module(), import.name()))
            .collect();
        assert_eq!(imports, ["host.tick"]);
        let mut exports: Vec<&str> = module.exports().map(|export| export.name()).collect();
        exports.sort_unstable();
        assert_eq!(exports, ["entry", "memory", "run"]);
        // The function nothing reaches is left out, and what the entry reaches is not.
        assert_eq!(linked.kept_functions, if prune { 2 } else { 3 });

        static TICKS: AtomicU32 = AtomicU32::new(0);
        TICKS.store(0, Ordering::SeqCst);
        let mut linker = Linker::new(&engine);
        linker
            .func_wrap("host", "tick", || {
                TICKS.fetch_add(1, Ordering::SeqCst);
            })
            .unwrap();
        let mut store = Store::new(&engine, ());
        let instance = linker.instantiate(&mut store, &module).expect("links");
        let entry = instance
            .get_typed_func::<(i32, i32), i32>(&mut store, "entry")
            .unwrap();
        // run(20, 2) is 42, and the entry adds one.
        assert_eq!(entry.call(&mut store, (20, 2)).unwrap(), 43);
        assert_eq!(TICKS.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn what_the_runtime_does_not_export_is_the_embedders_to_answer() {
    let bytes = runtime_module(true);
    let runtime = Runtime::parse(&bytes).expect("parses");
    let mut program = Program::new(&runtime);
    assert!(program.answered("fx", "triple", &double()).is_none());
    // A name without the module is another function.
    assert!(program.answered("other", "double", &double()).is_none());
    // The runtime's import of the program is not one a plug needs of the embedder.
    assert_eq!(
        runtime.imports(),
        [("host".to_string(), "tick".to_string())]
    );
}

#[test]
fn a_join_that_does_not_fit_is_refused() {
    let bytes = runtime_module(true);
    let runtime = Runtime::parse(&bytes).expect("parses");

    // The runtime's function is not called as it is declared.
    let wrong = program(&runtime, Signature::new(&[I32, I32], &[I32]));
    match link(&runtime, &wrong, true) {
        Err(error @ LinkError::Signature(..)) => {
            assert!(error.to_string().contains("`fx.double`"), "{error}");
        }
        other => panic!("{:?}", other.map(|linked| linked.bytes.len())),
    }

    // The runtime module calls the program's `run`, and the program has none.
    let mut none = Program::new(&runtime);
    let other = none.declare(Signature::new(&[], &[]));
    let mut f = Function::new([]);
    f.instruction(&I::End);
    none.define(other, f, Some("other"));
    assert!(matches!(
        link(&runtime, &none, true),
        Err(LinkError::NoSuchProgramExport(name)) if name == "run"
    ));

    // Or has one of another shape.
    let mut misshapen = Program::new(&runtime);
    let run = misshapen.declare(Signature::new(&[I32], &[I32]));
    let mut f = Function::new([]);
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::End);
    misshapen.define(run, f, Some("run"));
    assert!(matches!(
        link(&runtime, &misshapen, true),
        Err(LinkError::Signature(..))
    ));

    // An export to keep that the runtime module does not have.
    let mut missing = program(&runtime, double());
    missing.keep("no_such_entry");
    assert!(matches!(
        link(&runtime, &missing, true),
        Err(LinkError::NoSuchExport(name)) if name == "no_such_entry"
    ));

    // An export to keep under a name the program exports too.
    let mut twice = program(&runtime, double());
    let entry = twice.declare(Signature::new(&[], &[]));
    let mut f = Function::new([]);
    f.instruction(&I::End);
    twice.define(entry, f, Some("entry"));
    twice.keep("entry");
    assert!(matches!(
        link(&runtime, &twice, true),
        Err(LinkError::ExportedTwice(name)) if name == "entry"
    ));
}

#[test]
fn a_runtime_module_that_asks_nothing_of_the_program_links_as_before() {
    let bytes = runtime_module(false);
    let runtime = Runtime::parse(&bytes).expect("parses");
    let mut program = Program::new(&runtime);
    let seven = program.declare(Signature::new(&[], &[I32]));
    let mut f = Function::new([]);
    f.instruction(&I::I32Const(7));
    f.instruction(&I::End);
    program.define(seven, f, Some("seven"));
    let linked = link(&runtime, &program, true).expect("links");
    let engine = Engine::default();
    let module = wasmtime::Module::new(&engine, &linked.bytes).expect("compiles");
    // Nothing was kept, so nothing of the runtime's is exported or left.
    let mut exports: Vec<&str> = module.exports().map(|export| export.name()).collect();
    exports.sort_unstable();
    assert_eq!(exports, ["memory", "seven"]);
    assert_eq!(linked.kept_functions, 0);
}

/// A runtime module with a function table, as one Rust builds has:
///
/// - the table holds two places, the second its own function `ten(x)`, which adds ten;
/// - it exports `fx.through(x, place)`, which answers what a program would import as
///   `fx.through`: it calls the function at `place` in the table with `x`.
///
/// Without `table` it has no table, and `fx.through` gives `x` back.
fn runtime_module_with_table(table: bool) -> Vec<u8> {
    let mut module = Module::new();
    let mut types = TypeSection::new();
    types.ty().function([I32], [I32]); // 0
    types.ty().function([I32, I32], [I32]); // 1
    module.section(&types);

    let mut functions = FunctionSection::new();
    functions.function(0); // ten
    functions.function(1); // fx.through
    module.section(&functions);

    if table {
        let mut tables = TableSection::new();
        tables.table(TableType {
            element_type: RefType::FUNCREF,
            table64: false,
            minimum: 2,
            maximum: Some(2),
            shared: false,
        });
        module.section(&tables);
    }

    let mut memories = MemorySection::new();
    memories.memory(MemoryType {
        minimum: 1,
        maximum: None,
        memory64: false,
        shared: false,
        page_size_log2: None,
    });
    module.section(&memories);

    let mut exports = ExportSection::new();
    exports.export("memory", ExportKind::Memory, 0);
    exports.export("fx.through", ExportKind::Func, 1);
    module.section(&exports);

    if table {
        let mut elements = ElementSection::new();
        elements.active(
            None,
            &ConstExpr::i32_const(1),
            Elements::Functions([0].as_slice().into()),
        );
        module.section(&elements);
    }

    let mut code = CodeSection::new();
    let mut ten = Function::new([]);
    ten.instruction(&I::LocalGet(0));
    ten.instruction(&I::I32Const(10));
    ten.instruction(&I::I32Add);
    ten.instruction(&I::End);
    code.function(&ten);
    let mut through = Function::new([]);
    through.instruction(&I::LocalGet(0));
    if table {
        through.instruction(&I::LocalGet(1));
        through.instruction(&I::CallIndirect {
            type_index: 0,
            table_index: 0,
        });
    }
    through.instruction(&I::End);
    code.function(&through);
    module.section(&code);
    module.finish()
}

/// A program whose `run(a, b)` gives `through(a, triple) + through(b, negate)`, where the
/// two are imports of the embedder's that the program hands to the runtime module; and whose
/// `own(a)` gives `through(a, 1)`, the runtime module's own function in the table.
fn handing_program(runtime: &Runtime<'_>) -> Program {
    let unary = Signature::new(&[I32], &[I32]);
    let mut program = Program::new(runtime);
    let through = program
        .answered("fx", "through", &Signature::new(&[I32, I32], &[I32]))
        .expect("the runtime module answers `fx.through`");
    let triple = program.handed("host", "triple", unary.clone());
    let negate = program.handed("host", "negate", unary.clone());
    // A function handed again has the place it had, and is imported once.
    assert_eq!(program.handed("host", "triple", unary.clone()), triple);
    assert_ne!(triple, negate);

    let run = program.declare(Signature::new(&[I32, I32], &[I32]));
    let mut f = Function::new([]);
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::I32Const(triple as i32));
    f.instruction(&I::Call(through));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::I32Const(negate as i32));
    f.instruction(&I::Call(through));
    f.instruction(&I::I32Add);
    f.instruction(&I::End);
    program.define(run, f, Some("run"));

    let own = program.declare(unary);
    let mut f = Function::new([]);
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::I32Const(1));
    f.instruction(&I::Call(through));
    f.instruction(&I::End);
    program.define(own, f, Some("own"));
    program
}

#[test]
fn a_function_the_program_imports_is_handed_to_the_runtime_through_its_table() {
    let bytes = runtime_module_with_table(true);
    let runtime = Runtime::parse(&bytes).expect("parses");
    for prune in [false, true] {
        let program = handing_program(&runtime);
        let linked = link(&runtime, &program, prune).expect("links");
        wasmparser::Validator::new()
            .validate_all(&linked.bytes)
            .unwrap_or_else(|e| panic!("the linked module is not valid: {e}"));

        let engine = Engine::default();
        let module = wasmtime::Module::new(&engine, &linked.bytes).expect("compiles");
        let imports: Vec<String> = module
            .imports()
            .map(|import| format!("{}.{}", import.module(), import.name()))
            .collect();
        assert_eq!(imports, ["host.triple", "host.negate"]);

        let mut linker = Linker::new(&engine);
        linker.func_wrap("host", "triple", |x: i32| x * 3).unwrap();
        linker.func_wrap("host", "negate", |x: i32| -x).unwrap();
        let mut store = Store::new(&engine, ());
        let instance = linker.instantiate(&mut store, &module).expect("links");
        let run = instance
            .get_typed_func::<(i32, i32), i32>(&mut store, "run")
            .unwrap();
        assert_eq!(run.call(&mut store, (5, 4)).unwrap(), 11);
        // What the runtime module's table held, it still holds, where it held it.
        let own = instance
            .get_typed_func::<i32, i32>(&mut store, "own")
            .unwrap();
        assert_eq!(own.call(&mut store, 5).unwrap(), 15);
    }
}

#[test]
fn a_function_is_not_handed_where_there_is_no_table_or_it_is_imported_two_ways() {
    // A runtime module with no table has nothing to call a handed function through.
    let bytes = runtime_module_with_table(false);
    let runtime = Runtime::parse(&bytes).expect("parses");
    let program = handing_program(&runtime);
    match link(&runtime, &program, true) {
        Err(error @ LinkError::NoTable(_)) => {
            assert!(error.to_string().contains("0 tables"), "{error}");
        }
        other => panic!("{:?}", other.map(|linked| linked.bytes.len())),
    }

    // One import is one function: it cannot have two shapes.
    let bytes = runtime_module_with_table(true);
    let runtime = Runtime::parse(&bytes).expect("parses");
    let mut program = handing_program(&runtime);
    program.handed("host", "triple", Signature::new(&[I32, I32], &[I32]));
    match link(&runtime, &program, true) {
        Err(error @ LinkError::ImportedTwice(..)) => {
            assert!(error.to_string().contains("`host.triple`"), "{error}");
        }
        other => panic!("{:?}", other.map(|linked| linked.bytes.len())),
    }
}

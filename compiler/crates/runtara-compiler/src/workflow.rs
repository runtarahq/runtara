// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A workflow compiled to one wasm module.
//!
//! [`compile`] is a pure function of a workflow's source, the effect declarations and a
//! runtime module's bytes. It gives the module and its [`Description`].
//!
//! Not yet stable: the embedding interface may change across pre-1.0 releases.
//!
//! # The module
//!
//! It exports its memory and two functions:
//!
//! - `alloc(len: i32) -> i32`: memory for the embedder to write into, here and from inside
//!   an import;
//! - `run(input: i32, len: i32) -> i32`. The input is JSON text, an object with `data`,
//!   `variables` and `run`, which the workflow's parameters read. The function gives the
//!   address of three 32-bit integers: a status, then the address and the length of a text.
//!
//! | Status | The text |
//! |---|---|
//! | 1, a value | The workflow's result as JSON |
//! | 0, an error | The error as JSON: what an effect returned, what `fail` raised, or `code`, `message`, `category` and `severity` for an operator refusal |
//! | 2, suspended | A JSON array of what would wake the program, as the effects' imports gave it |
//! | 3, aborted | The uncatchable abort payload from a plug or corrupt-record decode failure as JSON |
//!
//! It imports one function for each effect the workflow calls, under the name the effect's
//! declaration gives, and whatever the runtime module imports for its plug. An effect the
//! runtime module answers itself is not imported: see [`compile_keeping`] and
//! `docs/embedding.md`.
//!
//! An instance runs a workflow once. To resume a suspended workflow, run it again in a new
//! instance over the same store: the plug restores the capture it kept, and replays what
//! was recorded after it, or all that was recorded where it has none it can use.

use std::collections::BTreeMap;
use std::fmt;

use runtara_lisp::pure_expr::PureExprOp;
use runtara_lisp::span::{Diagnostic, Span};
use runtara_lisp::{EffectDeclarations, EffectName, parse_workflow};
use runtara_lisp_forms::{Forms, GExpr, LowerError, NoForms, lower_workflow_with};
use runtara_lisp_rt::tables::{Fail, Group, Site};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wasm_encoder::{BlockType, Function, Instruction as I};

use crate::emit_pure::{I32, store};
pub use crate::emit_pure::{RUNTARA, Role};
use crate::link::{LinkError, Program, Runtime, Signature, link};
use crate::pure::emit_alloc;

/// Why a workflow did not compile.
#[derive(Debug)]
pub enum CompileError {
    /// The source does not parse.
    Parse(Box<Diagnostic>),
    /// A form has no pass yet, or cannot be compiled.
    Lower(LowerError),
    /// The workflow calls effects that are not declared.
    Undeclared(Vec<EffectName>),
    /// The program has a deadline, and no effect is declared as the clock.
    NoClock,
    /// A step's id is no step ID (`runtara_durable_keys::validate_step_id`): a kernel an
    /// embedder made, or a form of its own, named it so.
    StepId(String),
    /// The program has a shape its durability keys cannot follow. Says which.
    Tree(String),
    /// The tables the program makes could give two places one key. Says why.
    Tables(String),
    /// The runtime module cannot be linked with, or the emitted code did not link.
    Link(LinkError),
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(diagnostic) => write!(f, "{}", diagnostic.message),
            Self::Lower(e) => write!(f, "{e}"),
            Self::Undeclared(names) => {
                let names: Vec<String> = names.iter().map(|n| format!("`{n}`")).collect();
                write!(f, "effects that are not declared: {}", names.join(", "))
            }
            Self::NoClock => write!(
                f,
                "the program has a deadline, and no effect is declared as the clock"
            ),
            Self::StepId(id) => write!(
                f,
                "`{id}` is not a step ID: use lowercase letters, digits and `-`, at most {} \
                 characters",
                runtara_durable_keys::MAX_STEP_ID_LEN
            ),
            Self::Tree(what) => write!(f, "durability keys cannot follow {what}"),
            Self::Tables(why) => write!(f, "{why}"),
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

/// A function the module imports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Import {
    pub module: String,
    pub name: String,
    /// Every effect that uses this import (empty for plug, `wait`, and `take` imports).
    pub effects: Vec<EffectName>,
    /// What the import is for.
    pub role: Role,
}

/// What an embedder needs to know of a compiled module without running it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Description {
    /// The step table: every group, by its id. A step is a group.
    pub steps: Vec<Group>,
    /// Source span of each step in `steps`, when lowered from source (kept off-Wasm).
    pub step_spans: Vec<Option<Span>>,
    /// Every effect site, by its id, with the step it belongs to.
    pub sites: Vec<Site>,
    /// Source span of each site in `sites`, when lowered from source (kept off-Wasm).
    pub site_spans: Vec<Option<Span>>,
    /// Whether each site in `sites` was synthesized by the compiler (e.g. a deadline clock
    /// read), kept off-Wasm.
    pub synthetic_sites: Vec<bool>,
    /// Every `fail` the author wrote, by its id: the place a plug is told of when it runs.
    pub fails: Vec<Fail>,
    /// Source span of each `fail` in `fails`, when lowered from source (kept off-Wasm).
    pub fail_spans: Vec<Option<Span>>,
    /// The functions the module imports, in the module's order: the runtime module's own,
    /// then one for each effect called that the runtime module does not answer itself.
    pub imports: Vec<Import>,
    /// Whether the runtime module has a plug.
    pub has_plug: bool,
    /// What the embedder had the module carry to its runtime module
    /// ([`compile_kernel_carrying`]).
    pub carried: Option<String>,
    /// The SHA-256 of everything the module was made from: the compiler's version, the
    /// source, the declarations, the runtime module, and what the module carries.
    pub fingerprint: String,
    /// For each site in `sites`, what is live there, in the order a capture where the
    /// program suspends holds it. Kept off-Wasm.
    pub live: Vec<Option<Vec<Live>>>,
    /// For each compiled branch (`0` is root, `1..` are parallel/overlapping child branches),
    /// a map from capturable `pc` to what is live there (`live_in[pc] \ params`, plus
    /// [`Live::EachResults`] for active sequential `Each` buffers). Kept off-Wasm.
    pub branches: Vec<BTreeMap<u32, Vec<Live>>>,
    /// What a capture taken where the program suspends is good for: the SHA-256 of the code
    /// emitted for the program, with its constants, its tables and its live maps. Unlike
    /// `fingerprint`, it is what the compiler made of the source, not what it was given:
    /// it changes whenever that code does, so that a capture is never read by code that
    /// lays out what is live differently, and not when the source changes only in its
    /// layout. A module under a plug carries it, and each capture names it.
    pub build: String,
}

/// A value live at an effect site: what the program holds there besides the path, its
/// input and the deadlines around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Live {
    /// The value of a `let` binding: the name its pattern binds it to, if any.
    Let(Option<String>),
    /// The value of a `loop` binding on the pass under way.
    Loop(Option<String>),
    /// The error a handler runs with, by its name.
    Handler(String),
    /// The items a mapping form runs its body for.
    EachItems,
    /// The values of the items it has done, as a vector.
    EachResults,
    /// The values the bodies of a parallel form gave, as a vector: nil for one that waits.
    Bodies,
}

fn span_json(span: Option<Span>) -> Value {
    match span {
        Some(s) => json!({"start": s.start, "end": s.end, "line": s.line, "col": s.col}),
        None => Value::Null,
    }
}

impl Description {
    pub fn to_json(&self) -> Value {
        let mut tables = runtara_lisp_rt::tables::Tables {
            sites: self.sites.clone(),
            groups: self.steps.clone(),
            fails: Vec::new(),
            branches: Vec::new(),
            carried: None,
        }
        .to_json();
        // The fails as the tables write them, each with its span: none when there are none.
        let fails: Vec<Value> = runtara_lisp_rt::tables::Tables {
            fails: self.fails.clone(),
            ..Default::default()
        }
        .to_json()
        .get("fails")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .enumerate()
        .map(|(i, mut fail)| {
            if let Some(obj) = fail.as_object_mut() {
                let span = self.fail_spans.get(i).copied().flatten();
                obj.insert("span".to_string(), span_json(span));
            }
            fail
        })
        .collect();
        if let Some(groups) = tables.get_mut("groups").and_then(Value::as_array_mut) {
            for (i, group) in groups.iter_mut().enumerate() {
                if let Some(obj) = group.as_object_mut() {
                    let span = self.step_spans.get(i).copied().flatten();
                    obj.insert("span".to_string(), span_json(span));
                }
            }
        }
        if let Some(sites) = tables.get_mut("sites").and_then(Value::as_array_mut) {
            for (i, site) in sites.iter_mut().enumerate() {
                if let Some(obj) = site.as_object_mut() {
                    let span = self.site_spans.get(i).copied().flatten();
                    let synthetic = self.synthetic_sites.get(i).copied().unwrap_or(false);
                    obj.insert("span".to_string(), span_json(span));
                    obj.insert("synthetic".to_string(), Value::Bool(synthetic));
                }
            }
        }
        let imports: Vec<Value> = self
            .imports
            .iter()
            .map(|i| {
                let effects: Vec<String> = i.effects.iter().map(ToString::to_string).collect();
                json!({
                    "module": i.module,
                    "name": i.name,
                    "effects": effects,
                    "role": match i.role {
                        Role::Plug => "plug",
                        Role::Call => "call",
                        Role::Start => "start",
                        Role::Wait => "wait",
                        Role::Take => "take",
                        Role::Handed => "handed",
                    },
                })
            })
            .collect();
        let mut description = json!({
            "steps": tables["groups"],
            "sites": tables["sites"],
            "fails": fails,
            "imports": imports,
            "hasPlug": self.has_plug,
            "fingerprint": self.fingerprint,
        });
        // A module that carries nothing is described as it was before one could.
        if let Some(carried) = &self.carried {
            description["carried"] = json!(carried);
        }
        description
    }
}

/// A compiled workflow.
#[derive(Debug, Clone)]
pub struct Compiled {
    /// The wasm core module.
    pub module: Vec<u8>,
    pub description: Description,
}

/// See [`Description::build`].
fn build(
    program: &Program,
    tables: &runtara_lisp_rt::tables::Tables,
    live: &[Option<Vec<Live>>],
    branches: &[BTreeMap<u32, Vec<Live>>],
) -> String {
    let mut hash = Sha256::new();
    let mut part = |part: &[u8]| {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part);
    };
    part(b"runtara-build-1");
    part(&program.defined());
    part(tables.to_runtime_json().to_string().as_bytes());
    part(format!("{live:?}").as_bytes());
    part(format!("{branches:?}").as_bytes());
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn fingerprint(
    source: &str,
    effects: &EffectDeclarations,
    runtime: &[u8],
    keep: &[&str],
    carried: Option<&str>,
) -> String {
    let declarations = serde_json::to_vec(effects).expect("declarations are JSON");
    let mut hash = Sha256::new();
    let mut part = |part: &[u8]| {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part);
    };
    part(env!("CARGO_PKG_VERSION").as_bytes());
    part(source.as_bytes());
    part(&declarations);
    part(runtime);
    // A compile that keeps nothing has the fingerprint it had before any could be kept.
    for name in keep {
        part(name.as_bytes());
    }
    // And one that carries nothing, the fingerprint it had before any could.
    if let Some(carried) = carried {
        part(b"carried");
        part(carried.as_bytes());
    }
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Compile a workflow against the declared effects, linked with a runtime module.
pub fn compile(
    source: &str,
    effects: &EffectDeclarations,
    runtime: &[u8],
) -> Result<Compiled, CompileError> {
    compile_with(source, effects, &NoForms, runtime)
}

/// [`compile`], with an embedder's forms: calls that are more than one call of an effect,
/// which `forms` gives their meaning (`runtara_lisp_forms::Forms`).
///
/// The fingerprint does not cover `forms`: an embedder whose forms change has a new compiler
/// as far as a compiled module goes, and says so in its own way.
pub fn compile_with(
    source: &str,
    effects: &EffectDeclarations,
    forms: &dyn Forms,
    runtime: &[u8],
) -> Result<Compiled, CompileError> {
    compile_keeping(source, effects, forms, runtime, &[])
}

/// [`compile_with`], for a runtime module with an entry of its own: the compiled module
/// also exports each function the runtime module exports under a name in `keep`, with all
/// it reaches. Such a function reaches the workflow by importing `run` from the module
/// [`RUNTARA`], which is the compiled module's own `run`.
pub fn compile_keeping(
    source: &str,
    effects: &EffectDeclarations,
    forms: &dyn Forms,
    runtime: &[u8],
    keep: &[&str],
) -> Result<Compiled, CompileError> {
    let workflow = parse_workflow(source).map_err(|d| CompileError::Parse(Box::new(d)))?;
    let body = lower_workflow_with(&workflow, effects, forms).map_err(CompileError::Lower)?;
    compile_kernel_keeping(&body, source, effects, runtime, keep)
}

/// Whether `expr` calls any `runtara.time` operator.
///
/// A program for which this returns `false` can be linked against a compact core runtime
/// module built without the `time` feature (omitting the bundled time-zone database and
/// `jiff` code).
pub fn uses_time(expr: &GExpr) -> bool {
    let mut found = false;
    expr.walk(&mut |node| {
        if let GExpr::Call { op, .. } = node
            && matches!(
                op,
                PureExprOp::TimeParse
                    | PureExprOp::TimeFormatIso
                    | PureExprOp::TimeFormat
                    | PureExprOp::TimePlus
                    | PureExprOp::TimeBetween
                    | PureExprOp::TimeRound
                    | PureExprOp::TimeField
            )
        {
            found = true;
        }
    });
    found
}

/// [`compile_keeping`], automatically selecting `core_runtime` (built without `time`) when
/// the workflow calls no `runtara.time` operators and `time_runtime` otherwise.
pub fn compile_selecting(
    source: &str,
    effects: &EffectDeclarations,
    forms: &dyn Forms,
    core_runtime: &[u8],
    time_runtime: &[u8],
    keep: &[&str],
) -> Result<Compiled, CompileError> {
    let workflow = parse_workflow(source).map_err(|d| CompileError::Parse(Box::new(d)))?;
    let body = lower_workflow_with(&workflow, effects, forms).map_err(CompileError::Lower)?;
    compile_kernel_selecting(&body, source, effects, core_runtime, time_runtime, keep)
}

/// [`compile_kernel_keeping`], automatically selecting `core_runtime` when `body` calls no
/// `runtara.time` operators and `time_runtime` otherwise.
pub fn compile_kernel_selecting(
    body: &GExpr,
    source: &str,
    effects: &EffectDeclarations,
    core_runtime: &[u8],
    time_runtime: &[u8],
    keep: &[&str],
) -> Result<Compiled, CompileError> {
    check_tree(body)?;
    let optimized = crate::opt::optimize(body);
    let runtime = if uses_time(&optimized) {
        time_runtime
    } else {
        core_runtime
    };
    let rt = Runtime::parse(runtime)?;
    compile_prepared(&optimized, source, effects, &rt, keep, None)
}

/// Compile a program already in the general kernel. `source` is what the program was made
/// from, for the fingerprint: its text, or any bytes that change when it does.
pub fn compile_kernel(
    body: &GExpr,
    source: &str,
    effects: &EffectDeclarations,
    runtime: &[u8],
) -> Result<Compiled, CompileError> {
    compile_kernel_keeping(body, source, effects, runtime, &[])
}

/// [`compile_kernel`], keeping the runtime module's exports named in `keep`: see
/// [`compile_keeping`].
pub fn compile_kernel_keeping(
    body: &GExpr,
    source: &str,
    effects: &EffectDeclarations,
    runtime: &[u8],
    keep: &[&str],
) -> Result<Compiled, CompileError> {
    compile_kernel_carrying(body, source, effects, runtime, keep, None)
}

/// Compile a workflow against the declared effects, linked with an already-parsed [`Runtime`].
///
/// Use this when compiling many workflows against the same runtime module to avoid re-parsing
/// the runtime bytes on each call.
pub fn compile_with_runtime(
    source: &str,
    effects: &EffectDeclarations,
    forms: &dyn Forms,
    runtime: &Runtime<'_>,
    keep: &[&str],
) -> Result<Compiled, CompileError> {
    let workflow = parse_workflow(source).map_err(|d| CompileError::Parse(Box::new(d)))?;
    let body = lower_workflow_with(&workflow, effects, forms).map_err(CompileError::Lower)?;
    compile_kernel_carrying_with_runtime(&body, source, effects, runtime, keep, None)
}

/// [`compile_kernel_keeping`], with a text the module carries to its runtime module: a
/// setting of the embedder's that is fixed when a workflow is compiled, where the runtime
/// module is built once for every workflow. The compiler does not read it. The runtime
/// module reads it with `runtara_lisp_rt::tables::carried`, once the program has started;
/// the description has it, and the fingerprint covers it.
pub fn compile_kernel_carrying(
    body: &GExpr,
    source: &str,
    effects: &EffectDeclarations,
    runtime: &[u8],
    keep: &[&str],
    carried: Option<&str>,
) -> Result<Compiled, CompileError> {
    let rt = Runtime::parse(runtime)?;
    compile_kernel_carrying_with_runtime(body, source, effects, &rt, keep, carried)
}

/// [`compile_kernel_carrying`], taking an already-parsed [`Runtime`].
pub fn compile_kernel_carrying_with_runtime(
    body: &GExpr,
    source: &str,
    effects: &EffectDeclarations,
    rt: &Runtime<'_>,
    keep: &[&str],
    carried: Option<&str>,
) -> Result<Compiled, CompileError> {
    compile_kernel_impl(body, source, effects, rt, keep, carried, true)
}

/// Compile a general kernel without running IR optimizations; for differential testing of `opt`.
#[doc(hidden)]
pub fn compile_kernel_unoptimized_with_runtime(
    body: &GExpr,
    source: &str,
    effects: &EffectDeclarations,
    rt: &Runtime<'_>,
) -> Result<Compiled, CompileError> {
    compile_kernel_impl(body, source, effects, rt, &[], None, false)
}

fn compile_kernel_impl(
    body: &GExpr,
    source: &str,
    effects: &EffectDeclarations,
    rt: &Runtime<'_>,
    keep: &[&str],
    carried: Option<&str>,
    optimize: bool,
) -> Result<Compiled, CompileError> {
    check_tree(body)?;
    let optimized = if optimize {
        crate::opt::optimize(body)
    } else {
        body.clone()
    };
    compile_prepared(&optimized, source, effects, rt, keep, carried)
}

fn compile_prepared(
    optimized: &GExpr,
    source: &str,
    effects: &EffectDeclarations,
    rt: &Runtime<'_>,
    keep: &[&str],
    carried: Option<&str>,
) -> Result<Compiled, CompileError> {
    let has_plug = rt.exports_function("rt_plug_install");
    let mut compiled = crate::sm::lower_to_branches(optimized, Some(effects), has_plug)?;
    crate::sm::verify_program(&compiled)
        .map_err(|e| CompileError::Tree(format!("state-machine verifier failed: {e}")))?;
    compiled.tables.carried = carried.map(str::to_string);

    let mut program = Program::new(rt);
    for name in keep {
        program.keep(name);
    }
    emit_alloc(&mut program);
    let record = program.scratch(12);
    let emitted = crate::emit_sm::emit_program(&mut program, &compiled, effects);

    let tables = if !has_plug
        && compiled.tables.sites.is_empty()
        && compiled.tables.groups.is_empty()
        && compiled.tables.carried.is_none()
    {
        None
    } else {
        let tables_json = compiled.tables.to_runtime_json().to_string();
        let tables_at = program.constant(tables_json.as_bytes());
        Some((tables_at, tables_json.len() as u32))
    };

    let live = compiled.site_live;
    let branches = compiled.branch_live;
    let build = build(&program, &compiled.tables, &live, &branches);
    let plug = has_plug.then(|| (program.constant(build.as_bytes()), build.len() as u32));
    emit_run(
        &mut program,
        plug,
        tables,
        emitted.root_fn,
        emitted.path_scratch,
        record,
    );
    let linked = link(rt, &program, true)?;

    let mut imports: Vec<Import> = rt
        .imports()
        .into_iter()
        .map(|(module, name)| Import {
            module,
            name,
            effects: Vec::new(),
            role: Role::Plug,
        })
        .collect();
    imports.extend(emitted.imported.into_iter().map(|imported| Import {
        module: imported.module,
        name: imported.name,
        effects: imported.effects,
        role: imported.role,
    }));
    Ok(Compiled {
        module: linked.bytes,
        description: Description {
            steps: compiled.tables.groups,
            step_spans: compiled.step_spans,
            sites: compiled.tables.sites,
            site_spans: compiled.site_spans,
            synthetic_sites: compiled.synthetic_sites,
            fails: compiled.tables.fails,
            fail_spans: compiled.fail_spans,
            imports,
            has_plug,
            carried: compiled.tables.carried,
            fingerprint: fingerprint(source, effects, rt.bytes, keep, carried),
            live,
            branches,
            build,
        },
    })
}

/// `run`: install the plug, hand over the tables, decode the input, call root branch `0`, and
/// write the result's record.
fn emit_run(
    program: &mut Program,
    plug_build: Option<(u32, u32)>,
    tables: Option<(u32, u32)>,
    root_fn: u32,
    path_scratch: u32,
    record: u32,
) {
    let install = plug_build.map(|_| program.runtime("rt_plug_install"));
    let set_tables = tables.map(|_| program.runtime("rt_tables"));
    let set_build = plug_build.map(|_| program.runtime("rt_build"));
    let decode = program.runtime("rt_json_decode");
    let encode = program.runtime("rt_json_encode");
    let status = program.runtime("rt_failure_status");
    let text = program.runtime("rt_failure_text");
    let str_ptr = program.runtime("rt_str_ptr");
    let str_len = program.runtime("rt_str_len");
    let entry = program.declare(Signature::new(&[I32, I32], &[I32]));
    // Locals: 0 and 1 the input's text, 2 a handle, 3 the status.
    let mut f = Function::new([(2, I32)]);
    // Each step gives 0 when it fails, which leaves the block.
    f.instruction(&I::Block(BlockType::Empty));
    if let Some(install) = install {
        f.instruction(&I::Call(install));
    }
    if let (Some((ptr, len)), Some(set_build)) = (plug_build, set_build) {
        f.instruction(&I::I32Const(ptr as i32));
        f.instruction(&I::I32Const(len as i32));
        f.instruction(&I::Call(set_build));
    }
    if let (Some((ptr, len)), Some(set_tables)) = (tables, set_tables) {
        f.instruction(&I::I32Const(ptr as i32));
        f.instruction(&I::I32Const(len as i32));
        f.instruction(&I::Call(set_tables));
        f.instruction(&I::I32Eqz);
        f.instruction(&I::BrIf(0));
    }
    f.instruction(&I::LocalGet(0));
    f.instruction(&I::LocalGet(1));
    f.instruction(&I::Call(decode));
    f.instruction(&I::LocalTee(2));
    f.instruction(&I::I32Eqz);
    f.instruction(&I::BrIf(0));
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::I32Const(path_scratch as i32));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::I32Const(0));
    f.instruction(&I::Call(root_fn));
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
    f.instruction(&I::I32Const(record as i32));
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::Call(str_ptr));
    f.instruction(&store(4));
    f.instruction(&I::I32Const(record as i32));
    f.instruction(&I::LocalGet(2));
    f.instruction(&I::Call(str_len));
    f.instruction(&store(8));
    f.instruction(&I::I32Const(record as i32));
    f.instruction(&I::End);
    program.define(entry, f, Some("run"));
}

/// Refuse a program whose shape its durability keys cannot follow: a loop or mapping form with
/// no step around it (its passes would share one key), an effect or a step inside a pure loop
/// (whose passes have no place in the path at all), and a parallel form's body that is not a
/// step of its own (its number is left out of the key, so its step's name must tell it apart).
/// The tables the program makes are checked as well, after it is emitted:
/// [`runtara_durable_keys::check_tables`].
fn check_tree(body: &GExpr) -> Result<(), CompileError> {
    use std::collections::HashSet;

    let refuse = |what: &str| Err(CompileError::Tree(what.to_string()));
    // the loops and mapping forms some step is around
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
                )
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

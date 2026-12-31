// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Linking: a prebuilt runtime module and the functions the compiler emitted become one
//! wasm core module, with one memory and one allocator.
//!
//! The runtime module is taken apart and written again with the program's imports ahead of
//! its functions and the program's functions after them. A runtime function the program does
//! not reach is left out. Function indices change, so every function body is re-encoded.
//!
//! The two halves can also be joined where each would otherwise ask the embedder:
//!
//! - a function the program would import is not imported when the runtime module exports a
//!   function named `module.name` ([`Program::answered`]): the call goes there;
//! - a function the runtime module imports from the module [`RUNTARA`] is the function the
//!   program exports under that name: a runtime module with an entry of its own calls the
//!   program's `run` so;
//! - a function the runtime module exports is exported by the linked module too when the
//!   program asks ([`Program::keep`]);
//! - a function the program imports can be put in the runtime module's function table
//!   ([`Program::handed`]), for a runtime function that is given its index to call through
//!   the table.
//!
//! The method, its limits and its cost are in `docs/linking.md`.

use std::collections::{HashMap, HashSet};
use std::fmt;

use wasm_encoder::reencode::{Error as ReencodeError, Reencode};
use wasm_encoder::{
    CodeSection, ConstExpr, DataCountSection, DataSection, ElementSection, Elements, EntityType,
    ExportKind, ExportSection, Function, FunctionSection, GlobalSection, ImportSection,
    MemorySection, Module, StartSection, TableSection, TypeSection, ValType,
};
use wasmparser::{ElementItems, ExternalKind, Operator, Parser, Payload, TypeRef};

/// The size of a wasm page.
pub const PAGE: u32 = 65_536;

/// In emitted code, a function index at or above this names one of the program's own
/// functions: the index less this base.
const OWN_BASE: u32 = 0x1000_0000;
/// In emitted code, a function index at or above this names a runtime export the program
/// asked for: the index less this base, in the order asked.
const RUNTIME_BASE: u32 = 0x2000_0000;

/// The compiler's own namespace of imports. The program imports from it the two functions
/// that wait for started calls; a runtime module imports from it what the program exports.
pub const RUNTARA: &str = "runtara";

/// Why linking failed.
#[derive(Debug)]
pub enum LinkError {
    /// The runtime module is not a wasm core module this linker can take apart.
    Runtime(String),
    /// The program names a runtime function the module does not export.
    NoSuchExport(String),
    /// A function the program declared was never given a body.
    Undefined(u32),
    /// Emitted code refers to a function that is not there.
    BadFunctionIndex(u32),
    /// Emitted code could not be read back.
    Emitted(String),
    /// A function one half gives the other does not have the parameters and results the
    /// other calls it with: what it is, and the two signatures.
    Signature(String, String, String),
    /// The runtime module imports a function from the compiler's namespace that the program
    /// does not export.
    NoSuchProgramExport(String),
    /// The linked module would export two functions under one name.
    ExportedTwice(String),
    /// The program imports one function twice, with different parameters or results: its
    /// module and name, and the two signatures.
    ImportedTwice(String, String, String),
    /// The program hands a function through the table, and the runtime module has no table
    /// that can take it: why.
    NoTable(String),
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Runtime(why) => write!(f, "the runtime module cannot be linked: {why}"),
            Self::NoSuchExport(name) => {
                write!(f, "the runtime module exports no function `{name}`")
            }
            Self::Undefined(index) => write!(f, "emitted function {index} has no body"),
            Self::BadFunctionIndex(index) => {
                write!(f, "emitted code calls function {index}, which is not there")
            }
            Self::Emitted(why) => write!(f, "emitted code cannot be read back: {why}"),
            Self::Signature(what, has, wanted) => {
                write!(f, "{what} is {has}, and is called as {wanted}")
            }
            Self::NoSuchProgramExport(name) => write!(
                f,
                "the runtime module imports `{RUNTARA}.{name}`, and the program exports no \
                 function `{name}`"
            ),
            Self::ExportedTwice(name) => {
                write!(f, "the linked module would export `{name}` twice")
            }
            Self::ImportedTwice(name, one, other) => {
                write!(f, "the program imports `{name}` as {one} and as {other}")
            }
            Self::NoTable(why) => write!(
                f,
                "the program hands a function through the runtime module's table, and {why}"
            ),
        }
    }
}

impl std::error::Error for LinkError {}

fn runtime_error(e: impl fmt::Display) -> LinkError {
    LinkError::Runtime(e.to_string())
}

/// One function of the runtime module, as far as reaching it goes.
struct RuntimeFunction<'a> {
    body: wasmparser::FunctionBody<'a>,
    /// The functions it calls or takes a reference to.
    callees: Vec<u32>,
    /// Type indices of `call_indirect` / `return_call_indirect` instructions in this body.
    indirect_types: Vec<u32>,
    /// Type indices used by multi-value `block` / `loop` / `if` instructions in this body.
    block_types: Vec<u32>,
}

/// A runtime module taken apart, ready to link programs with.
pub struct Runtime<'a> {
    pub(crate) bytes: &'a [u8],
    types: Option<wasmparser::TypeSectionReader<'a>>,
    /// Whether the type section consists exclusively of plain numeric function types (one per
    /// entry), allowing dead types to be compacted and deduplicated.
    can_compact_types: bool,
    /// The functions the module imports: the module, the name and the type of each.
    imports: Vec<(&'a str, &'a str, u32)>,
    function_imports: u32,
    /// The function types of the module, by type index. `None` for a type that is no
    /// function's, or uses a value type this linker does not write.
    signatures: Vec<Option<Signature>>,
    /// The type of each function the module defines.
    function_types: Vec<u32>,
    tables: Option<wasmparser::TableSectionReader<'a>>,
    memories: Option<wasmparser::MemorySectionReader<'a>>,
    globals: Option<wasmparser::GlobalSectionReader<'a>>,
    /// Functions referenced in global initializers: always kept as pruning roots.
    global_refs: Vec<u32>,
    exports: Vec<wasmparser::Export<'a>>,
    start: Option<u32>,
    elements: Option<wasmparser::ElementSectionReader<'a>>,
    /// The functions element segments name, which a call through the table can reach.
    table_functions: Vec<u32>,
    data_count: Option<u32>,
    functions: Vec<RuntimeFunction<'a>>,
    data: Option<wasmparser::DataSectionReader<'a>>,
    /// The memory's initial size in pages.
    initial_pages: u32,
    type_count: u32,
    /// How many tables the module has, and the initial size of the first.
    table_count: u32,
    table_initial: u64,
}

impl<'a> Runtime<'a> {
    /// Take a runtime module apart.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, LinkError> {
        let mut rt = Runtime {
            bytes,
            types: None,
            can_compact_types: true,
            imports: Vec::new(),
            function_imports: 0,
            signatures: Vec::new(),
            function_types: Vec::new(),
            tables: None,
            memories: None,
            globals: None,
            global_refs: Vec::new(),
            exports: Vec::new(),
            start: None,
            elements: None,
            table_functions: Vec::new(),
            data_count: None,
            functions: Vec::new(),
            data: None,
            initial_pages: 0,
            type_count: 0,
            table_count: 0,
            table_initial: 0,
        };
        for payload in Parser::new(0).parse_all(bytes) {
            match payload.map_err(runtime_error)? {
                Payload::TypeSection(section) => {
                    rt.type_count = section.count();
                    for group in section.clone() {
                        for ty in group.map_err(runtime_error)?.into_types() {
                            rt.signatures.push(match &ty.composite_type.inner {
                                wasmparser::CompositeInnerType::Func(function) => {
                                    Signature::of(function)
                                }
                                _ => None,
                            });
                        }
                    }
                    rt.can_compact_types = rt.signatures.len() == rt.type_count as usize
                        && rt.signatures.iter().all(Option::is_some);
                    rt.types = Some(section);
                }
                Payload::ImportSection(section) => {
                    for import in section.into_imports() {
                        let import = import.map_err(runtime_error)?;
                        match import.ty {
                            TypeRef::Func(ty) => {
                                rt.function_imports += 1;
                                rt.imports.push((import.module, import.name, ty));
                            }
                            other => {
                                return Err(runtime_error(format!(
                                    "it imports `{}.{}`, which is not a function ({other:?})",
                                    import.module, import.name
                                )));
                            }
                        }
                    }
                }
                Payload::FunctionSection(section) => {
                    for ty in section {
                        rt.function_types.push(ty.map_err(runtime_error)?);
                    }
                }
                Payload::TableSection(section) => {
                    rt.table_count = section.count();
                    if let Some(table) = section.clone().into_iter().next() {
                        rt.table_initial = table.map_err(runtime_error)?.ty.initial;
                    }
                    rt.tables = Some(section);
                }
                Payload::MemorySection(section) => {
                    let mut memories = section.clone().into_iter();
                    let memory = memories
                        .next()
                        .ok_or_else(|| runtime_error("it has no memory"))?
                        .map_err(runtime_error)?;
                    if memories.next().is_some() || memory.memory64 {
                        return Err(runtime_error("it must have one 32-bit memory"));
                    }
                    rt.initial_pages = u32::try_from(memory.initial).map_err(runtime_error)?;
                    rt.memories = Some(section);
                }
                Payload::GlobalSection(section) => {
                    for global in section.clone() {
                        let global = global.map_err(runtime_error)?;
                        let mut reader = global.init_expr.get_operators_reader();
                        while !reader.eof() {
                            if let Operator::RefFunc { function_index } =
                                reader.read().map_err(runtime_error)?
                            {
                                rt.global_refs.push(function_index);
                            }
                        }
                    }
                    rt.globals = Some(section);
                }
                Payload::ExportSection(section) => {
                    for export in section {
                        rt.exports.push(export.map_err(runtime_error)?);
                    }
                }
                Payload::StartSection { func, .. } => rt.start = Some(func),
                Payload::ElementSection(section) => {
                    for element in section.clone() {
                        match element.map_err(runtime_error)?.items {
                            ElementItems::Functions(functions) => {
                                for function in functions {
                                    rt.table_functions.push(function.map_err(runtime_error)?);
                                }
                            }
                            ElementItems::Expressions(..) => {
                                return Err(runtime_error(
                                    "an element segment holds expressions, not function indices",
                                ));
                            }
                        }
                    }
                    rt.elements = Some(section);
                }
                Payload::DataCountSection { count, .. } => rt.data_count = Some(count),
                Payload::CodeSectionEntry(body) => {
                    let mut callees = Vec::new();
                    let mut indirect_types = Vec::new();
                    let mut block_types = Vec::new();
                    let mut reader = body.get_operators_reader().map_err(runtime_error)?;
                    while !reader.eof() {
                        match reader.read().map_err(runtime_error)? {
                            Operator::Call { function_index }
                            | Operator::ReturnCall { function_index }
                            | Operator::RefFunc { function_index } => callees.push(function_index),
                            Operator::CallIndirect { type_index, .. }
                            | Operator::ReturnCallIndirect { type_index, .. } => {
                                indirect_types.push(type_index);
                            }
                            Operator::Block {
                                blockty: wasmparser::BlockType::FuncType(ty),
                            }
                            | Operator::Loop {
                                blockty: wasmparser::BlockType::FuncType(ty),
                            }
                            | Operator::If {
                                blockty: wasmparser::BlockType::FuncType(ty),
                            } => {
                                block_types.push(ty);
                            }
                            _ => {}
                        }
                    }
                    rt.functions.push(RuntimeFunction {
                        body,
                        callees,
                        indirect_types,
                        block_types,
                    });
                }
                Payload::DataSection(section) => rt.data = Some(section),
                Payload::Version { .. }
                | Payload::CodeSectionStart { .. }
                | Payload::CustomSection(_)
                | Payload::End(_) => {}
                other => return Err(runtime_error(format!("unexpected section {other:?}"))),
            }
        }
        if rt.memories.is_none() {
            return Err(runtime_error("it has no memory"));
        }
        if rt.functions.len() != rt.function_types.len() {
            return Err(runtime_error("its function and code sections disagree"));
        }
        Ok(rt)
    }

    /// Where a program's constants go: the address just past the runtime's own memory. The
    /// compiler asks before it emits, since emitted code holds these addresses.
    pub fn constants_base(&self) -> u32 {
        self.initial_pages * PAGE
    }

    /// How many functions the module defines.
    pub fn function_count(&self) -> usize {
        self.functions.len()
    }

    /// How many functions the module's table holds: those a call through the table can
    /// reach, which pruning must keep together.
    pub fn table_function_count(&self) -> usize {
        let mut functions = self.table_functions.clone();
        functions.sort_unstable();
        functions.dedup();
        functions.len()
    }

    /// The module's size in bytes.
    pub fn size(&self) -> usize {
        self.bytes.len()
    }

    /// Whether the module exports a function under `name`.
    pub fn exports_function(&self, name: &str) -> bool {
        self.exported_function(name).is_some()
    }

    /// The functions the module itself imports of the embedder, as module and name: what a
    /// plug needs. What it imports from [`RUNTARA`] is the program's, and is not among them.
    pub fn imports(&self) -> Vec<(String, String)> {
        self.imports
            .iter()
            .filter(|(module, _, _)| *module != RUNTARA)
            .map(|(module, name, _)| (module.to_string(), name.to_string()))
            .collect()
    }

    /// The parameters and results of a function, by its index.
    fn signature(&self, function: u32) -> Option<&Signature> {
        let ty = match function.checked_sub(self.function_imports) {
            None => self.imports.get(function as usize)?.2,
            Some(defined) => *self.function_types.get(defined as usize)?,
        };
        self.signatures.get(ty as usize)?.as_ref()
    }

    /// The index of an exported function.
    fn exported_function(&self, name: &str) -> Option<u32> {
        self.exports
            .iter()
            .find(|e| e.name == name && e.kind == ExternalKind::Func)
            .map(|e| e.index)
    }
}

/// A function's parameters and results.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Signature {
    pub params: Vec<ValType>,
    pub results: Vec<ValType>,
}

impl Signature {
    pub fn new(params: &[ValType], results: &[ValType]) -> Self {
        Self {
            params: params.to_vec(),
            results: results.to_vec(),
        }
    }

    /// A function type of a runtime module, when it is made of numbers only.
    fn of(function: &wasmparser::FuncType) -> Option<Self> {
        let number = |ty: &wasmparser::ValType| match ty {
            wasmparser::ValType::I32 => Some(ValType::I32),
            wasmparser::ValType::I64 => Some(ValType::I64),
            wasmparser::ValType::F32 => Some(ValType::F32),
            wasmparser::ValType::F64 => Some(ValType::F64),
            _ => None,
        };
        Some(Self {
            params: function
                .params()
                .iter()
                .map(number)
                .collect::<Option<_>>()?,
            results: function
                .results()
                .iter()
                .map(number)
                .collect::<Option<_>>()?,
        })
    }
}

impl fmt::Display for Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} -> {:?}", self.params, self.results)
    }
}

struct Emitted {
    signature: Signature,
    body: Option<Function>,
    export: Option<String>,
}

/// What the compiler emitted for one program: its imports, its functions and its constants.
///
/// Emitted code calls a function by the index this gives for it ([`Program::import`],
/// [`Program::runtime`], [`Program::declare`]); linking puts the final index in its place.
pub struct Program {
    imports: Vec<(String, String, Signature)>,
    /// The runtime exports the program calls, and for one that answers what would have been
    /// an import, the signature it is called with.
    runtime: Vec<(String, Option<Signature>)>,
    /// The names of the functions the runtime module exports.
    runtime_exports: HashSet<String>,
    /// The runtime exports the linked module is to export too.
    kept: Vec<String>,
    /// The imports handed through the table, in the order of their places in it.
    handed: Vec<u32>,
    /// The first place in the table past the runtime module's own.
    table_base: u32,
    /// An import asked for twice with two signatures: reported when the program is linked.
    imported_twice: Option<(String, Signature, Signature)>,
    functions: Vec<Emitted>,
    constants_base: u32,
    /// Total bytes reserved past `constants_base` (constants + zero-initialized scratch).
    next_offset: u32,
    /// Deduplication map for constant byte slices (`bytes -> absolute address`).
    constant_offsets: HashMap<Vec<u8>, u32>,
    /// Contiguous constant byte segments (`(offset_from_constants_base, bytes)`). Scratch
    /// allocations advance `next_offset` without adding zero bytes here, relying on wasm
    /// linear memory being zero-initialized.
    segments: Vec<(u32, Vec<u8>)>,
}

impl Program {
    /// A program to link with `runtime`.
    pub fn new(runtime: &Runtime<'_>) -> Self {
        Self {
            imports: Vec::new(),
            runtime: Vec::new(),
            runtime_exports: runtime
                .exports
                .iter()
                .filter(|export| export.kind == ExternalKind::Func)
                .map(|export| export.name.to_string())
                .collect(),
            kept: Vec::new(),
            handed: Vec::new(),
            table_base: u32::try_from(runtime.table_initial).unwrap_or(u32::MAX),
            imported_twice: None,
            functions: Vec::new(),
            constants_base: runtime.constants_base(),
            next_offset: 0,
            constant_offsets: HashMap::new(),
            segments: Vec::new(),
        }
    }

    /// A function the linked module imports. Gives the index to call it by. A function asked
    /// for again, under the same module and name, is imported once.
    pub fn import(&mut self, module: &str, name: &str, signature: Signature) -> u32 {
        if let Some(at) = self
            .imports
            .iter()
            .position(|(m, n, _)| m == module && n == name)
        {
            if self.imports[at].2 != signature && self.imported_twice.is_none() {
                self.imported_twice = Some((
                    format!("{module}.{name}"),
                    self.imports[at].2.clone(),
                    signature,
                ));
            }
            return at as u32;
        }
        self.imports
            .push((module.to_string(), name.to_string(), signature));
        self.imports.len() as u32 - 1
    }

    /// A function the linked module imports and holds in the runtime module's function
    /// table. Gives its index in the table: a number emitted code passes to a runtime
    /// function, which calls the import through the table (`call_indirect`, or in Rust a
    /// function pointer). So a runtime module built once calls an import it was not built
    /// with. A function handed again has the place it had.
    ///
    /// The places are past the runtime module's own, in the order asked. Linking fails when
    /// the runtime module has no table to add them to.
    pub fn handed(&mut self, module: &str, name: &str, signature: Signature) -> u32 {
        let import = self.import(module, name, signature);
        let place = match self.handed.iter().position(|handed| *handed == import) {
            Some(place) => place,
            None => {
                self.handed.push(import);
                self.handed.len() - 1
            }
        };
        self.table_base + place as u32
    }

    /// A function the runtime module exports. Gives the index to call it by.
    pub fn runtime(&mut self, export: &str) -> u32 {
        let at = match self.runtime.iter().position(|(name, _)| name == export) {
            Some(at) => at,
            None => {
                self.runtime.push((export.to_string(), None));
                self.runtime.len() - 1
            }
        };
        RUNTIME_BASE + at as u32
    }

    /// A function the program would import as `module` and `name`, when the runtime module
    /// answers it itself: it exports a function named `module.name`. Gives the index to
    /// call that function by. `None` when the runtime module has no such export: the
    /// function is then the embedder's, and is imported ([`Program::import`]).
    ///
    /// Linking fails when the export does not have `signature`.
    pub fn answered(&mut self, module: &str, name: &str, signature: &Signature) -> Option<u32> {
        let export = format!("{module}.{name}");
        if !self.runtime_exports.contains(&export) {
            return None;
        }
        let index = self.runtime(&export);
        self.runtime[(index - RUNTIME_BASE) as usize].1 = Some(signature.clone());
        Some(index)
    }

    /// A function the runtime module exports that the linked module is to export too, under
    /// the same name: an entry of the embedder's own, or what its host calls in the module.
    /// It is kept with everything it reaches.
    pub fn keep(&mut self, export: &str) {
        if !self.kept.iter().any(|name| name == export) {
            self.kept.push(export.to_string());
        }
    }

    /// A function of the program's own, to be given a body by [`Program::define`]. Gives the
    /// index to call it by, so functions can call one another.
    pub fn declare(&mut self, signature: Signature) -> u32 {
        self.functions.push(Emitted {
            signature,
            body: None,
            export: None,
        });
        OWN_BASE + self.functions.len() as u32 - 1
    }

    /// The body of a declared function, and the name the linked module exports it under.
    /// What the program has defined so far, as bytes that change exactly when it does: the
    /// imports and runtime exports it calls, in the order of the indices its code uses, each
    /// function's code, and its constants.
    pub fn defined(&self) -> Vec<u8> {
        use wasm_encoder::Encode;
        let mut out = Vec::new();
        let text = |out: &mut Vec<u8>, t: &str| {
            out.extend((t.len() as u64).to_le_bytes());
            out.extend(t.as_bytes());
        };
        for (module, name, signature) in &self.imports {
            text(&mut out, module);
            text(&mut out, name);
            text(&mut out, &format!("{signature:?}"));
        }
        for (name, signature) in &self.runtime {
            text(&mut out, name);
            text(&mut out, &format!("{signature:?}"));
        }
        for function in &self.functions {
            text(&mut out, &format!("{:?}", function.signature));
            let mut code = Vec::new();
            if let Some(body) = &function.body {
                body.encode(&mut code);
            }
            out.extend((code.len() as u64).to_le_bytes());
            out.extend(code);
        }
        for (offset, bytes) in &self.segments {
            out.extend(offset.to_le_bytes());
            out.extend((bytes.len() as u64).to_le_bytes());
            out.extend(bytes);
        }
        out
    }

    pub fn define(&mut self, function: u32, body: Function, export: Option<&str>) {
        let emitted = &mut self.functions[(function - OWN_BASE) as usize];
        emitted.body = Some(body);
        emitted.export = export.map(str::to_string);
    }

    /// Bytes the program reads, such as a literal's text. Identical byte slices share one
    /// address. Gives their address.
    pub fn constant(&mut self, bytes: &[u8]) -> u32 {
        if bytes.is_empty() {
            return self.constants_base;
        }
        if let Some(&address) = self.constant_offsets.get(bytes) {
            return address;
        }
        let offset = self.next_offset;
        let address = self.constants_base + offset;
        self.next_offset += bytes.len() as u32;
        if let Some((seg_offset, seg_bytes)) = self.segments.last_mut()
            && *seg_offset + seg_bytes.len() as u32 == offset
        {
            seg_bytes.extend_from_slice(bytes);
        } else {
            self.segments.push((offset, bytes.to_vec()));
        }
        self.constant_offsets.insert(bytes.to_vec(), address);
        address
    }

    /// Zeroed memory the program writes, such as the arguments of a call, aligned to 8
    /// bytes. Gives its address without emitting zero bytes into the module's data section.
    pub fn scratch(&mut self, len: u32) -> u32 {
        self.next_offset = (self.next_offset + 7) & !7;
        let address = self.constants_base + self.next_offset;
        self.next_offset += len;
        address
    }
}

/// A linked module and what linking did.
pub struct Linked {
    /// The wasm core module.
    pub bytes: Vec<u8>,
    /// How many functions the runtime module defines.
    pub runtime_functions: usize,
    /// How many of them the linked module keeps.
    pub kept_functions: usize,
    /// How many functions the program added.
    pub program_functions: usize,
    /// The bytes of the kept runtime functions' bodies, as written.
    pub runtime_code_bytes: usize,
    /// The bytes of the program's function bodies, as written.
    pub program_code_bytes: usize,
    /// The bytes of the runtime's data segments.
    pub runtime_data_bytes: usize,
}

/// Re-encodes function bodies with their function and type indices replaced.
struct Remap<F, T>
where
    F: FnMut(u32) -> Result<u32, LinkError>,
    T: FnMut(u32) -> Result<u32, LinkError>,
{
    function: F,
    ty: T,
}

impl<F, T> Reencode for Remap<F, T>
where
    F: FnMut(u32) -> Result<u32, LinkError>,
    T: FnMut(u32) -> Result<u32, LinkError>,
{
    type Error = LinkError;

    fn function_index(&mut self, index: u32) -> Result<u32, ReencodeError<LinkError>> {
        (self.function)(index).map_err(ReencodeError::UserError)
    }

    fn type_index(&mut self, ty: u32) -> Result<u32, ReencodeError<LinkError>> {
        (self.ty)(ty).map_err(ReencodeError::UserError)
    }
}

fn reencode_error(e: ReencodeError<LinkError>) -> LinkError {
    match e {
        ReencodeError::UserError(e) => e,
        other => LinkError::Runtime(other.to_string()),
    }
}

/// That a function one half gives the other is called as it is declared.
fn check_signature(
    what: impl Fn() -> String,
    has: Option<&Signature>,
    called_as: &Signature,
) -> Result<(), LinkError> {
    match has {
        Some(has) if has == called_as => Ok(()),
        Some(has) => Err(LinkError::Signature(
            what(),
            has.to_string(),
            called_as.to_string(),
        )),
        None => Err(LinkError::Signature(
            what(),
            "of a type that is not numbers only".to_string(),
            called_as.to_string(),
        )),
    }
}

/// Link `program` with `runtime`. With `prune`, runtime functions the program cannot reach
/// are left out.
pub fn link(runtime: &Runtime<'_>, program: &Program, prune: bool) -> Result<Linked, LinkError> {
    if let Some((name, one, other)) = &program.imported_twice {
        return Err(LinkError::ImportedTwice(
            name.clone(),
            one.to_string(),
            other.to_string(),
        ));
    }
    if !program.handed.is_empty() {
        if runtime.table_count != 1 {
            return Err(LinkError::NoTable(format!(
                "it has {} tables, not one",
                runtime.table_count
            )));
        }
        if u32::try_from(runtime.table_initial).is_err() {
            return Err(LinkError::NoTable("its table is too large".to_string()));
        }
    }
    let rt_imports = runtime.function_imports;
    let rt_defined = runtime.functions.len() as u32;

    // What the program reaches in the runtime.
    let mut wanted = Vec::new();
    for (name, called_as) in &program.runtime {
        let function = runtime
            .exported_function(name)
            .ok_or_else(|| LinkError::NoSuchExport(name.clone()))?;
        if let Some(called_as) = called_as {
            check_signature(
                || format!("the runtime module's export `{name}`"),
                runtime.signature(function),
                called_as,
            )?;
        }
        wanted.push(function);
    }
    // What the linked module exports of the runtime's own.
    let mut kept_exports = Vec::new();
    for name in &program.kept {
        let function = runtime
            .exported_function(name)
            .ok_or_else(|| LinkError::NoSuchExport(name.clone()))?;
        if program
            .functions
            .iter()
            .any(|own| own.export.as_deref() == Some(name))
        {
            return Err(LinkError::ExportedTwice(name.clone()));
        }
        kept_exports.push((name.as_str(), function));
    }
    // What the runtime module imports of the program: the function the program exports
    // under the import's name, for each import from the compiler's namespace.
    let mut from_program: HashMap<u32, u32> = HashMap::new();
    for (index, (module, name, _)) in runtime.imports.iter().enumerate() {
        if *module != RUNTARA {
            continue;
        }
        let own = program
            .functions
            .iter()
            .position(|own| own.export.as_deref() == Some(name))
            .ok_or_else(|| LinkError::NoSuchProgramExport(name.to_string()))?;
        check_signature(
            || format!("the program's `{name}`"),
            Some(&program.functions[own].signature),
            runtime.signature(index as u32).ok_or_else(|| {
                runtime_error(format!(
                    "its import `{RUNTARA}.{name}` has no plain signature"
                ))
            })?,
        )?;
        from_program.insert(index as u32, own as u32);
    }
    let mut keep = vec![!prune; rt_defined as usize];
    if prune {
        // Index table functions by structural signature so a reached `call_indirect` only
        // retains table entries whose type can legally match it.
        let mut table_by_sig: HashMap<Option<Signature>, Vec<u32>> = HashMap::new();
        for &func in &runtime.table_functions {
            table_by_sig
                .entry(runtime.signature(func).cloned())
                .or_default()
                .push(func);
        }
        let mut reached_indirect_sigs: HashSet<Option<Signature>> = HashSet::new();
        let mut pending: Vec<u32> = wanted.clone();
        pending.extend(kept_exports.iter().map(|(_, function)| *function));
        pending.extend(runtime.start);
        pending.extend(&runtime.global_refs);
        while let Some(index) = pending.pop() {
            let Some(defined) = index.checked_sub(rt_imports) else {
                continue; // an import: nothing to walk
            };
            let Some(function) = runtime.functions.get(defined as usize) else {
                return Err(runtime_error(format!(
                    "it calls function {index}, which is not there"
                )));
            };
            if std::mem::replace(&mut keep[defined as usize], true) {
                continue;
            }
            pending.extend(&function.callees);
            for &ty in &function.indirect_types {
                let sig = runtime.signatures.get(ty as usize).cloned().flatten();
                if reached_indirect_sigs.insert(sig.clone())
                    && let Some(entries) = table_by_sig.get(&sig)
                {
                    pending.extend(entries);
                }
            }
        }
    }

    // The linked module's functions: the runtime's imports of the embedder, the program's
    // imports, the runtime's kept functions, a stub if the table needs one, the program's
    // functions. What the runtime imports of the program is one of the last.
    let program_imports = program.imports.len() as u32;
    let mut new_index: HashMap<u32, u32> = HashMap::new();
    let mut next = 0;
    for i in 0..rt_imports {
        if !from_program.contains_key(&i) {
            new_index.insert(i, next);
            next += 1;
        }
    }
    let kept_imports = next;
    next += program_imports;
    for defined in 0..rt_defined {
        if keep[defined as usize] {
            new_index.insert(rt_imports + defined, next);
            next += 1;
        }
    }
    let kept_functions = (next - kept_imports - program_imports) as usize;
    // A table entry for a function that was left out: nothing reaches it, but the table's
    // layout must not change, so it holds a function that traps.
    let needs_stub = runtime
        .table_functions
        .iter()
        .any(|f| !new_index.contains_key(f));
    let stub = needs_stub.then(|| {
        next += 1;
        next - 1
    });
    let own_base = next;
    let own_count = program.functions.len() as u32;
    for (import, own) in &from_program {
        new_index.insert(*import, own_base + own);
    }

    let map_runtime = |index: u32| -> Result<u32, LinkError> {
        match (new_index.get(&index), stub) {
            (Some(new), _) => Ok(*new),
            (None, Some(stub)) => Ok(stub),
            (None, None) => Err(runtime_error(format!(
                "function {index} was left out but is used"
            ))),
        }
    };
    let map_emitted = |index: u32| -> Result<u32, LinkError> {
        if index >= RUNTIME_BASE {
            let old = wanted
                .get((index - RUNTIME_BASE) as usize)
                .ok_or(LinkError::BadFunctionIndex(index))?;
            map_runtime(*old)
        } else if index >= OWN_BASE {
            let own = index - OWN_BASE;
            (own < own_count)
                .then_some(own_base + own)
                .ok_or(LinkError::BadFunctionIndex(index))
        } else if index < program_imports {
            Ok(kept_imports + index)
        } else {
            Err(LinkError::BadFunctionIndex(index))
        }
    };

    let mut module = Module::new();

    // Types: compact and deduplicate runtime types referenced by kept imports/functions,
    // and reuse matching signatures for program imports, functions, and the trap stub.
    let mut types = TypeSection::new();
    let mut sig_to_type: HashMap<Signature, u32> = HashMap::new();
    let mut type_map: Vec<u32> = vec![u32::MAX; runtime.type_count as usize];
    let mut next_type: u32 = 0;

    if runtime.can_compact_types {
        let mut used_types = vec![false; runtime.type_count as usize];
        for (index, (_, _, ty)) in runtime.imports.iter().enumerate() {
            if !from_program.contains_key(&(index as u32)) {
                used_types[*ty as usize] = true;
            }
        }
        for (defined, function) in runtime.functions.iter().enumerate() {
            if keep[defined] {
                used_types[runtime.function_types[defined] as usize] = true;
                for &ty in &function.indirect_types {
                    used_types[ty as usize] = true;
                }
                for &ty in &function.block_types {
                    used_types[ty as usize] = true;
                }
            }
        }
        for (old_ty, used) in used_types.into_iter().enumerate() {
            if !used {
                continue;
            }
            let sig = runtime.signatures[old_ty]
                .as_ref()
                .expect("checked in can_compact_types");
            let new_ty = if let Some(&existing) = sig_to_type.get(sig) {
                existing
            } else {
                types
                    .ty()
                    .function(sig.params.iter().copied(), sig.results.iter().copied());
                let assigned = next_type;
                next_type += 1;
                sig_to_type.insert(sig.clone(), assigned);
                assigned
            };
            type_map[old_ty] = new_ty;
        }
    } else {
        let mut identity_remap = Remap {
            function: &map_runtime,
            ty: Ok,
        };
        if let Some(section) = runtime.types.clone() {
            identity_remap
                .parse_type_section(&mut types, section)
                .map_err(reencode_error)?;
        }
        for (old_ty, sig) in runtime.signatures.iter().enumerate() {
            type_map[old_ty] = old_ty as u32;
            if let Some(sig) = sig {
                sig_to_type.entry(sig.clone()).or_insert(old_ty as u32);
            }
        }
        next_type = runtime.type_count;
    }

    let mut type_of = |signature: &Signature, types: &mut TypeSection| -> u32 {
        if let Some(&ty) = sig_to_type.get(signature) {
            return ty;
        }
        types.ty().function(
            signature.params.iter().copied(),
            signature.results.iter().copied(),
        );
        let assigned = next_type;
        next_type += 1;
        sig_to_type.insert(signature.clone(), assigned);
        assigned
    };
    let mut import_types = Vec::new();
    for (_, _, signature) in &program.imports {
        import_types.push(type_of(signature, &mut types));
    }
    let mut own_types = Vec::new();
    for function in &program.functions {
        own_types.push(type_of(&function.signature, &mut types));
    }
    let no_signature = Signature::new(&[], &[]);
    let stub_type = stub.map(|_| type_of(&no_signature, &mut types));
    module.section(&types);

    let map_type = |ty: u32| -> Result<u32, LinkError> {
        type_map
            .get(ty as usize)
            .copied()
            .filter(|&mapped| mapped != u32::MAX)
            .ok_or_else(|| runtime_error(format!("type {ty} was left out but is used")))
    };
    let mut remap = Remap {
        function: map_runtime,
        ty: map_type,
    };

    let mut imports = ImportSection::new();
    for (index, (module_name, name, ty)) in runtime.imports.iter().enumerate() {
        if !from_program.contains_key(&(index as u32)) {
            imports.import(module_name, name, EntityType::Function(map_type(*ty)?));
        }
    }
    for ((module_name, name, _), ty) in program.imports.iter().zip(&import_types) {
        imports.import(module_name, name, EntityType::Function(*ty));
    }
    if !imports.is_empty() {
        module.section(&imports);
    }

    let mut functions = FunctionSection::new();
    for (defined, ty) in runtime.function_types.iter().enumerate() {
        if keep[defined] {
            functions.function(map_type(*ty)?);
        }
    }
    if let Some(ty) = stub_type {
        functions.function(ty);
    }
    for ty in &own_types {
        functions.function(*ty);
    }
    module.section(&functions);

    if let Some(section) = runtime.tables.clone() {
        let mut tables = TableSection::new();
        if program.handed.is_empty() {
            remap
                .parse_table_section(&mut tables, section)
                .map_err(reencode_error)?;
        } else {
            // The table grows by the functions the program hands through it, which sit just
            // past the runtime's own.
            for table in section {
                let table = table.map_err(runtime_error)?;
                if !matches!(table.init, wasmparser::TableInit::RefNull) {
                    return Err(LinkError::NoTable(
                        "its table starts with an expression's value".to_string(),
                    ));
                }
                let mut ty = remap.table_type(table.ty).map_err(reencode_error)?;
                if ty.element_type != wasm_encoder::RefType::FUNCREF {
                    return Err(LinkError::NoTable(
                        "its table does not hold functions".to_string(),
                    ));
                }
                ty.minimum += program.handed.len() as u64;
                ty.maximum = ty.maximum.map(|max| max.max(ty.minimum));
                tables.table(ty);
            }
        }
        module.section(&tables);
    }

    // The memory grows by the pages the program's constants and scratch take, which sit just
    // past the runtime's own memory.
    let constant_pages = program.next_offset.div_ceil(PAGE);
    let mut memories = MemorySection::new();
    for memory in runtime.memories.clone().expect("checked when parsed") {
        let mut ty = remap
            .memory_type(memory.map_err(runtime_error)?)
            .map_err(reencode_error)?;
        ty.minimum += u64::from(constant_pages);
        ty.maximum = ty.maximum.map(|max| max.max(ty.minimum));
        memories.memory(ty);
    }
    module.section(&memories);

    if let Some(section) = runtime.globals.clone() {
        let mut globals = GlobalSection::new();
        remap
            .parse_global_section(&mut globals, section)
            .map_err(reencode_error)?;
        module.section(&globals);
    }

    // Exports: the memory, what the program asked to keep of the runtime's, and what the
    // program exports. The runtime's other function exports are for the program, not for
    // the embedder, and are not kept.
    let mut exports = ExportSection::new();
    for export in &runtime.exports {
        if export.kind == ExternalKind::Memory {
            exports.export(export.name, ExportKind::Memory, export.index);
        }
    }
    for (name, function) in &kept_exports {
        exports.export(name, ExportKind::Func, (remap.function)(*function)?);
    }
    for (own, function) in program.functions.iter().enumerate() {
        if let Some(name) = &function.export {
            exports.export(name, ExportKind::Func, own_base + own as u32);
        }
    }
    module.section(&exports);

    if let Some(start) = runtime.start {
        module.section(&StartSection {
            function_index: (remap.function)(start)?,
        });
    }

    let mut elements = ElementSection::new();
    if let Some(section) = runtime.elements.clone() {
        remap
            .parse_element_section(&mut elements, section)
            .map_err(reencode_error)?;
    }
    if !program.handed.is_empty() {
        let functions: Vec<u32> = program
            .handed
            .iter()
            .map(|import| kept_imports + import)
            .collect();
        elements.active(
            None,
            &ConstExpr::i32_const(program.table_base as i32),
            Elements::Functions(functions.into()),
        );
    }
    if !elements.is_empty() {
        module.section(&elements);
    }

    if let Some(count) = runtime.data_count {
        module.section(&DataCountSection {
            count: count + program.segments.len() as u32,
        });
    }

    let mut code = CodeSection::new();
    let mut runtime_code_bytes = 0;
    for (defined, function) in runtime.functions.iter().enumerate() {
        if keep[defined] {
            let before = code.byte_len();
            remap
                .parse_function_body(&mut code, function.body.clone())
                .map_err(reencode_error)?;
            runtime_code_bytes += code.byte_len() - before;
        }
    }
    if stub.is_some() {
        let mut trap = Function::new([]);
        trap.instruction(&wasm_encoder::Instruction::Unreachable);
        trap.instruction(&wasm_encoder::Instruction::End);
        code.function(&trap);
    }
    let mut emitted = Remap {
        function: map_emitted,
        ty: Ok,
    };
    let mut program_code_bytes = 0;
    for (own, function) in program.functions.iter().enumerate() {
        let body = function
            .body
            .clone()
            .ok_or(LinkError::Undefined(own as u32))?
            .into_raw_body();
        let reader = wasmparser::BinaryReader::new(&body, 0);
        let body = wasmparser::FunctionBody::new(reader);
        let before = code.byte_len();
        emitted
            .parse_function_body(&mut code, body)
            .map_err(|e| match e {
                ReencodeError::UserError(e) => e,
                other => LinkError::Emitted(other.to_string()),
            })?;
        program_code_bytes += code.byte_len() - before;
    }
    module.section(&code);

    let mut data = DataSection::new();
    let mut runtime_data_bytes = 0;
    if let Some(section) = runtime.data.clone() {
        for segment in section.clone() {
            runtime_data_bytes += segment.map_err(runtime_error)?.data.len();
        }
        remap
            .parse_data_section(&mut data, section)
            .map_err(reencode_error)?;
    }
    for (offset, bytes) in &program.segments {
        data.active(
            0,
            &ConstExpr::i32_const((program.constants_base + offset) as i32),
            bytes.iter().copied(),
        );
    }
    if !data.is_empty() {
        module.section(&data);
    }

    Ok(Linked {
        bytes: module.finish(),
        runtime_functions: runtime.functions.len(),
        kept_functions,
        program_functions: program.functions.len(),
        runtime_code_bytes,
        program_code_bytes,
        runtime_data_bytes,
    })
}

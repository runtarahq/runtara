// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The plain runtime module as built for `wasm32-unknown-unknown`: what it imports and
//! exports, and that the runtime behaves in wasm as it does on the host.

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use runtara_lisp_rt::ops::Op;
use runtara_lisp_rt::value::{self, RValue};
use runtara_rt_plain::{OPERATOR_EXPORTS, RUNTIME_EXPORTS};
use wasmtime::{Engine, Instance, Memory, Module, Store};

/// The module's bytes, built once for all the tests.
fn module_bytes() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let status = Command::new(cargo)
            .current_dir(&workspace)
            .args(["build", "--locked", "-p", "runtara-rt-plain"])
            .args([
                "--target",
                "wasm32-unknown-unknown",
                "--profile",
                "wasm-release",
            ])
            .status()
            .expect("run cargo");
        assert!(status.success(), "the runtime module failed to build");
        let path: PathBuf =
            workspace.join("target/wasm32-unknown-unknown/wasm-release/runtara_rt_plain.wasm");
        std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    })
}

#[test]
fn the_module_has_no_imports() {
    let mut imports = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(module_bytes()) {
        if let wasmparser::Payload::ImportSection(section) = payload.unwrap() {
            for import in section.into_imports() {
                let import = import.unwrap();
                imports.push(format!("{}.{}", import.module, import.name));
            }
        }
    }
    assert!(imports.is_empty(), "the module imports {imports:?}");
}

/// The module's exports: the functions, and everything else.
fn exports() -> (BTreeSet<String>, BTreeSet<String>) {
    let (mut functions, mut others) = (BTreeSet::new(), BTreeSet::new());
    for payload in wasmparser::Parser::new(0).parse_all(module_bytes()) {
        if let wasmparser::Payload::ExportSection(section) = payload.unwrap() {
            for export in section {
                let export = export.unwrap();
                match export.kind {
                    wasmparser::ExternalKind::Func => functions.insert(export.name.to_string()),
                    _ => others.insert(export.name.to_string()),
                };
            }
        }
    }
    (functions, others)
}

#[test]
fn the_module_exports_every_operator_and_the_rest_of_the_runtime() {
    let (functions, others) = exports();
    assert_eq!(OPERATOR_EXPORTS.len(), Op::ALL.len());
    let wanted: BTreeSet<String> = OPERATOR_EXPORTS
        .iter()
        .chain(RUNTIME_EXPORTS)
        .map(|name| name.to_string())
        .collect();
    let missing: Vec<_> = wanted.difference(&functions).collect();
    assert!(missing.is_empty(), "not exported: {missing:?}");
    let unlisted: Vec<_> = functions.difference(&wanted).collect();
    assert!(
        unlisted.is_empty(),
        "exported but not listed by the runtime: {unlisted:?}"
    );
    assert!(others.contains("memory"), "{others:?}");
}

/// The module instantiated, with the calls a compiled program makes.
struct Runtime {
    store: Store<()>,
    instance: Instance,
    memory: Memory,
}

impl Runtime {
    fn new() -> Self {
        let engine = Engine::default();
        let module = Module::new(&engine, module_bytes()).expect("a valid module");
        let mut store = Store::new(&engine, ());
        // No imports are given: instantiation proves none are needed.
        let instance = Instance::new(&mut store, &module, &[]).expect("instantiates alone");
        let memory = instance.get_memory(&mut store, "memory").expect("a memory");
        Self {
            store,
            instance,
            memory,
        }
    }

    /// Bytes copied into the module's memory: where they are, and how many.
    fn write(&mut self, bytes: &[u8]) -> (u32, u32) {
        let alloc = self
            .instance
            .get_typed_func::<u32, u32>(&mut self.store, "rt_alloc")
            .unwrap();
        let len = bytes.len() as u32;
        let ptr = alloc.call(&mut self.store, len).unwrap();
        self.memory
            .write(&mut self.store, ptr as usize, bytes)
            .unwrap();
        (ptr, len)
    }

    /// A call of an export that takes a pointer and a length and gives a handle.
    fn with_bytes(&mut self, export: &str, bytes: &[u8]) -> u32 {
        let (ptr, len) = self.write(bytes);
        let function = self
            .instance
            .get_typed_func::<(u32, u32), u32>(&mut self.store, export)
            .unwrap();
        function.call(&mut self.store, (ptr, len)).unwrap()
    }

    /// A call of an export that takes handles: a pointer to them and how many there are.
    fn with_handles(&mut self, export: &str, handles: &[u32]) -> u32 {
        let bytes: Vec<u8> = handles.iter().flat_map(|h| h.to_le_bytes()).collect();
        let (ptr, _) = self.write(&bytes);
        let function = self
            .instance
            .get_typed_func::<(u32, u32), u32>(&mut self.store, export)
            .unwrap();
        function
            .call(&mut self.store, (ptr, handles.len() as u32))
            .unwrap()
    }

    fn unary(&mut self, export: &str, handle: u32) -> u32 {
        let function = self
            .instance
            .get_typed_func::<u32, u32>(&mut self.store, export)
            .unwrap();
        function.call(&mut self.store, handle).unwrap()
    }

    /// The text of a string value.
    fn text(&mut self, handle: u32) -> String {
        let ptr = self.unary("rt_str_ptr", handle) as usize;
        let len = self.unary("rt_str_len", handle) as usize;
        let mut bytes = vec![0; len];
        self.memory.read(&self.store, ptr, &mut bytes).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    /// Why the last call refused.
    fn error(&mut self) -> Option<String> {
        let function = self
            .instance
            .get_typed_func::<(), u32>(&mut self.store, "rt_error")
            .unwrap();
        match function.call(&mut self.store, ()).unwrap() {
            0 => None,
            handle => Some(self.text(handle)),
        }
    }

    fn scope(&mut self, export: &str) {
        let function = self
            .instance
            .get_typed_func::<(), ()>(&mut self.store, export)
            .unwrap();
        function.call(&mut self.store, ()).unwrap();
    }

    /// A value's exact encoding, or `None` for a refusal.
    fn exact(&mut self, handle: u32) -> Option<String> {
        if handle == 0 {
            return None;
        }
        let encoded = self.unary("rt_exact_encode", handle);
        Some(self.text(encoded))
    }
}

#[test]
fn an_operator_runs_in_the_module() {
    let mut rt = Runtime::new();
    let two = rt.with_bytes("rt_json_literal", b"2");
    let three = rt.with_bytes("rt_json_literal", b"3");
    let sum = rt.with_handles("rt_op_add", &[two, three]);
    let json = rt.unary("rt_json_encode", sum);
    assert_eq!(rt.text(json), "5");

    let zero = rt.with_bytes("rt_json_literal", b"0");
    assert_eq!(rt.with_handles("rt_op_div", &[two, zero]), 0);
    assert_eq!(rt.error().as_deref(), Some("division by zero"));
    assert_eq!(rt.error(), None);
}

#[test]
fn time_zones_come_with_the_module() {
    // The module has no imports, so the time-zone data must be inside it.
    let mut rt = Runtime::new();
    let instant = rt.with_bytes("rt_json_literal", b"1705314600000");
    let zone = rt.with_bytes("rt_str", b"Europe/Warsaw");
    let text = rt.with_handles("rt_op_time_format_iso", &[instant, zone]);
    assert_eq!(rt.text(text), "2024-01-15T11:30:00.000+01:00");
    // Across the spring change of clocks, a day is 23 hours.
    let before = rt.with_bytes("rt_json_literal", b"1711796400000");
    let one = rt.with_bytes("rt_json_literal", b"1");
    let days = rt.with_bytes("rt_str", b"days");
    let next = rt.with_handles("rt_op_time_plus", &[before, one, days, zone]);
    let json = rt.unary("rt_json_encode", next);
    assert_eq!(
        rt.text(json),
        (1_711_796_400_000_i64 + 23 * 3_600_000).to_string()
    );
}

#[test]
fn a_scope_per_iteration_keeps_the_modules_memory_from_growing() {
    let mut rt = Runtime::new();
    let mut acc = rt.with_bytes("rt_json_literal", b"0");
    let one = rt.with_bytes("rt_json_literal", b"1");
    let pages_before = rt.memory.size(&rt.store);
    for _ in 0..20_000 {
        rt.scope("rt_scope_enter");
        let filler = rt.with_bytes("rt_str", &[b'x'; 512]);
        let _ = rt.with_handles("rt_op_str", &[filler, filler]);
        let next = rt.with_handles("rt_op_add", &[acc, one]);
        let leave = rt
            .instance
            .get_typed_func::<(u32, u32), i32>(&mut rt.store, "rt_scope_leave")
            .unwrap();
        let (ptr, len) = rt.write(&next.to_le_bytes());
        assert_eq!(leave.call(&mut rt.store, (ptr, len / 4)).unwrap(), 1);
        rt.unary_void("rt_release", acc);
        acc = next;
    }
    let json = rt.unary("rt_json_encode", acc);
    assert_eq!(rt.text(json), "20000");
    // The test never frees what it writes with `rt_alloc`, about 11 MB in all; the values
    // themselves, about 30 MB without scopes, are what must not accumulate.
    let grown = rt.memory.size(&rt.store) - pages_before;
    assert!(grown < 300, "memory grew by {grown} pages of 64 KiB");
}

impl Runtime {
    fn unary_void(&mut self, export: &str, handle: u32) {
        let function = self
            .instance
            .get_typed_func::<u32, ()>(&mut self.store, export)
            .unwrap();
        function.call(&mut self.store, handle).unwrap();
    }
}

/// Arguments of every kind, as the literals a compiler would write.
const ARGUMENTS: &[&str] = &[
    "null",
    "true",
    "0",
    "3",
    "-2",
    "2.5",
    "18446744073709551615",
    "\"abc\"",
    "\"a\"",
    "\"2024-01-15T10:30:00Z\"",
    "[1,2,3]",
    "[\"a\",\"b\",\"a\"]",
    "{\"a\":1,\"b\":{\"c\":[1,2]}}",
    "[[\"a\",1],[\"b\",2]]",
];

/// What the host gives for an operator: the result's exact encoding, `None` for a refusal,
/// or `Err` when the call is one the compiler never makes (a wrong number of arguments).
fn on_the_host(op: Op, arguments: &[&str]) -> Result<Option<String>, ()> {
    let values: Vec<RValue> = arguments
        .iter()
        .map(|json| value::decode_literal(&serde_json::from_str(json).unwrap()).unwrap())
        .collect();
    catch_unwind(AssertUnwindSafe(|| op.apply(values)))
        .map(|result| {
            result
                .ok()
                .map(|v| value::encode_exact(&v).unwrap().to_string())
        })
        .map_err(|_| ())
}

#[test]
fn every_operator_gives_in_the_module_what_it_gives_on_the_host() {
    // Calls with the wrong number of arguments panic on the host; keep the output readable.
    std::panic::set_hook(Box::new(|_| {}));
    let mut rt = Runtime::new();
    let (mut compared, mut values, mut differences) = (0, 0, Vec::new());
    for (op, export) in Op::ALL.iter().zip(OPERATOR_EXPORTS) {
        let mut argument_lists: Vec<Vec<&str>> = vec![vec![]];
        for a in ARGUMENTS {
            argument_lists.push(vec![a]);
            for b in ARGUMENTS {
                argument_lists.push(vec![a, b]);
            }
        }
        for arguments in argument_lists {
            let Ok(host) = on_the_host(*op, &arguments) else {
                continue;
            };
            rt.scope("rt_scope_enter");
            let handles: Vec<u32> = arguments
                .iter()
                .map(|json| rt.with_bytes("rt_json_literal", json.as_bytes()))
                .collect();
            let result = rt.with_handles(export, &handles);
            let module = rt.exact(result);
            if result == 0 {
                assert!(
                    rt.error().is_some(),
                    "{export}{arguments:?} refused with no reason"
                );
            }
            let leave = rt
                .instance
                .get_typed_func::<(u32, u32), i32>(&mut rt.store, "rt_scope_leave")
                .unwrap();
            leave.call(&mut rt.store, (0, 0)).unwrap();
            compared += 1;
            values += usize::from(host.is_some());
            if host != module {
                differences.push(format!(
                    "{export}{arguments:?}: host {host:?}, module {module:?}"
                ));
            }
        }
    }
    let _ = std::panic::take_hook();
    assert!(
        differences.is_empty(),
        "{} differ:\n{}",
        differences.len(),
        differences.join("\n")
    );
    // Every operator was reached, and a good share of the calls gave values.
    assert!(compared > 10_000, "only {compared} calls compared");
    assert!(values > 2_000, "only {values} calls gave a value");
}

#[test]
fn multi_arg_operators_give_in_the_module_what_they_give_on_the_host() {
    let cases: &[(Op, &str, &[&str])] = &[
        (
            Op::AssocIn,
            "rt_op_assoc_in",
            &[r#"{"a":{"b":1}}"#, r#"["a","b"]"#, "99"],
        ),
        (
            Op::AssocIn,
            "rt_op_assoc_in",
            &[r#"{}"#, r#"["x","y"]"#, r#""ok""#],
        ),
        (
            Op::StrReplace,
            "rt_op_str_replace",
            &[r#""a-b-a""#, r#""a""#, r#""z""#],
        ),
        (
            Op::StrSplit,
            "rt_op_str_split",
            &[r#""a,b,c""#, r#"",""#, "2"],
        ),
        (
            Op::StrSplit,
            "rt_op_str_split",
            &[r#""a,b,""#, r#"",""#, "-1"],
        ),
        (Op::Subs, "rt_op_subs", &[r#""hello""#, "1", "4"]),
        (Op::Nth, "rt_op_nth", &[r#"[10,20]"#, "5", r#""fallback""#]),
        (Op::Get, "rt_op_get", &[r#"{"a":1}"#, r#""b""#, "42"]),
        (
            Op::GetIn,
            "rt_op_get_in",
            &[r#"{"a":{"b":1}}"#, r#"["a","c"]"#, "7"],
        ),
        (Op::Range, "rt_op_range", &["0", "10", "3"]),
        (
            Op::TimeFormat,
            "rt_op_time_format",
            &[
                "1705314600000",
                r#""yyyy-MM-dd HH:mm""#,
                r#""Europe/Warsaw""#,
            ],
        ),
        (
            Op::TimePlus,
            "rt_op_time_plus",
            &["1705314600000", "2", r#""days""#],
        ),
        (
            Op::TimePlus,
            "rt_op_time_plus",
            &["1705314600000", "1", r#""months""#, r#""Europe/Warsaw""#],
        ),
        (
            Op::TimeBetween,
            "rt_op_time_between",
            &["1704067200000", "1709251200000", r#""days""#],
        ),
        (
            Op::TimeBetween,
            "rt_op_time_between",
            &["1704067200000", "1709251200000", r#""months""#, r#""UTC""#],
        ),
        (
            Op::TimeRound,
            "rt_op_time_round",
            &["1705314600000", r#""hours""#, r#""floor""#],
        ),
        (
            Op::TimeRound,
            "rt_op_time_round",
            &[
                "1705314600000",
                r#""days""#,
                r#""ceil""#,
                r#""Europe/Warsaw""#,
            ],
        ),
        (
            Op::TimeField,
            "rt_op_time_field",
            &["1705314600000", r#""day""#, r#""Asia/Kathmandu""#],
        ),
    ];

    let mut rt = Runtime::new();
    for &(op, export, args) in cases {
        let host = on_the_host(op, args).expect("host did not panic");
        rt.scope("rt_scope_enter");
        let handles: Vec<u32> = args
            .iter()
            .map(|json| rt.with_bytes("rt_json_literal", json.as_bytes()))
            .collect();
        let result = rt.with_handles(export, &handles);
        let module = rt.exact(result);
        let leave = rt
            .instance
            .get_typed_func::<(u32, u32), i32>(&mut rt.store, "rt_scope_leave")
            .unwrap();
        leave.call(&mut rt.store, (0, 0)).unwrap();
        assert_eq!(host, module, "{export}{args:?}");
        assert!(host.is_some(), "{export}{args:?} expected a value");
    }
}

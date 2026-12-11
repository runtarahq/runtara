// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A compiled expression run the way the console runs it: instantiated with
//! no imports, its input written through `alloc`, `evaluate` called, and the
//! three-word record read back. Needs `runtara_rt_plain.wasm`
//! (`scripts/build-agent-components.sh`; `RUNTARA_AGENT_COMPONENTS_DIR`,
//! else `target/wasm32-wasip2/release`).

use std::path::PathBuf;

use runtara_validation_wasm::expression::{EXPORT, compile};
use serde_json::{Value, json};
use wasmtime::{Engine, Instance, Module, Store};

fn runtime() -> Option<Vec<u8>> {
    let dir = std::env::var_os("RUNTARA_AGENT_COMPONENTS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/wasm32-wasip2/release")
        });
    let runtime = std::fs::read(dir.join("runtara_rt_plain.wasm")).ok();
    if runtime.is_none() {
        eprintln!("SKIPPED: no runtara_rt_plain.wasm in {}", dir.display());
    }
    runtime
}

/// `(completed, text)` of the module of `source` run on `input`.
fn evaluate(
    runtime: &[u8],
    source: &str,
    names: &[&str],
    form: bool,
    input: Value,
) -> (bool, String) {
    let names: Vec<String> = names.iter().map(|name| name.to_string()).collect();
    let bytes =
        compile(runtime, source, &names, form).unwrap_or_else(|refusal| panic!("{refusal}"));
    let engine = Engine::default();
    let module = Module::new(&engine, bytes).expect("the module loads");
    assert_eq!(module.imports().count(), 0, "the module imports nothing");
    let mut store = Store::new(&engine, ());
    let instance = Instance::new(&mut store, &module, &[]).expect("instantiates");
    let memory = instance.get_memory(&mut store, "memory").expect("memory");
    let alloc = instance
        .get_typed_func::<i32, i32>(&mut store, "alloc")
        .expect("alloc");
    let input = input.to_string();
    let at = alloc.call(&mut store, input.len() as i32).expect("alloc");
    memory
        .write(&mut store, at as usize, input.as_bytes())
        .expect("written");
    let function = instance
        .get_typed_func::<(i32, i32), i32>(&mut store, EXPORT)
        .expect("evaluate");
    let record = function
        .call(&mut store, (at, input.len() as i32))
        .expect("called") as usize;
    let mut words = [0u8; 12];
    memory.read(&store, record, &mut words).expect("the record");
    let word = |i: usize| u32::from_le_bytes(words[i * 4..i * 4 + 4].try_into().unwrap());
    let mut text = vec![0; word(2) as usize];
    memory
        .read(&store, word(1) as usize, &mut text)
        .expect("the text");
    (word(0) == 1, String::from_utf8(text).unwrap())
}

#[test]
fn an_expression_is_evaluated_against_its_context_as_the_console_runs_it() {
    let Some(runtime) = runtime() else { return };
    let input = json!({"data": {"n": 3}, "variables": {"k": 4}, "run": {}, "bindings": {"x": 10}});
    let (completed, text) = evaluate(
        &runtime,
        "(+ (:n data) (:k variables) x)",
        &["x"],
        false,
        input,
    );
    assert!(completed, "{text}");
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), json!(17));
}

#[test]
fn a_form_condition_reads_the_forms_fields() {
    let Some(runtime) = runtime() else { return };
    let input = json!({"data": {"country": "UA"}, "variables": {}, "run": {}, "bindings": {}});
    let (completed, text) = evaluate(&runtime, "(= country \"UA\")", &[], true, input);
    assert!(completed, "{text}");
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), json!(true));
}

#[test]
fn text_that_is_no_expression_is_refused_with_the_parsers_diagnostic() {
    let Some(runtime) = runtime() else { return };
    let refusal = compile(&runtime, "(+ 1", &[], false).expect_err("refused");
    assert_eq!(refusal["reason"], "parse");
    assert!(refusal.get("diagnostic").is_some(), "{refusal}");
}

#[test]
fn an_effect_is_refused() {
    let Some(runtime) = runtime() else { return };
    // An effect is no pure expression: refused before anything is compiled.
    let refusal = compile(&runtime, "(wf/now)", &[], false).expect_err("refused");
    assert_eq!(refusal["success"], false, "{refusal}");
}

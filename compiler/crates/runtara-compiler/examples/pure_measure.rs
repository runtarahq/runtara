// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Benchmarks for compiled pure expressions: compile time, module size, instantiation time,
//! and end-to-end execution across JSON input and output.
//!
//! ```sh
//! cargo run --release -p runtara-compiler --example pure_measure
//! ```

#[path = "../tests/common/mod.rs"]
mod common;

use std::time::{Duration, Instant};

use common::runtime_bytes;
use runtara_compiler::link::Runtime;
use runtara_compiler::pure::compile;
use runtara_lisp::{EvalContext, lower_pure_expr, parse_expr};
use serde_json::{Value, json};
use wasmtime::{Engine, Instance, Module, Store};

/// The median of `runs` timings of `f`.
fn median(runs: usize, mut f: impl FnMut() -> Duration) -> Duration {
    let mut times: Vec<Duration> = (0..runs).map(|_| f()).collect();
    times.sort();
    times[runs / 2]
}

fn show(d: Duration) -> String {
    let micros = d.as_secs_f64() * 1e6;
    if micros < 1000.0 {
        format!("{micros:.1} µs")
    } else {
        format!("{:.2} ms", micros / 1000.0)
    }
}

/// 1,000 orders: a region, a quantity and a price each.
fn orders() -> Value {
    let regions = ["north", "south", "east", "west"];
    let orders: Vec<Value> = (0..1000)
        .map(|i| json!({"id": i, "region": regions[i % 4], "qty": i % 7 + 1, "price": (i % 13) as f64 + 0.5}))
        .collect();
    json!({"orders": orders, "a": 20})
}

fn main() {
    let programs: &[(&str, &str)] = &[
        ("arithmetic on one field", "(+ (* 2 (:a data)) 1)"),
        (
            "10,000 squares, summed",
            "(reduce + 0 (mapv (fn [x] (* x x)) (range 10000)))",
        ),
        (
            "1,000 orders: total, filter, group",
            "(group-by (fn [o] (:region o)) \
               (filter (fn [o] (> (:total o) 20)) \
                 (mapv (fn [o] (assoc o :total (* (:qty o) (:price o)))) (:orders data))))",
        ),
        (
            "1,000 orders: sort by price, take ids",
            "(mapv (fn [o] (:id o)) (take 10 (sort-by (fn [o] (- (:price o))) (:orders data))))",
        ),
        (
            "a vector built by 2,000 conj",
            "(count (reduce (fn [acc x] (conj acc x)) [] (range 2000)))",
        ),
        (
            "1,000 lookups in a vector of 10,000",
            "(let [big (range 10000)] (reduce + 0 (mapv (fn [i] (nth big i)) (range 1000))))",
        ),
    ];
    let data = orders();
    let input = json!({"data": data}).to_string();
    let ctx = EvalContext::workflow();
    let irs: Vec<_> = programs
        .iter()
        .map(|(_, source)| lower_pure_expr(&parse_expr(source).unwrap().node, &ctx).unwrap())
        .collect();
    let names: Vec<String> = (0..irs.len()).map(|i| format!("p{i}")).collect();
    let expressions: Vec<_> = names.iter().map(String::as_str).zip(&irs).collect();

    let runtime = Runtime::parse(runtime_bytes()).unwrap();
    let start = Instant::now();
    let linked = compile(&runtime, &expressions).unwrap();
    let compile_time = start.elapsed();
    let engine = Engine::default();
    let start = Instant::now();
    let module = Module::new(&engine, &linked.bytes).unwrap();
    println!(
        "{} expressions in one module: {} KB, {} of {} runtime functions kept; compiled here in \
         {}, by wasmtime in {}",
        irs.len(),
        linked.bytes.len() / 1000,
        linked.kept_functions,
        linked.runtime_functions,
        show(compile_time),
        show(start.elapsed())
    );
    let instantiate = median(200, || {
        let start = Instant::now();
        let mut store = Store::new(&engine, ());
        Instance::new(&mut store, &module, &[]).unwrap();
        start.elapsed()
    });
    println!("A new instance: {}\n", show(instantiate));

    println!("| Expression | Compiled |");
    println!("|---|---|");
    for ((label, _), (name, _)) in programs.iter().zip(&expressions) {
        let mut compiled_value = String::new();
        let compiled = median(31, || {
            let mut store = Store::new(&engine, ());
            let instance = Instance::new(&mut store, &module, &[]).unwrap();
            let memory = instance.get_memory(&mut store, "memory").unwrap();
            let alloc = instance
                .get_typed_func::<i32, i32>(&mut store, "alloc")
                .unwrap();
            let function = instance
                .get_typed_func::<(i32, i32), i32>(&mut store, name)
                .unwrap();
            // Timed: writing the input in, the run, and reading the result's text out.
            let start = Instant::now();
            let at = alloc.call(&mut store, input.len() as i32).unwrap();
            memory
                .write(&mut store, at as usize, input.as_bytes())
                .unwrap();
            let record = function.call(&mut store, (at, input.len() as i32)).unwrap() as usize;
            let bytes = memory.data(&store);
            let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
            assert_eq!(word(record), 1, "{label} was refused");
            let (ptr, len) = (word(record + 4) as usize, word(record + 8) as usize);
            compiled_value = String::from_utf8(bytes[ptr..ptr + len].to_vec()).unwrap();
            start.elapsed()
        });
        serde_json::from_str::<Value>(&compiled_value).expect("the result is JSON");
        println!("| {label} | {} |", show(compiled));
    }
}

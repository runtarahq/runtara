// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The measurements `docs/linking.md` records: what linking costs in size, in wasmtime
//! compile time and per operator call.
//!
//! ```sh
//! cargo run --release -p runtara-compiler --example linking_measure
//! ```

#[path = "../tests/common/mod.rs"]
mod common;

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{Piece, emit, emit_everything, runtime_bytes};
use runtara_compiler::link::{Linked, Program, Runtime, link};
use runtara_lisp_rt::value::RValue;
use wasmtime::{CacheStore, Caller, Config, Engine, Linker, Module, OptLevel, Store};

/// An incremental compilation cache held in memory.
#[derive(Debug, Default)]
struct MemoryCache(Mutex<HashMap<Vec<u8>, Vec<u8>>>);

impl CacheStore for MemoryCache {
    fn get(&self, key: &[u8]) -> Option<Cow<'_, [u8]>> {
        self.0.lock().unwrap().get(key).cloned().map(Cow::Owned)
    }

    fn insert(&self, key: &[u8], value: Vec<u8>) -> bool {
        self.0.lock().unwrap().insert(key.to_vec(), value);
        true
    }
}

fn kb(bytes: usize) -> String {
    format!("{:.0} KB", bytes as f64 / 1000.0)
}

fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1000.0)
}

/// The median of `runs` timings of `f`.
fn median(runs: usize, mut f: impl FnMut()) -> Duration {
    let mut times: Vec<Duration> = (0..runs)
        .map(|_| {
            let start = Instant::now();
            f();
            start.elapsed()
        })
        .collect();
    times.sort();
    times[runs / 2]
}

fn engine(parallel: bool, opt: OptLevel, cache: Option<Arc<MemoryCache>>) -> Engine {
    let mut config = Config::new();
    config.parallel_compilation(parallel);
    config.cranelift_opt_level(opt);
    if let Some(cache) = cache {
        config.enable_incremental_compilation(cache).unwrap();
    }
    Engine::new(&config).unwrap()
}

fn compile(engine: &Engine, bytes: &[u8]) -> Duration {
    let start = Instant::now();
    Module::new(engine, bytes).expect("compiles");
    start.elapsed()
}

fn main() {
    let bytes = runtime_bytes();
    let runtime = Runtime::parse(bytes).unwrap();
    let whole = link(&runtime, &emit(&runtime, &[Piece::Sum]), false).unwrap();

    println!("## The runtime module\n");
    println!("size: {}", kb(runtime.size()));
    println!("functions: {}", runtime.function_count());
    println!("functions in the table: {}", runtime.table_function_count());
    println!("code: {}", kb(whole.runtime_code_bytes));
    println!("data: {}", kb(whole.runtime_data_bytes));
    println!(
        "memory: {} pages to start with, so a program's constants begin at address {}",
        runtime.constants_base() / runtara_compiler::link::PAGE,
        runtime.constants_base()
    );

    let programs: Vec<(&str, Program)> = vec![
        ("one operator: (+ 20 22)", emit(&runtime, &[Piece::Sum])),
        ("a loop: count to n", emit(&runtime, &[Piece::Count])),
        ("time with a zone", emit(&runtime, &[Piece::Zone])),
        ("every operator", emit_everything(&runtime)),
    ];

    println!("\n## Linked size\n");
    println!(
        "| Program | Functions kept | Runtime code | Module, pruned | Module, not pruned | Compiled, pruned | Link time |"
    );
    println!("|---|---|---|---|---|---|---|");
    let serialized = |bytes: &[u8]| {
        let module = Module::new(&engine(true, OptLevel::Speed, None), bytes).unwrap();
        module.serialize().unwrap().len()
    };
    let mut linked: Vec<(&str, Linked)> = Vec::new();
    for (name, program) in &programs {
        let pruned = link(&runtime, program, true).unwrap();
        let unpruned = link(&runtime, program, false).unwrap();
        let time = median(15, || {
            let runtime = Runtime::parse(bytes).unwrap();
            link(&runtime, program, true).unwrap();
        });
        println!(
            "| {name} | {} of {} | {} | {} | {} | {} | {} |",
            pruned.kept_functions,
            pruned.runtime_functions,
            kb(pruned.runtime_code_bytes),
            kb(pruned.bytes.len()),
            kb(unpruned.bytes.len()),
            kb(serialized(&pruned.bytes)),
            ms(time),
        );
        linked.push((name, pruned));
    }
    linked.push(("not pruned", whole));

    println!("\n## wasmtime compile time per program\n");
    println!("Median of 9, a new engine each time, so nothing is reused.\n");
    println!(
        "| Program | One thread, speed | All threads, speed | One thread, no optimisation | All threads, no optimisation |"
    );
    println!("|---|---|---|---|---|");
    for (name, module) in &linked {
        let mut row = format!("| {name} |");
        for (parallel, opt) in [
            (false, OptLevel::Speed),
            (true, OptLevel::Speed),
            (false, OptLevel::None),
            (true, OptLevel::None),
        ] {
            let time = median(9, || {
                compile(&engine(parallel, opt, None), &module.bytes);
            });
            row.push_str(&format!(" {} |", ms(time)));
        }
        println!("{row}");
    }

    println!("\n## With the incremental compilation cache\n");
    println!(
        "One thread, optimised for speed. \"Cold\" compiles with an empty cache; \"again\" compiles the"
    );
    println!(
        "same module with the cache it filled; \"after another program\" compiles it with a cache"
    );
    println!("that only a different program filled.\n");
    println!("| Program | No cache | Cold | Again | After another program |");
    println!("|---|---|---|---|---|");
    let other = &linked[1].1.bytes; // the loop program
    for (name, module) in &linked {
        let none = median(5, || {
            compile(&engine(false, OptLevel::Speed, None), &module.bytes);
        });
        let cold = median(5, || {
            let cache = Arc::new(MemoryCache::default());
            compile(&engine(false, OptLevel::Speed, Some(cache)), &module.bytes);
        });
        let warm_same = {
            let mut times = Vec::new();
            for _ in 0..5 {
                let cache = Arc::new(MemoryCache::default());
                compile(
                    &engine(false, OptLevel::Speed, Some(cache.clone())),
                    &module.bytes,
                );
                times.push(compile(
                    &engine(false, OptLevel::Speed, Some(cache)),
                    &module.bytes,
                ));
            }
            times.sort();
            times[2]
        };
        let warm_other = {
            let mut times = Vec::new();
            for _ in 0..5 {
                let cache = Arc::new(MemoryCache::default());
                compile(&engine(false, OptLevel::Speed, Some(cache.clone())), other);
                times.push(compile(
                    &engine(false, OptLevel::Speed, Some(cache)),
                    &module.bytes,
                ));
            }
            times.sort();
            times[2]
        };
        println!(
            "| {name} | {} | {} | {} | {} |",
            ms(none),
            ms(cold),
            ms(warm_same),
            ms(warm_other)
        );
    }

    println!(
        "\nTwo different programs, neither pruned, share every runtime function at the same index:\n"
    );
    let first = link(&runtime, &programs[0].1, false).unwrap().bytes;
    let second = link(&runtime, &programs[2].1, false).unwrap().bytes;
    for (parallel, label) in [(false, "one thread"), (true, "all threads")] {
        let mut times = Vec::new();
        for _ in 0..5 {
            let cache = Arc::new(MemoryCache::default());
            compile(
                &engine(parallel, OptLevel::Speed, Some(cache.clone())),
                &first,
            );
            times.push(compile(
                &engine(parallel, OptLevel::Speed, Some(cache)),
                &second,
            ));
        }
        times.sort();
        println!(
            "- the second, with the cache the first filled, {label}: {}",
            ms(times[2])
        );
    }

    println!("\n## Time per operator call\n");
    let program = emit(&runtime, &[Piece::Count, Piece::Big]);
    let module_bytes = link(&runtime, &program, true).unwrap().bytes;
    let engine = engine(true, OptLevel::Speed, None);
    let module = Module::new(&engine, &module_bytes).unwrap();
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap("host", "seven", |_: Caller<'_, ()>| -> i64 { 7 })
        .unwrap();
    let mut store = Store::new(&engine, ());
    let instance = linker.instantiate(&mut store, &module).unwrap();
    let count = instance
        .get_typed_func::<i32, i64>(&mut store, "count")
        .unwrap();
    let big = instance
        .get_typed_func::<i32, i64>(&mut store, "big")
        .unwrap();

    let n = 2_000_000;
    count.call(&mut store, 1000).unwrap();
    let wasm = median(5, || {
        count.call(&mut store, n).unwrap();
    });
    let per_iteration = wasm.as_secs_f64() * 1e9 / f64::from(n);
    println!("In the linked module, one iteration of the counting loop is four calls into the");
    println!("runtime: enter a scope, `+` on two integers, leave the scope keeping one handle,");
    println!("release one handle.\n");
    println!(
        "- {per_iteration:.0} ns an iteration, so about {:.0} ns a call",
        per_iteration / 4.0
    );

    let host = median(5, || {
        let mut acc = RValue::Long(0);
        for _ in 0..n {
            acc = runtara_lisp_rt::ops::add(vec![acc, RValue::Long(1)]).unwrap();
        }
        std::hint::black_box(acc);
    });
    println!(
        "- on the host, `+` on two integers called directly: {:.0} ns",
        host.as_secs_f64() * 1e9 / f64::from(n)
    );

    let m = 2_000;
    big.call(&mut store, 10).unwrap();
    let wasm_big = median(5, || {
        big.call(&mut store, m).unwrap();
    });
    println!(
        "- `count` of a vector of 10,000 integers, in the module: {:.0} ns a call (clones the `Rc`-shared `RVector` handle).",
        wasm_big.as_secs_f64() * 1e9 / f64::from(m)
    );
    let vector = RValue::Vector((0..10_000).map(RValue::Long).collect());
    let host_big = median(5, || {
        for _ in 0..m {
            std::hint::black_box(runtara_lisp_rt::ops::count(vec![vector.clone()]).unwrap());
        }
    });
    println!(
        "- the same on the host, cloning the `Rc`-shared `RVector` handle for each call as the module does: {:.0} ns",
        host_big.as_secs_f64() * 1e9 / f64::from(m)
    );
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What running parallel branches in waves costs as a branch's chain of calls grows.
//!
//! ```sh
//! cargo run --release -p runtara-compiler --example waves_measure
//! ```
//!
//! Two branches, each a loop of `k` calls where each call waits for the one before. Where
//! the effects can be started, the branches run in waves: each wave takes every branch on
//! from where it stopped in the wave before, as far as a call no answer is known for, and
//! starts it; an ordered run follows. Where they cannot, each branch runs in its turn and
//! calls its effects one after another. No plug: one run, nothing recorded.
//!
//! Before a branch kept where it stopped, each wave ran it again from its start, and a
//! branch of `k` calls cost `k` runs of it (`docs/restore-plan.md`).

#[path = "../tests/common/mod.rs"]
mod common;

use std::time::{Duration, Instant};

use common::{durable_runtime_bytes, runtime_bytes};
use runtara_compiler::workflow::{Compiled, Role, compile_with};
use runtara_test_host::forms::TestForms;
use runtara_test_host::{Answer, Ended, Host, declarations_that_start, run};
use serde_json::{Value, json};
use wasmtime::{Caller, Engine, Extern, Linker, Module, Store};

const SOURCE: &str = "(ns measure (:require [svc :as svc]))
(def config {:name \"Measure\"})
(defn run [data]
  (let [left  (future (loop [i 0 x 0]
                        (if (< i (:k data)) (recur (inc i) (+ x (:v (svc/a {:n i})))) x)))
        right (future (loop [i 0 x 0]
                        (if (< i (:k data)) (recur (inc i) (+ x (:v (svc/b {:n i})))) x)))]
    (+ @left @right)))";

const LONG_BRANCH: &str = "(ns measure (:require [runtara.core :as wf] [store :as store]))
(def config {:name \"MeasureLongBranch\"})
(defn run [data]
  (let [order (future (store/get-order {:id 0}))
        total (future (loop [n 0 total 0]
                        (if (< n (:passes data))
                          (let [message (wf/wait-for-signal)]
                            (recur (inc n) (+ total (:k message))))
                          total)))]
    (+ (:k @order) @total)))";

fn compiled(start: bool) -> Compiled {
    let declared = declarations_that_start(&["svc/a", "svc/b"], &[], start);
    let forms = TestForms::new(&declared);
    compile_with(SOURCE, &declared, &forms, runtime_bytes()).expect("compiles")
}

fn compiled_long_branch(start: bool) -> Compiled {
    let declared = declarations_that_start(&["store/get-order"], &[], start);
    let forms = TestForms::new(&declared);
    compile_with(LONG_BRANCH, &declared, &forms, durable_runtime_bytes()).expect("compiles")
}

fn once(engine: &Engine, module: &Module, compiled: &Compiled, k: usize) -> (Duration, usize) {
    let mut host = Host::default();
    for _ in 0..k {
        host.script("svc/a", Answer::Value(json!({"v": 1})));
        host.script("svc/b", Answer::Value(json!({"v": 1})));
    }
    let input = json!({"data": {"k": k}, "variables": {}, "run": {}});
    let start = Instant::now();
    let (ended, host) = run(engine, module, &compiled.description, host, &input);
    let time = start.elapsed();
    assert_eq!(ended, Ended::Value(json!(2 * k)));
    let waits = host.events.iter().filter(|e| e.starts_with("wait")).count();
    (time, waits)
}

fn run_measuring_mem(
    engine: &Engine,
    module: &Module,
    compiled: &Compiled,
    host: Host,
    input: &Value,
) -> (Ended, Host, usize, Duration) {
    fn read_mem(caller: &mut Caller<'_, Host>, at: i32, len: i32) -> Vec<u8> {
        let Some(Extern::Memory(memory)) = caller.get_export("memory") else {
            panic!("no memory export");
        };
        let mut bytes = vec![0; len as usize];
        memory.read(&*caller, at as usize, &mut bytes).unwrap();
        bytes
    }
    fn give_mem(caller: &mut Caller<'_, Host>, bytes: &[u8], out: i32) {
        let Some(Extern::Func(alloc)) = caller.get_export("alloc") else {
            panic!("no alloc export");
        };
        let alloc = alloc.typed::<i32, i32>(&*caller).unwrap();
        let at = alloc.call(&mut *caller, bytes.len() as i32).unwrap();
        let Some(Extern::Memory(memory)) = caller.get_export("memory") else {
            panic!("no memory export");
        };
        memory.write(&mut *caller, at as usize, bytes).unwrap();
        let mut pair = [0; 8];
        pair[..4].copy_from_slice(&at.to_le_bytes());
        pair[4..].copy_from_slice(&(bytes.len() as i32).to_le_bytes());
        memory.write(&mut *caller, out as usize, &pair).unwrap();
    }
    fn next_answer(host: &mut Host, effect: &str) -> Answer {
        host.script
            .get_mut(effect)
            .and_then(|q| q.pop_front())
            .unwrap_or_else(|| Answer::Error(json!({"code": "UNSCRIPTED"})))
    }
    fn answer_out(caller: &mut Caller<'_, Host>, answer: Answer, out: i32) -> i32 {
        let (status, val) = match answer {
            Answer::Value(v) => (0, v),
            Answer::Error(e) => (1, e),
            Answer::NotYet(w) => (2, w),
        };
        give_mem(caller, val.to_string().as_bytes(), out);
        status
    }

    let mut linker: Linker<Host> = Linker::new(engine);
    for import in &compiled.description.imports {
        let effect = import.effects.first().map(ToString::to_string);
        match import.role {
            Role::Call => {
                let effect = effect.expect("call effect");
                linker
                    .func_wrap(
                        &import.module,
                        &import.name,
                        move |mut caller: Caller<'_, Host>,
                              _site: i32,
                              _path: i32,
                              _path_len: i32,
                              _args: i32,
                              _args_len: i32,
                              _expiry: i64,
                              out: i32|
                              -> i32 {
                            caller.data_mut().events.push(format!("call {effect}"));
                            let ans = next_answer(caller.data_mut(), &effect);
                            answer_out(&mut caller, ans, out)
                        },
                    )
                    .unwrap();
            }
            Role::Start => {
                let effect = effect.expect("start effect");
                linker
                    .func_wrap(
                        &import.module,
                        &import.name,
                        move |mut caller: Caller<'_, Host>,
                              _site: i32,
                              _path: i32,
                              _path_len: i32,
                              args: i32,
                              args_len: i32,
                              expiry: i64|
                              -> i32 {
                            let arguments: Value =
                                serde_json::from_slice(&read_mem(&mut caller, args, args_len))
                                    .unwrap();
                            let host = caller.data_mut();
                            let ticket = host.events.len() as u32 + 1;
                            host.events.push(format!("start {effect}"));
                            host.started
                                .insert(ticket, (effect.clone(), arguments, expiry));
                            ticket as i32
                        },
                    )
                    .unwrap();
            }
            Role::Wait => {
                linker
                    .func_wrap(
                        &import.module,
                        &import.name,
                        |mut caller: Caller<'_, Host>, _tickets: i32, count: i32| {
                            caller.data_mut().events.push(format!("wait {count}"));
                        },
                    )
                    .unwrap();
            }
            Role::Take => {
                linker
                    .func_wrap(
                        &import.module,
                        &import.name,
                        move |mut caller: Caller<'_, Host>, ticket: i32, out: i32| -> i32 {
                            let host = caller.data_mut();
                            let (effect, _, _) = host.started.remove(&(ticket as u32)).unwrap();
                            host.events.push(format!("take {effect}"));
                            let ans = next_answer(host, &effect);
                            answer_out(&mut caller, ans, out)
                        },
                    )
                    .unwrap();
            }
            Role::Plug if import.name == "get" => {
                linker
                    .func_wrap(
                        &import.module,
                        "get",
                        move |mut caller: Caller<'_, Host>,
                              key: i32,
                              key_len: i32,
                              out: i32|
                              -> i32 {
                            let key = read_mem(&mut caller, key, key_len);
                            caller.data_mut().gets += 1;
                            match caller.data().store.get(&key).cloned() {
                                Some(value) => {
                                    give_mem(&mut caller, &value, out);
                                    1
                                }
                                None => 0,
                            }
                        },
                    )
                    .unwrap();
            }
            Role::Plug => {
                linker
                    .func_wrap(
                        &import.module,
                        "put",
                        move |mut caller: Caller<'_, Host>,
                              key: i32,
                              key_len: i32,
                              value: i32,
                              value_len: i32| {
                            let key = read_mem(&mut caller, key, key_len);
                            let value = read_mem(&mut caller, value, value_len);
                            let host = caller.data_mut();
                            host.puts += 1;
                            host.store.insert(key, value);
                        },
                    )
                    .unwrap();
            }
            Role::Handed => {}
        }
    }

    let mut store = Store::new(engine, host);
    let instance = linker.instantiate(&mut store, module).unwrap();
    let memory = instance.get_memory(&mut store, "memory").unwrap();
    let alloc = instance
        .get_typed_func::<i32, i32>(&mut store, "alloc")
        .unwrap();
    let input_str = input.to_string();
    let at = alloc.call(&mut store, input_str.len() as i32).unwrap();
    memory
        .write(&mut store, at as usize, input_str.as_bytes())
        .unwrap();
    let run_fn = instance
        .get_typed_func::<(i32, i32), i32>(&mut store, "run")
        .unwrap();

    let start = Instant::now();
    let record = run_fn
        .call(&mut store, (at, input_str.len() as i32))
        .unwrap() as usize;
    let time = start.elapsed();
    let mem_bytes = memory.data_size(&store);

    let word = |store: &Store<Host>, at: usize| {
        let mut bytes = [0; 4];
        memory.read(store, at, &mut bytes).unwrap();
        u32::from_le_bytes(bytes) as usize
    };
    let (status, ptr, len) = (
        word(&store, record),
        word(&store, record + 4),
        word(&store, record + 8),
    );
    let mut text = vec![0; len];
    memory.read(&store, ptr, &mut text).unwrap();
    let value: Value = serde_json::from_slice(&text).unwrap();
    let ended = match status {
        1 => Ended::Value(value),
        0 => Ended::Error(value),
        2 => Ended::Suspended(value),
        3 => Ended::Aborted(value),
        other => panic!("unexpected status {other}"),
    };
    (ended, store.into_data(), mem_bytes, time)
}

fn main() {
    let engine = Engine::default();
    let ways = [("calls in turn", false), ("calls started, in waves", true)];
    println!("| Way | Module |");
    println!("|---|---:|");
    let ways: Vec<_> = ways
        .into_iter()
        .map(|(name, start)| {
            let compiled = compiled(start);
            println!("| {name} | {} bytes |", compiled.module.len());
            let module = Module::new(&engine, &compiled.module).expect("wasmtime compiles");
            (name, compiled, module)
        })
        .collect();
    println!();
    println!("| k | Way | Run | Per call | Waves |");
    println!("|---:|---|---:|---:|---:|");
    for k in [1, 10, 100, 250, 500, 1000, 5000, 10_000] {
        let samples = if k >= 5000 { 3 } else { 5 };
        for (name, compiled, module) in &ways {
            let mut runs: Vec<_> = (0..samples)
                .map(|_| once(&engine, module, compiled, k))
                .collect();
            runs.sort();
            let (time, waits) = runs[samples / 2];
            println!(
                "| {k} | {name} | {:.2} ms | {:.2} µs | {waits} |",
                time.as_secs_f64() * 1e3,
                time.as_secs_f64() * 1e6 / (2 * k) as f64
            );
        }
    }

    println!();
    println!("## LONG_BRANCH at N = 40,000 (durable, live run to suspension)");
    println!();
    println!("| Mode | Time | Linear memory | Waves | Store records |");
    println!("|---|---:|---:|---:|---:|");
    let input = json!({"data": {"passes": 1_000_000}, "variables": {}, "run": {}});
    for (label, start) in [
        ("durable, waves=false", false),
        ("durable, waves=true", true),
    ] {
        let lb = compiled_long_branch(start);
        let lb_mod = Module::new(&engine, &lb.module).expect("wasmtime compiles");
        let mut best_time = Duration::MAX;
        let mut best_mem = 0;
        let mut best_waves = 0;
        let mut best_records = 0;
        for _ in 0..3 {
            let mut host = Host::default();
            host.script("store/get-order", Answer::Value(json!({"k": 1})));
            for _ in 0..40_000 {
                host.script(
                    "runtara.core/wait-for-signal",
                    Answer::Value(json!({"k": 1})),
                );
            }
            host.script(
                "runtara.core/wait-for-signal",
                Answer::NotYet(json!({"signal": "next"})),
            );
            let (ended, host, mem_bytes, time) =
                run_measuring_mem(&engine, &lb_mod, &lb, host, &input);
            assert!(matches!(ended, Ended::Suspended(_)), "{ended:?}");
            let waves = host.events.iter().filter(|e| e.starts_with("wait")).count();
            if time < best_time {
                best_time = time;
                best_mem = mem_bytes;
                best_waves = waves;
                best_records = host.store.len();
            }
        }
        println!(
            "| {label} | {:.2} ms | {:.2} MB | {best_waves} | {best_records} |",
            best_time.as_secs_f64() * 1e3,
            best_mem as f64 / (1024.0 * 1024.0),
        );
    }
}

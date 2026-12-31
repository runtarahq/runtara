// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What a resume costs under the durable plug as a run's history grows: a loop whose step
//! has not ended, suspended at pass N, resumed.
//!
//! ```sh
//! cargo run --release -p runtara-compiler --example replay_measure
//! ```
//!
//! For each N the store is built in one run: N passes answered, then a "not yet". The
//! resume is then timed over a copy of that store: it replays the N passes from their
//! records, answers pass N, and suspends at pass N + 1. A run that suspends on every pass
//! pays one such resume per pass; the last table adds them up.
//!
//! The store is an in-memory map, so a `get` here costs next to nothing: against a real
//! store, add the `get`s column times its latency.
//!
//! Each resume restores the capture the run kept. With `REPLAY_ONLY` set in the
//! environment, the store keeps none, and each resume replays from the start.

#[path = "../tests/common/mod.rs"]
mod common;

use std::time::{Duration, Instant};

use common::{durable_runtime_bytes, runtime_bytes};
use runtara_compiler::workflow::{Compiled, Role, compile_kernel_carrying, compile_with};
use runtara_lisp::parse_workflow;
use runtara_lisp_forms::lower_workflow_with;
use runtara_test_host::forms::TestForms;
use runtara_test_host::{Answer, Call, Ended, Host, declarations_that_start};
use serde_json::{Value, json};
use wasmtime::{Caller, Engine, Extern, Linker, Module, Store};

const HEADER: &str = "(ns measure (:require [runtara.core :as wf] [store :as store]))\n\
                      (def config {:name \"Measure\"})\n";

/// One effect a pass: the pass waits for a message and adds it up.
const ONE: &str = "(defn run [data]
  (loop [n 0 total 0]
    (if (< n (:passes data))
      (let [message (wf/wait-for-signal)]
        (recur (inc n) (+ total (:k message))))
      total)))";

/// Three effects a pass: a log line and a lookup before the wait.
const THREE: &str = "(defn run [data]
  (loop [n 0 total 0]
    (if (< n (:passes data))
      (let [_       (wf/log \"info\" \"pass\")
            order   (store/get-order {:id n})
            message (wf/wait-for-signal)]
        (recur (inc n) (+ total (:k message) (:k order))))
      total)))";

/// Two branches a pass, which overlap: a lookup and the wait. With `waves`, their calls can
/// be started ahead of their turn.
const BRANCHES: &str = "(defn run [data]
  (loop [n 0 total 0]
    (if (< n (:passes data))
      (let [order   (future (store/get-order {:id n}))
            message (future (wf/wait-for-signal))]
        (recur (inc n) (+ total (:k @message) (:k @order))))
      total)))";

/// One branch that is the loop, beside one that looked an order up once: every pass is
/// inside the branch, which waits at pass N.
const LONG_BRANCH: &str = "(defn run [data]
  (let [order (future (store/get-order {:id 0}))
        total (future (loop [n 0 total 0]
                        (if (< n (:passes data))
                          (let [message (wf/wait-for-signal)]
                            (recur (inc n) (+ total (:k message))))
                          total)))]
    (+ (:k @order) @total)))";

/// Two-level nested branches: an outer `future` running a `loop` whose passes each spawn
/// inner `future`s.
const NESTED: &str = "(defn run [data]
  (let [order (future (store/get-order {:id 0}))
        total (future (loop [n 0 total 0]
                        (if (< n (:passes data))
                          (let [inner   (future (store/get-order {:id n}))
                                message (future (wf/wait-for-signal))]
                            (recur (inc n) (+ total (:k @inner) (:k @message))))
                          total)))]
    (+ (:k @order) @total)))";

/// Sequential 100k-call loop used for periodic checkpoint overhead & crash recovery.
const CHECKPOINT_BENCH: &str = "(defn run [data]
  (loop [n 0 total 0]
    (if (< n (:passes data))
      (let [order (store/get-order {:id n})]
        (recur (inc n) (+ total (:k order))))
      total)))";

/// The two-branch wave benchmark from `waves_measure.rs` (for linked Wasm size reporting).
const WAVES_SOURCE: &str = "(ns measure (:require [svc :as svc]))
(def config {:name \"Measure\"})
(defn run [data]
  (let [left  (future (loop [i 0 x 0]
                        (if (< i (:k data)) (recur (inc i) (+ x (:v (svc/a {:n i})))) x)))
        right (future (loop [i 0 x 0]
                        (if (< i (:k data)) (recur (inc i) (+ x (:v (svc/b {:n i})))) x)))]
    (+ @left @right)))";

const PASSES: [usize; 7] = [0, 100, 1_000, 5_000, 10_000, 25_000, 40_000];

/// What one pass's effects answer: every effect but the wait answers at once.
fn script_pass(host: &mut Host, lookups: bool, wait: Answer) {
    if lookups {
        host.script("store/get-order", Answer::Value(json!({"k": 1})));
    }
    host.script("runtara.core/wait-for-signal", wait);
}

struct Workload {
    name: &'static str,
    effects_a_pass: usize,
    lookups: bool,
    /// One lookup, before the first pass, in place of one a pass.
    lookup_once: bool,
    compiled: Compiled,
    module: Module,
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
    fn next_answer(host: &mut Host, effect: &str, arguments: &Value) -> Answer {
        let answer = host
            .script
            .get_mut(effect)
            .and_then(|q| q.pop_front())
            .unwrap_or_else(|| match effect {
                "runtara.core/log" | "runtara.core/delay" => Answer::Value(Value::Null),
                _ => Answer::Error(json!({"code": "UNSCRIPTED", "effect": effect})),
            });
        match &answer {
            Answer::NotYet(_) => host.not_yet += 1,
            _ => host.calls.push(Call {
                effect: effect.to_string(),
                arguments: arguments.clone(),
            }),
        }
        answer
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
                              args: i32,
                              args_len: i32,
                              _expiry: i64,
                              out: i32|
                              -> wasmtime::Result<i32> {
                            let host = caller.data_mut();
                            if host.crash_at == Some(host.calls.len()) {
                                host.crash_at = None;
                                host.crashed = true;
                                return Err(wasmtime::Error::msg("the host crashed"));
                            }
                            let arguments: Value =
                                serde_json::from_slice(&read_mem(&mut caller, args, args_len))
                                    .unwrap();
                            let host = caller.data_mut();
                            host.events.push(format!("call {effect}"));
                            let ans = next_answer(host, &effect, &arguments);
                            Ok(answer_out(&mut caller, ans, out))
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
                            let (effect, arguments, _) =
                                host.started.remove(&(ticket as u32)).unwrap();
                            host.events.push(format!("take {effect}"));
                            let ans = next_answer(host, &effect, &arguments);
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
                            host.put_keys.push(key.clone());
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

    store.data_mut().crashed = false;
    let start = Instant::now();
    let record = match run_fn.call(&mut store, (at, input_str.len() as i32)) {
        Ok(record) => record as usize,
        Err(_) if store.data().crashed => {
            let time = start.elapsed();
            let mem_bytes = memory.data_size(&store);
            return (
                Ended::Aborted(json!({"code": "HOST_CRASHED"})),
                store.into_data(),
                mem_bytes,
                time,
            );
        }
        Err(e) => panic!("`run` trapped: {e}"),
    };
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

/// Remove all `*_c` pair keys from `store` for `REPLAY_ONLY` baseline comparisons.
fn strip_pairs(host: &mut Host) {
    host.store.retain(|k, _| !k.ends_with(b"_c"));
}

/// A store with `passes` passes recorded and the run suspended at the next.
fn recorded(engine: &Engine, w: &Workload, input: &Value, passes: usize) -> Host {
    let mut host = Host::default();
    if w.lookup_once {
        host.script("store/get-order", Answer::Value(json!({"k": 1})));
    }
    for _ in 0..passes {
        script_pass(&mut host, w.lookups, Answer::Value(json!({"k": 1})));
    }
    script_pass(
        &mut host,
        w.lookups,
        Answer::NotYet(json!({"signal": "next"})),
    );
    let (ended, host, _, _) = run_measuring_mem(engine, &w.module, &w.compiled, host, input);
    assert!(
        matches!(ended, Ended::Suspended(_)),
        "{}: {ended:?}",
        w.name
    );
    host
}

struct Resume {
    time: Duration,
    gets: usize,
    puts: usize,
    mem_bytes: usize,
}

/// Resume over `store`: pass N is answered, and pass N + 1 suspends.
fn resume(engine: &Engine, w: &Workload, input: &Value, store: &Host) -> Resume {
    let mut host = Host {
        store: store.store.clone(),
        ..Host::default()
    };
    if std::env::var_os("REPLAY_ONLY").is_some() {
        strip_pairs(&mut host);
    }
    // Pass N: its lookup was recorded before it suspended, its wait now answers.
    host.script(
        "runtara.core/wait-for-signal",
        Answer::Value(json!({"k": 1})),
    );
    script_pass(
        &mut host,
        w.lookups,
        Answer::NotYet(json!({"signal": "next"})),
    );
    let (ended, host, mem_bytes, time) =
        run_measuring_mem(engine, &w.module, &w.compiled, host, input);
    assert!(
        matches!(ended, Ended::Suspended(_)),
        "{}: {ended:?}",
        w.name
    );
    assert_eq!(
        host.calls.len(),
        w.effects_a_pass,
        "{}: replay called an effect",
        w.name
    );
    Resume {
        time,
        gets: host.gets,
        puts: host.puts,
        mem_bytes,
    }
}

fn median(runs: usize, mut f: impl FnMut() -> Resume) -> Resume {
    let mut all: Vec<Resume> = (0..runs).map(|_| f()).collect();
    all.sort_by_key(|r| r.time);
    all.swap_remove(runs / 2)
}

fn ms(d: Duration) -> String {
    format!("{:.2} ms", d.as_secs_f64() * 1000.0)
}

fn mb(bytes: usize) -> String {
    format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
}

fn kb(bytes: usize) -> String {
    format!("{:.1} KB", bytes as f64 / 1000.0)
}

/// What resuming after every pass costs up to `passes`, with the cost of one resume
/// taken as linear between the measured points.
fn cumulative(points: &[(usize, Duration)], passes: usize) -> Duration {
    let mut total = 0.0;
    for pair in points.windows(2) {
        let ((a, ta), (b, tb)) = (pair[0], pair[1]);
        if a >= passes {
            break;
        }
        let end = b.min(passes);
        let (ta, tb) = (ta.as_secs_f64(), tb.as_secs_f64());
        let t_end = ta + (tb - ta) * (end - a) as f64 / (b - a) as f64;
        total += (ta + t_end) / 2.0 * (end - a) as f64;
    }
    Duration::from_secs_f64(total)
}

fn print_wasm_sizes() {
    println!("## Linked Wasm sizes\n");
    println!("| Workload | Plain | Durable |");
    println!("|---|---:|---:|");
    for (name, source, effects, waves) in [
        ("one effect a pass", ONE, &["store/get-order"][..], false),
        (
            "three effects a pass",
            THREE,
            &["store/get-order"][..],
            false,
        ),
        (
            "two branches a pass, in waves",
            BRANCHES,
            &["store/get-order"][..],
            true,
        ),
        (
            "one long branch, in waves",
            LONG_BRANCH,
            &["store/get-order"][..],
            true,
        ),
        (
            "nested (outer future -> loop -> inner futures)",
            NESTED,
            &["store/get-order"][..],
            true,
        ),
    ] {
        let full = format!("{HEADER}{source}");
        let declared = declarations_that_start(effects, &[], waves);
        let forms = TestForms::new(&declared);
        let plain =
            compile_with(&full, &declared, &forms, runtime_bytes()).expect("plain compiles");
        let durable = compile_with(&full, &declared, &forms, durable_runtime_bytes())
            .expect("durable compiles");
        println!(
            "| {name} | {} bytes ({}) | {} bytes ({}) |",
            plain.module.len(),
            kb(plain.module.len()),
            durable.module.len(),
            kb(durable.module.len()),
        );
    }
    let waves_declared = declarations_that_start(&["svc/a", "svc/b"], &[], true);
    let waves_forms = TestForms::new(&waves_declared);
    let waves_plain = compile_with(WAVES_SOURCE, &waves_declared, &waves_forms, runtime_bytes())
        .expect("waves plain compiles");
    let waves_durable = compile_with(
        WAVES_SOURCE,
        &waves_declared,
        &waves_forms,
        durable_runtime_bytes(),
    )
    .expect("waves durable compiles");
    println!(
        "| waves_measure (2 branches, waves=true) | {} bytes ({}) | {} bytes ({}) |",
        waves_plain.module.len(),
        kb(waves_plain.module.len()),
        waves_durable.module.len(),
        kb(waves_durable.module.len()),
    );
    println!();
}

fn run_checkpoint_benchmark(engine: &Engine) {
    const TOTAL_CALLS: usize = 100_000;
    const CRASH_90_PCT: usize = 90_000;
    const CRASH_WORST_CASE: usize = 89_999;

    let declared = declarations_that_start(&["store/get-order"], &[], false);
    let forms = TestForms::new(&declared);
    let source = format!("{HEADER}{CHECKPOINT_BENCH}");
    let workflow = parse_workflow(&source).expect("parses");
    let body = lower_workflow_with(&workflow, &declared, &forms).expect("lowers");

    let baseline_compiled = compile_kernel_carrying(
        &body,
        &source,
        &declared,
        durable_runtime_bytes(),
        &[],
        None,
    )
    .expect("baseline compiles");
    let checkpointed_compiled = compile_kernel_carrying(
        &body,
        &source,
        &declared,
        durable_runtime_bytes(),
        &[],
        Some("checkpoint_every=1000"),
    )
    .expect("checkpointed compiles");

    let baseline_mod = Module::new(engine, &baseline_compiled.module).unwrap();
    let checkpointed_mod = Module::new(engine, &checkpointed_compiled.module).unwrap();
    let input = json!({"data": {"passes": TOTAL_CALLS}, "variables": {}, "run": {}});

    let run_full = |compiled: &Compiled, module: &Module| -> Resume {
        let mut host = Host::default();
        for _ in 0..TOTAL_CALLS {
            host.script("store/get-order", Answer::Value(json!({"k": 1})));
        }
        let (ended, host, mem_bytes, time) =
            run_measuring_mem(engine, module, compiled, host, &input);
        assert_eq!(ended, Ended::Value(json!(TOTAL_CALLS)));
        assert_eq!(host.calls.len(), TOTAL_CALLS);
        Resume {
            time,
            gets: host.gets,
            puts: host.puts,
            mem_bytes,
        }
    };

    let base = median(3, || run_full(&baseline_compiled, &baseline_mod));
    let ckpt = median(3, || run_full(&checkpointed_compiled, &checkpointed_mod));
    let overhead_pct =
        (ckpt.time.as_secs_f64() - base.time.as_secs_f64()) / base.time.as_secs_f64() * 100.0;

    println!("## Checkpoint benchmark (100,000 calls, checkpoint_every=1000)\n");
    println!("| Mode | Live run | Linear memory | `puts` | Overhead vs baseline |");
    println!("|---|---:|---:|---:|---:|");
    println!(
        "| Baseline (no periodic checkpoint) | {} | {} | {} | - |",
        ms(base.time),
        mb(base.mem_bytes),
        base.puts,
    );
    println!(
        "| Checkpointed (`checkpoint_every=1000`) | {} | {} | {} | {:+.2}% |",
        ms(ckpt.time),
        mb(ckpt.mem_bytes),
        ckpt.puts,
        overhead_pct,
    );
    println!();

    // Crash at 90% (call 90,000) and at worst-case mid-interval (call 89,999).
    println!("| Crash point | Resume mode | Resume | `get`s | `put`s | Linear memory |");
    println!("|---|---|---:|---:|---:|---:|");
    for (label, crash_call) in [
        ("90% (call 90,000)", CRASH_90_PCT),
        ("worst-case mid-interval (call 89,999)", CRASH_WORST_CASE),
    ] {
        let mut host = Host {
            crash_at: Some(crash_call),
            ..Host::default()
        };
        for _ in 0..crash_call {
            host.script("store/get-order", Answer::Value(json!({"k": 1})));
        }
        let (ended, crashed_host, _, _) = run_measuring_mem(
            engine,
            &checkpointed_mod,
            &checkpointed_compiled,
            host,
            &input,
        );
        assert!(
            crashed_host.crashed,
            "expected crash at {crash_call}: {ended:?}"
        );

        // Resume to the crash frontier (next call returns NotYet).
        let mut frontier_host = Host {
            store: crashed_host.store.clone(),
            ..Host::default()
        };
        frontier_host.script("store/get-order", Answer::NotYet(json!({"wake": "next"})));
        let (ended, frontier_host, mem_bytes, time) = run_measuring_mem(
            engine,
            &checkpointed_mod,
            &checkpointed_compiled,
            frontier_host,
            &input,
        );
        assert!(matches!(ended, Ended::Suspended(_)), "{ended:?}");
        // At 90,000 (right on a checkpoint boundary): 4 gets.
        // At 89,999 (worst-case 999 completed calls after checkpoint 89,000):
        //   1 (_c) + 1 (open `while` staleness check) + 999 (completed) + 2 (frontier) = 1,003.
        let max_gets = if crash_call == CRASH_90_PCT {
            1_002
        } else {
            1_004
        };
        assert!(
            frontier_host.gets <= max_gets,
            "{label}: resume took {} gets (> {max_gets})",
            frontier_host.gets
        );
        println!(
            "| {label} | to frontier | {} | {} | {} | {} |",
            ms(time),
            frontier_host.gets,
            frontier_host.puts,
            mb(mem_bytes),
        );

        // Resume all the way to completion (100,000).
        let remaining = TOTAL_CALLS - crash_call;
        let mut complete_host = Host {
            store: crashed_host.store,
            ..Host::default()
        };
        for _ in 0..remaining {
            complete_host.script("store/get-order", Answer::Value(json!({"k": 1})));
        }
        let (ended, complete_host, mem_bytes, time) = run_measuring_mem(
            engine,
            &checkpointed_mod,
            &checkpointed_compiled,
            complete_host,
            &input,
        );
        assert_eq!(ended, Ended::Value(json!(TOTAL_CALLS)));
        assert_eq!(complete_host.calls.len(), remaining);
        println!(
            "| {label} | to completion (100k) | {} | {} ({} replay + {} new) | {} | {} |",
            ms(time),
            complete_host.gets,
            complete_host.gets.saturating_sub(remaining),
            remaining,
            complete_host.puts,
            mb(mem_bytes),
        );
    }
    println!();
}

fn main() {
    let engine = Engine::default();
    print_wasm_sizes();

    let workloads: Vec<Workload> = [
        ("one effect a pass", ONE, 1, false, false, false),
        ("three effects a pass", THREE, 3, true, false, false),
        (
            "two branches a pass, in waves",
            BRANCHES,
            2,
            true,
            false,
            true,
        ),
        (
            "one long branch, in waves",
            LONG_BRANCH,
            1,
            false,
            true,
            true,
        ),
        ("nested branches, in waves", NESTED, 2, true, true, true),
    ]
    .into_iter()
    .map(
        |(name, program, effects_a_pass, lookups, lookup_once, waves)| {
            let declared = declarations_that_start(&["store/get-order"], &[], waves);
            let forms = TestForms::new(&declared);
            let compiled = compile_with(
                &format!("{HEADER}{program}"),
                &declared,
                &forms,
                durable_runtime_bytes(),
            )
            .unwrap_or_else(|e| panic!("{name}: {e}"));
            let module = Module::new(&engine, &compiled.module).expect("wasmtime compiles");
            Workload {
                name,
                effects_a_pass,
                lookups,
                lookup_once,
                compiled,
                module,
            }
        },
    )
    .collect();

    // Enough passes that the loop never ends here.
    let input = json!({"data": {"passes": 1_000_000}, "variables": {}, "run": {}});
    let mut curves = Vec::new();
    for w in &workloads {
        println!("## Resume at pass N: {}\n", w.name);
        println!(
            "| N | Resume | Per recorded pass | `get`s | `put`s | Linear memory | Records in store |"
        );
        println!("|---:|---:|---:|---:|---:|---:|---:|");
        let mut points = Vec::new();
        for passes in PASSES {
            let store = recorded(&engine, w, &input, passes);
            let runs = if passes <= 5_000 { 11 } else { 5 };
            let r = median(runs, || resume(&engine, w, &input, &store));
            let per = match passes {
                0 => "-".to_string(),
                n => format!("{:.2} µs", r.time.as_secs_f64() * 1e6 / n as f64),
            };
            println!(
                "| {passes} | {} | {per} | {} | {} | {} | {} |",
                ms(r.time),
                r.gets,
                r.puts,
                mb(r.mem_bytes),
                store.store.len()
            );
            points.push((passes, r.time));
        }
        println!();
        curves.push((w.name, points));
    }

    println!("## A run that suspends on every pass: all its resumes together\n");
    print!("| Passes |");
    for (name, _) in &curves {
        print!(" {name} |");
    }
    println!();
    println!("|---:|{}", "---:|".repeat(curves.len()));
    for passes in [1_000, 10_000, 25_000, 40_000] {
        print!("| {passes} |");
        for (_, points) in &curves {
            let t = cumulative(points, passes);
            print!(" {:.1} s |", t.as_secs_f64());
        }
        println!();
    }
    println!();

    run_checkpoint_benchmark(&engine);
}

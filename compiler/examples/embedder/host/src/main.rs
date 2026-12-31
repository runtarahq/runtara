// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! An embedder of the compiler, end to end.
//!
//! It declares its effects, gives one form of its own a meaning, compiles a workflow against
//! them and its own runtime module, satisfies the module's imports, and runs the workflow
//! twice over one store: the second run replays the first and calls no effect.
//!
//! One effect, `ids/next`, is answered by the runtime module itself, and the workflow is
//! entered through the runtime module's own entry, `start`, which the compiler is asked to
//! keep. Two more, `freight/road` and `freight/air`, are answered by one function of the
//! runtime module, which each call hands a function of this host's to call.
//!
//! ```sh
//! cd examples/embedder
//! cargo build --locked -p embedder-runtime-module --target wasm32-unknown-unknown --profile wasm-release
//! cargo run --locked -p embedder-host -- target/wasm32-unknown-unknown/wasm-release/embedder_runtime_module.wasm
//! ```

use std::collections::BTreeMap;
use std::process::ExitCode;

use runtara_compiler::workflow::{Role, compile_keeping};
use runtara_lisp::{
    CoreType, EffectDeclaration, EffectDeclarations, EffectImports, EffectName, EffectSignature,
    HandedImport, ImportName,
};
use runtara_lisp_forms::{Arg, FormCall, Forms, GExpr, Handler, LowerError};
use serde_json::{Value, json};
use wasmtime::{Caller, Engine, Extern, Linker, Module, Store};

const WORKFLOW: &str = r#"
(ns shop.quote
  (:require [runtara.core :as wf]
            [ids :as ids]
            [freight :as freight]
            [shop :as shop]))

(def config {:name "Quote"})

(defn run [data]
  (let [ticket (ids/next {})
        price (shop/price {:sku (:sku data)})
        _     (wf/log :info (str "priced " (:sku data)))
        stock ^{:fallback (fn [err] {:left 0 :why (:code err)})} (shop/stock {:sku (:sku data)})
        road  (freight/road {:grams (:grams data)})
        air   (freight/air {:grams (:grams data)})]
    {:ticket ticket
     :freight [road air]
     :total (* (:qty data) (:amount price))
     :left (:left stock)
     :why (:why stock)}))
"#;

/// A form of this embedder's: `{:fallback (fn [err] value)}` on any call gives the function's
/// value when the call fails.
///
/// The language has no such option. The compiler offers every call to [`Forms::expand`], and
/// this one answers with the call's own step, the call in it, and the function as the step's
/// handler: the general kernel has a form for exactly that. A call without the option is
/// declined, and stays a call of its effect.
struct Fallback;

impl Forms for Fallback {
    fn expand(&self, call: &FormCall<'_>) -> Option<Result<GExpr, LowerError>> {
        let Arg::Function { params, body } = call.option("fallback")? else {
            return None;
        };
        let [error] = params.as_slice() else {
            return None;
        };
        // The call as the language lowers it, without the option this form acts on.
        Some(call.call(&["fallback"]).map(|attempt| GExpr::Group {
            step: Some(call.step.clone()),
            handler: Some(Handler {
                error: error.clone(),
                body: Box::new(body.clone()),
            }),
            body: Box::new(attempt),
        }))
    }
}

/// What the host keeps across runs, and what a run did.
#[derive(Default)]
struct Host {
    store: BTreeMap<Vec<u8>, Vec<u8>>,
    /// The effects called, by name.
    calls: Vec<String>,
    /// The events the plug emitted.
    events: Vec<Value>,
}

/// An effect, imported from this embedder's own module and name. `positional` names the
/// inputs a call gives by position: `(wf/log :info "x")` gives `level` and `message`.
fn effect(name: &str, module: &str, import: &str, positional: &[&str]) -> EffectDeclaration {
    EffectDeclaration {
        name: EffectName::parse(name).expect("an effect name"),
        imports: EffectImports {
            handed: None,
            call: ImportName::new(module, import),
            start: None,
        },
        signature: EffectSignature::default(),
        positional: positional.iter().map(|name| (*name).to_string()).collect(),
        kind: None,
        clock: false,
        starts_run: None,
    }
}

/// An effect answered by the runtime module's `freight.quote`, whose call is handed the
/// host's function `carrier.<carrier>`: one 32-bit integer in, one out.
fn freight(carrier: &str) -> EffectDeclaration {
    let mut declared = effect(&format!("freight/{carrier}"), "freight", "quote", &[]);
    declared.imports.handed = Some(HandedImport {
        import: ImportName::new("carrier", carrier),
        params: vec![CoreType::I32],
        results: vec![CoreType::I32],
    });
    declared
}

fn memory(caller: &mut Caller<'_, Host>) -> wasmtime::Memory {
    match caller.get_export("memory") {
        Some(Extern::Memory(memory)) => memory,
        _ => panic!("the module exports no memory"),
    }
}

fn read(caller: &mut Caller<'_, Host>, at: i32, len: i32) -> Vec<u8> {
    let mut bytes = vec![0; len as usize];
    memory(caller)
        .read(&*caller, at as usize, &mut bytes)
        .expect("in bounds");
    bytes
}

/// Hand `bytes` to the program: into memory from its `alloc`, with their address and length
/// written at `out`.
fn give(caller: &mut Caller<'_, Host>, bytes: &[u8], out: i32) {
    let alloc = match caller.get_export("alloc") {
        Some(Extern::Func(alloc)) => alloc.typed::<i32, i32>(&*caller).expect("alloc's type"),
        _ => panic!("the module exports no `alloc`"),
    };
    let at = alloc
        .call(&mut *caller, bytes.len() as i32)
        .expect("alloc runs");
    let memory = memory(caller);
    memory
        .write(&mut *caller, at as usize, bytes)
        .expect("in bounds");
    let mut pair = [0; 8];
    pair[..4].copy_from_slice(&at.to_le_bytes());
    pair[4..].copy_from_slice(&(bytes.len() as i32).to_le_bytes());
    memory
        .write(&mut *caller, out as usize, &pair)
        .expect("in bounds");
}

/// An effect's import: `answer` gives the effect's value from its arguments, or its error.
fn effect_import(
    linker: &mut Linker<Host>,
    module: &str,
    name: &str,
    effect: &'static str,
    answer: fn(&Value) -> Result<Value, Value>,
) {
    linker
        .func_wrap(
            module,
            name,
            move |mut caller: Caller<'_, Host>,
                  _site: i32,
                  _path: i32,
                  _path_len: i32,
                  args: i32,
                  args_len: i32,
                  _expiry: i64,
                  out: i32|
                  -> i32 {
                let arguments: Value = serde_json::from_slice(&read(&mut caller, args, args_len))
                    .expect("arguments are JSON");
                caller.data_mut().calls.push(effect.to_string());
                // 0: a value. 1: an error. 2 would be "not yet".
                let (status, bytes) = match answer(&arguments["input"]) {
                    Ok(value) => (0, value),
                    Err(error) => (1, error),
                };
                give(&mut caller, bytes.to_string().as_bytes(), out);
                status
            },
        )
        .expect("defined once");
}

fn linker(engine: &Engine) -> Linker<Host> {
    let mut linker = Linker::new(engine);
    effect_import(&mut linker, "shop", "price", "shop/price", |input| {
        Ok(json!({"sku": input["sku"], "amount": 4}))
    });
    effect_import(&mut linker, "core", "log", "runtara.core/log", |_| {
        Ok(Value::Null)
    });
    effect_import(&mut linker, "shop", "stock", "shop/stock", |_| {
        Err(json!({"code": "NO_STOCK_SERVICE"}))
    });
    // The functions the freight effects' calls are handed. They are of this embedder's own
    // shape, not an effect's: the runtime module's `freight.quote` calls them.
    linker
        .func_wrap("carrier", "road", |grams: i32| grams * 2)
        .expect("defined once");
    linker
        .func_wrap("carrier", "air", |grams: i32| grams * 5)
        .expect("defined once");
    // What this embedder's plug imports.
    linker
        .func_wrap(
            "store",
            "get",
            |mut caller: Caller<'_, Host>, key: i32, key_len: i32, out: i32| -> i32 {
                let key = read(&mut caller, key, key_len);
                match caller.data().store.get(&key).cloned() {
                    Some(value) => {
                        give(&mut caller, &value, out);
                        1
                    }
                    None => 0,
                }
            },
        )
        .expect("defined once");
    linker
        .func_wrap(
            "store",
            "put",
            |mut caller: Caller<'_, Host>, key: i32, key_len: i32, value: i32, value_len: i32| {
                let key = read(&mut caller, key, key_len);
                let value = read(&mut caller, value, value_len);
                caller.data_mut().store.insert(key, value);
            },
        )
        .expect("defined once");
    linker
        .func_wrap(
            "events",
            "emit",
            |mut caller: Caller<'_, Host>, event: i32, event_len: i32| {
                let event = serde_json::from_slice(&read(&mut caller, event, event_len))
                    .expect("an event is JSON");
                caller.data_mut().events.push(event);
            },
        )
        .expect("defined once");
    linker
}

/// Run the workflow once over `host`: the status and the text `run` gave.
fn run(engine: &Engine, module: &Module, host: Host, input: &Value) -> (u32, Value, Host) {
    let mut store = Store::new(engine, host);
    let instance = linker(engine)
        .instantiate(&mut store, module)
        .expect("every import is satisfied");
    let memory = instance.get_memory(&mut store, "memory").expect("memory");
    let alloc = instance
        .get_typed_func::<i32, i32>(&mut store, "alloc")
        .expect("alloc");
    let input = input.to_string();
    let at = alloc.call(&mut store, input.len() as i32).expect("alloc");
    memory
        .write(&mut store, at as usize, input.as_bytes())
        .expect("in bounds");
    // The runtime module's own entry, which runs the workflow.
    let entry = instance
        .get_typed_func::<(i32, i32), i32>(&mut store, "start")
        .expect("start");
    let record = entry
        .call(&mut store, (at, input.len() as i32))
        .expect("start does not trap") as usize;
    let bytes = memory.data(&store);
    let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes"));
    let (status, ptr, len) = (
        word(record),
        word(record + 4) as usize,
        word(record + 8) as usize,
    );
    let text = serde_json::from_slice(&bytes[ptr..ptr + len]).expect("the text is JSON");
    (status, text, store.into_data())
}

fn main() -> ExitCode {
    let Some(runtime_path) = std::env::args().nth(1) else {
        eprintln!("usage: embedder-host <runtime module .wasm>");
        return ExitCode::from(2);
    };
    let runtime = match std::fs::read(&runtime_path) {
        Ok(bytes) => bytes,
        Err(e) => {
            eprintln!("{runtime_path}: {e}");
            return ExitCode::FAILURE;
        }
    };

    let mut effects = EffectDeclarations::new();
    effects
        .declare(effect("shop/price", "shop", "price", &[]))
        .expect("declared once");
    effects
        .declare(effect(
            "runtara.core/log",
            "core",
            "log",
            &["level", "message"],
        ))
        .expect("declared once");
    effects
        .declare(effect("shop/stock", "shop", "stock", &[]))
        .expect("declared once");

    // Declared like any effect. The runtime module exports `ids.next`, so the compiled
    // module calls that and imports nothing for it.
    effects
        .declare(effect("ids/next", "ids", "next", &[]))
        .expect("declared once");

    // Two effects with one answer in the runtime module, `freight.quote`. Each call is handed
    // a different import of the compiled module's, which this host satisfies.
    effects.declare(freight("road")).expect("declared once");
    effects.declare(freight("air")).expect("declared once");

    // `start` is the runtime module's own entry: the compiled module is to export it too.
    let compiled = compile_keeping(WORKFLOW, &effects, &Fallback, &runtime, &["start"])
        .expect("the workflow compiles");
    println!(
        "compiled: {} bytes, plug: {}",
        compiled.module.len(),
        compiled.description.has_plug
    );
    for import in &compiled.description.imports {
        println!("  imports {}.{}", import.module, import.name);
    }

    assert!(
        !compiled
            .description
            .imports
            .iter()
            .any(|import| ["ids", "freight", "runtara"].contains(&import.module.as_str())),
        "what the runtime module answers, and what it asks of the program, is not imported"
    );
    let handed: Vec<String> = compiled
        .description
        .imports
        .iter()
        .filter(|import| import.role == Role::Handed)
        .map(|import| format!("{}.{}", import.module, import.name))
        .collect();
    assert_eq!(handed, ["carrier.road", "carrier.air"]);

    let engine = Engine::default();
    let module = Module::new(&engine, &compiled.module).expect("a valid module");
    assert!(module.get_export("start").is_some());
    let input = json!({"data": {"sku": "A-1", "qty": 3, "grams": 100}});

    let (status, result, host) = run(&engine, &module, Host::default(), &input);
    println!("first run: status {status}, {result}");
    println!("  called {:?}", host.calls);
    for event in &host.events {
        println!("  event {event}");
    }
    // The stock call failed, and the form's function gave its value in its place.
    // The ticket came from the runtime module, which no import of the host's answered.
    // Each freight quote came from the host's function its call was handed.
    let expected = json!({
        "ticket": 1,
        "freight": [200, 500],
        "total": 12,
        "left": 0,
        "why": "NO_STOCK_SERVICE",
    });
    assert_eq!((status, &result), (1, &expected));
    assert_eq!(host.calls, ["shop/price", "runtara.core/log", "shop/stock"]);
    let started: Vec<&Value> = host.events.iter().map(|e| &e["event"]).collect();
    assert_eq!(
        started,
        [
            "entered", "started", "finished", "started", "finished", "started", "finished",
            "started", "finished", "started", "finished", "started", "finished"
        ]
    );
    assert_eq!(host.events[1]["step"], "ticket");
    assert_eq!(host.events[3]["step"], "price");

    // Again over the same store: the plug replays every step, and no effect is called.
    let host = Host {
        store: host.store,
        ..Host::default()
    };
    let (status, again, host) = run(&engine, &module, host, &input);
    println!("second run: status {status}, {again}");
    println!("  called {:?}", host.calls);
    for event in &host.events {
        println!("  event {event}");
    }
    assert_eq!((status, &again), (1, &result));
    assert!(host.calls.is_empty());
    let replayed: Vec<&Value> = host.events.iter().map(|e| &e["event"]).collect();
    assert_eq!(
        replayed,
        [
            "entered", "replayed", "replayed", "replayed", "replayed", "replayed", "replayed"
        ]
    );
    println!("ok");
    ExitCode::SUCCESS
}

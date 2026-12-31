// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A fake host for compiled workflows: an in-memory store, a settable clock, and effects that
//! answer from a script with a value, an error, or "not yet".
//!
//! For tests, here and in an embedder: it runs a module `runtara_compiler::workflow::compile`
//! made, in wasmtime, satisfying every import the module's description lists.
//!
//! ```ignore
//! let compiled = compile(source, &declarations(&["store/get-order"], &[]), runtime)?;
//! let module = Module::new(&engine, &compiled.module)?;
//! let mut host = Host::default();
//! host.script("store/get-order", Answer::Value(json!({"total": 12})));
//! let (ended, host) = run(&engine, &module, &compiled.description, host, &input);
//! ```
//!
//! A suspended program is resumed by calling [`run`] again with the host the last call gave
//! back: its store holds what the durable plug recorded.

pub mod forms;

use std::collections::{BTreeMap, VecDeque};

use runtara_compiler::workflow::{Description, Role};
use runtara_lisp::{
    EffectDeclaration, EffectDeclarations, EffectImports, EffectInput, EffectName, EffectSignature,
    ImportName,
};
use serde_json::{Value, json};
use wasmtime::{Caller, Engine, Extern, Linker, Module, Store};

/// What an effect's import answers.
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    Value(Value),
    Error(Value),
    /// "Not yet", with what would wake the program.
    NotYet(Value),
}

/// One call of an effect's import that the host answered with a value or an error.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub effect: String,
    /// The arguments as the import received them: `input`, and `options` when given.
    pub arguments: Value,
}

/// The host's state. It outlives an instance: a suspended program is run again over it.
#[derive(Debug, Default)]
pub struct Host {
    /// What each effect answers next, by its name.
    pub script: BTreeMap<String, VecDeque<Answer>>,
    /// The time, in milliseconds: what `runtara.core/now` answers when the script has nothing
    /// for it, and what a call's expiry is held against.
    pub clock: i64,
    /// How long each answered call takes: the clock moves on by this much after it.
    pub call_takes: i64,
    /// What `runtara.core/get-state` answers when the script has nothing for it;
    /// `runtara.core/set-state` merges its input into it.
    pub state: serde_json::Map<String, Value>,
    /// The durable plug's store.
    pub store: BTreeMap<Vec<u8>, Vec<u8>>,
    /// A host whose imports wait: a scripted "not yet" is passed over, as with no plug.
    pub waits: bool,
    /// The calls answered with a value or an error, in order.
    pub calls: Vec<Call>,
    /// How many calls were answered "not yet".
    pub not_yet: usize,
    /// How many times the plug read and wrote the store.
    pub gets: usize,
    pub puts: usize,
    /// The key of every put, in order.
    pub put_keys: Vec<Vec<u8>>,
    /// The calls that were started and not yet taken, by ticket: the effect, its arguments
    /// and its expiry.
    pub started: BTreeMap<u32, (String, Value, i64)>,
    /// What the program asked of the host, in order: `call`, `start` and `take` with the
    /// effect's name, and `wait` with how many tickets.
    pub events: Vec<String>,
    /// What the last run took where it suspended, as JSON: read from the runtime module's
    /// `rt_snapshot_taken` where the module exports it (a compile that keeps it), and `None`
    /// where it does not or nothing was taken.
    pub snapshot: Option<Value>,
    /// A host that crashes: when it has answered this many calls with a value or an error,
    /// the next call traps, as a process that dies in the middle of a run, and nothing the
    /// call would have done is done. It crashes once; `None` after.
    pub crash_at: Option<usize>,
    /// A host that crashes on store persistence: once `puts` reaches this count (after
    /// persisting that `put` to [`Host::store`], or before the first `put` if `Some(0)`
    /// when `puts == 0`), the `put` call traps as a process that dies during persistence.
    /// It crashes once; `None` after.
    pub crash_at_put: Option<usize>,
    /// Whether the last run ended in a crash ([`Host::crash_at`] or [`Host::crash_at_put`]).
    pub crashed: bool,
}

impl Host {
    /// Configure [`Host::crash_at_put`] in builder style: traps once `puts` reaches `at`.
    pub fn with_crash_at_put(mut self, at: usize) -> Self {
        self.crash_at_put = Some(at);
        self
    }

    /// Configure [`Host::crash_at_put`]: traps once `puts` reaches `at`.
    pub fn crash_after_puts(&mut self, at: usize) {
        self.crash_at_put = Some(at);
    }

    /// Total number of `put` operations persisted to [`Host::store`].
    pub fn puts(&self) -> usize {
        self.puts
    }

    /// Keys written to [`Host::store`] by `put`, in order.
    pub fn put_keys(&self) -> &[Vec<u8>] {
        &self.put_keys
    }

    pub fn script(&mut self, effect: &str, answer: Answer) {
        self.script
            .entry(effect.to_string())
            .or_default()
            .push_back(answer);
    }

    /// Whether every scripted answer was given.
    pub fn script_is_spent(&self) -> bool {
        self.script.values().all(VecDeque::is_empty)
    }

    /// Answer a call of `effect` that must have answered by `expiry`, or -1 for no limit. A
    /// call made after its expiry fails, as an embedder's import must make it.
    fn answer(&mut self, effect: &str, arguments: &Value, expiry: i64) -> Answer {
        if expiry >= 0 && self.clock > expiry {
            self.calls.push(Call {
                effect: effect.to_string(),
                arguments: arguments.clone(),
            });
            return Answer::Error(json!({
                "code": "DEADLINE_EXCEEDED",
                "message": format!("`{effect}` was called after its deadline"),
            }));
        }
        let answer = self.answer_in_time(effect, arguments);
        if !matches!(answer, Answer::NotYet(_)) {
            self.clock += self.call_takes;
        }
        answer
    }

    fn answer_in_time(&mut self, effect: &str, arguments: &Value) -> Answer {
        let scripted = self.script.get_mut(effect);
        let mut next = scripted.and_then(VecDeque::pop_front);
        while self.waits && matches!(next, Some(Answer::NotYet(_))) {
            next = self.script.get_mut(effect).and_then(VecDeque::pop_front);
        }
        let input = arguments.get("input").cloned().unwrap_or(Value::Null);
        let answer = next.unwrap_or_else(|| match effect {
            // The effects of `runtara.core` this host knows have an answer of their own.
            "runtara.core/now" => Answer::Value(json!(self.clock)),
            "runtara.core/log" | "runtara.core/delay" => Answer::Value(Value::Null),
            // An effect of `echo` answers with what it was given: a record then says which
            // call wrote it.
            echo if echo.starts_with("echo/") => Answer::Value(json!({"echo": input.clone()})),
            "runtara.core/get-state" => Answer::Value(Value::Object(self.state.clone())),
            "runtara.core/set-state" => {
                if let Value::Object(values) = &input {
                    self.state.extend(values.clone());
                }
                Answer::Value(Value::Null)
            }
            _ => Answer::Error(json!({
                "code": "UNSCRIPTED",
                "message": format!("the script has no answer for `{effect}`"),
            })),
        });
        match &answer {
            Answer::NotYet(_) => self.not_yet += 1,
            _ => self.calls.push(Call {
                effect: effect.to_string(),
                arguments: arguments.clone(),
            }),
        }
        answer
    }
}

/// The effects of `runtara.core` this host knows, as an embedder would declare them: each
/// with the inputs a call gives by position, and the kind of step it is.
const CORE: [(&str, &[&str], &str); 10] = [
    ("set-state", &[], "SetState"),
    ("get-state", &[], "GetState"),
    ("now", &[], "Now"),
    ("rand", &[], "Random"),
    ("rand-int", &["n"], "Random"),
    ("random-uuid", &[], "Random"),
    ("log", &["level", "message"], "Log"),
    ("delay", &["durationMs"], "Delay"),
    ("wait-for-instances", &["instanceIds"], "WaitForInstances"),
    ("wait-for-signal", &[], "WaitForSignal"),
];

/// Declarations for the effects of `runtara.core` this host knows and for each of `others`,
/// every one imported from the module `effects` under its own name. `required` names inputs a
/// call must give, as `(effect, input)`.
///
/// Nothing here is the language's: `runtara.core` is a namespace of effects like any other,
/// and this is what one embedder declares in it.
pub fn declarations(others: &[&str], required: &[(&str, &str)]) -> EffectDeclarations {
    declarations_that_start(others, required, false)
}

/// [`declarations`], where with `start` every effect can also be started: its start import
/// is its name followed by `!start`.
pub fn declarations_that_start(
    others: &[&str],
    required: &[(&str, &str)],
    start: bool,
) -> EffectDeclarations {
    let core = CORE.map(|(member, positional, kind)| {
        (format!("runtara.core/{member}"), positional, Some(kind))
    });
    let mut declarations = EffectDeclarations::new();
    let named = core
        .iter()
        .map(|(name, positional, kind)| (name.as_str(), *positional, *kind))
        .chain(others.iter().map(|name| (*name, &[][..], None)));
    for (name, positional, kind) in named {
        let parsed = EffectName::parse(name).unwrap_or_else(|| panic!("`{name}` is no effect"));
        if declarations
            .get(parsed.namespace(), parsed.member())
            .is_some()
        {
            continue;
        }
        let inputs = required
            .iter()
            .filter(|(effect, _)| *effect == name)
            .map(|(_, input)| EffectInput::new(*input, None, true))
            .collect();
        declarations
            .declare(EffectDeclaration {
                name: parsed,
                imports: EffectImports {
                    handed: None,
                    call: ImportName::new("effects", name),
                    start: start.then(|| ImportName::new("effects", &format!("{name}!start"))),
                },
                signature: EffectSignature {
                    inputs,
                    output: Default::default(),
                },
                positional: positional.iter().map(|p| (*p).to_string()).collect(),
                kind: kind.map(str::to_string),
                clock: name == "runtara.core/now",
                starts_run: None,
            })
            .unwrap();
    }
    declarations
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq)]
pub enum Ended {
    Value(Value),
    Error(Value),
    Suspended(Value),
    Aborted(Value),
}

fn memory_of(caller: &mut Caller<'_, Host>) -> wasmtime::Memory {
    match caller.get_export("memory") {
        Some(Extern::Memory(memory)) => memory,
        _ => panic!("the module exports no memory"),
    }
}

fn read(caller: &mut Caller<'_, Host>, at: i32, len: i32) -> Vec<u8> {
    let memory = memory_of(caller);
    let mut bytes = vec![0; len as usize];
    memory.read(&*caller, at as usize, &mut bytes).unwrap();
    bytes
}

/// Write `bytes` into memory from the program's `alloc`, and their address and length at
/// `out`.
fn give(caller: &mut Caller<'_, Host>, bytes: &[u8], out: i32) {
    let alloc = match caller.get_export("alloc") {
        Some(Extern::Func(alloc)) => alloc.typed::<i32, i32>(&*caller).unwrap(),
        _ => panic!("the module exports no `alloc`"),
    };
    let at = alloc.call(&mut *caller, bytes.len() as i32).unwrap();
    let memory = memory_of(caller);
    memory.write(&mut *caller, at as usize, bytes).unwrap();
    let mut pair = [0; 8];
    pair[..4].copy_from_slice(&at.to_le_bytes());
    pair[4..].copy_from_slice(&(bytes.len() as i32).to_le_bytes());
    memory.write(&mut *caller, out as usize, &pair).unwrap();
}

/// Hand an answer to the program: its bytes at `out`, and its status.
fn answered(caller: &mut Caller<'_, Host>, answer: Answer, out: i32) -> i32 {
    let (status, value) = match answer {
        Answer::Value(value) => (0, value),
        Answer::Error(error) => (1, error),
        Answer::NotYet(wake) => (2, wake),
    };
    give(caller, value.to_string().as_bytes(), out);
    status
}

/// Run a compiled workflow once, in an instance of its own, over `host`. The host is given
/// back with what the run did to it.
pub fn run(
    engine: &Engine,
    module: &Module,
    description: &Description,
    host: Host,
    input: &Value,
) -> (Ended, Host) {
    let mut linker: Linker<Host> = Linker::new(engine);
    for import in &description.imports {
        let effect = import.effects.first().map(ToString::to_string);
        match import.role {
            Role::Call => {
                let effect = effect.expect("a call import names its effect");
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
                              expiry: i64,
                              out: i32|
                              -> wasmtime::Result<i32> {
                            let host = caller.data_mut();
                            if host.crash_at == Some(host.calls.len()) {
                                host.crash_at = None;
                                host.crashed = true;
                                return Err(wasmtime::Error::msg("the host crashed"));
                            }
                            let arguments: Value =
                                serde_json::from_slice(&read(&mut caller, args, args_len))
                                    .expect("an effect's arguments are JSON");
                            caller.data_mut().events.push(format!("call {effect}"));
                            let answer = caller.data_mut().answer(&effect, &arguments, expiry);
                            Ok(answered(&mut caller, answer, out))
                        },
                    )
                    .unwrap();
            }
            Role::Start => {
                let effect = effect.expect("a start import names its effect");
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
                                serde_json::from_slice(&read(&mut caller, args, args_len))
                                    .expect("an effect's arguments are JSON");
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
                        |mut caller: Caller<'_, Host>, ticket: i32, out: i32| -> i32 {
                            let host = caller.data_mut();
                            let (effect, arguments, expiry) = host
                                .started
                                .remove(&(ticket as u32))
                                .expect("a ticket the host gave");
                            host.events.push(format!("take {effect}"));
                            let answer = host.answer(&effect, &arguments, expiry);
                            answered(&mut caller, answer, out)
                        },
                    )
                    .unwrap();
            }
            Role::Plug if import.name == "get" => {
                linker
                    .func_wrap(
                        &import.module,
                        "get",
                        |mut caller: Caller<'_, Host>, key: i32, key_len: i32, out: i32| -> i32 {
                            let key = read(&mut caller, key, key_len);
                            caller.data_mut().gets += 1;
                            match caller.data().store.get(&key).cloned() {
                                Some(value) => {
                                    give(&mut caller, &value, out);
                                    1
                                }
                                None => 0,
                            }
                        },
                    )
                    .unwrap();
            }
            // A function an effect's call is handed is the embedder's own, and of its own
            // shape: this host has none, and a module that imports one does not instantiate.
            Role::Handed => {}
            Role::Plug => {
                linker
                    .func_wrap(
                        &import.module,
                        "put",
                        |mut caller: Caller<'_, Host>,
                         key: i32,
                         key_len: i32,
                         value: i32,
                         value_len: i32|
                         -> wasmtime::Result<()> {
                            let key = read(&mut caller, key, key_len);
                            let value = read(&mut caller, value, value_len);
                            let host = caller.data_mut();
                            if host.crash_at_put == Some(0) && host.puts == 0 {
                                host.crash_at_put = None;
                                host.crashed = true;
                                return Err(wasmtime::Error::msg("the host crashed"));
                            }
                            host.puts += 1;
                            host.put_keys.push(key.clone());
                            host.store.insert(key, value);
                            if host.crash_at_put == Some(host.puts) {
                                host.crash_at_put = None;
                                host.crashed = true;
                                return Err(wasmtime::Error::msg("the host crashed"));
                            }
                            Ok(())
                        },
                    )
                    .unwrap();
            }
        }
    }
    let mut store = Store::new(engine, host);
    let instance = linker
        .instantiate(&mut store, module)
        .expect("the host satisfies every import");
    let memory = instance.get_memory(&mut store, "memory").unwrap();
    let alloc = instance
        .get_typed_func::<i32, i32>(&mut store, "alloc")
        .unwrap();
    let input = input.to_string();
    let at = alloc.call(&mut store, input.len() as i32).unwrap();
    memory
        .write(&mut store, at as usize, input.as_bytes())
        .unwrap();
    let function = instance
        .get_typed_func::<(i32, i32), i32>(&mut store, "run")
        .unwrap();
    store.data_mut().crashed = false;
    let record = match function.call(&mut store, (at, input.len() as i32)) {
        Ok(record) => record as usize,
        Err(_) if store.data().crashed => {
            let ended = Ended::Aborted(json!({"code": "HOST_CRASHED"}));
            return (ended, store.into_data());
        }
        Err(e) => panic!("`run` trapped: {e}"),
    };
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
    let value: Value = serde_json::from_slice(&text)
        .unwrap_or_else(|e| panic!("the run's text is not JSON ({e}): {text:?}"));
    let taken = instance
        .get_typed_func::<(), i32>(&mut store, "rt_snapshot_taken")
        .ok()
        .map(|taken| taken.call(&mut store, ()).unwrap() as usize)
        .filter(|at| *at != 0)
        .map(|at| {
            let (ptr, len) = (word(&store, at), word(&store, at + 4));
            let mut bytes = vec![0; len];
            memory.read(&store, ptr, &mut bytes).unwrap();
            serde_json::from_slice(&bytes).expect("what was taken is JSON")
        });
    store.data_mut().snapshot = taken;
    let ended = match status {
        1 => Ended::Value(value),
        0 => Ended::Error(value),
        2 => Ended::Suspended(value),
        3 => Ended::Aborted(value),
        other => panic!("`run` gave the status {other}"),
    };
    (ended, store.into_data())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_crash_at_put_builders_and_accessors() {
        let mut host = Host::default().with_crash_at_put(2);
        assert_eq!(host.crash_at_put, Some(2));
        assert_eq!(host.puts(), 0);
        assert!(host.put_keys().is_empty());

        host.crash_after_puts(5);
        assert_eq!(host.crash_at_put, Some(5));
    }
}

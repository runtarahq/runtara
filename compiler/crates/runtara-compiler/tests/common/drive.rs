// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Driving a workflow to its end over the durable plug and the fake host: run again after
//! each suspension and each crash, with a store that keeps the captures it is offered, some
//! of them, or none.

use runtara_compiler::workflow::{Compiled, compile_with};
use runtara_test_host::forms::TestForms;
use runtara_test_host::{Answer, Call, Ended, Host, declarations_that_start, run};
use serde_json::{Value, json};
use wasmtime::{Engine, Module};

use super::durable_runtime_bytes;

/// The run's key the durable plug keeps its capture under.
pub const CAPTURE: &[u8] = b"_c";

/// A workflow compiled under the durable plug, and its module ready to run.
pub struct Ready {
    pub compiled: Compiled,
    pub engine: Engine,
    pub module: Module,
}

/// Compile `source`, a whole workflow, with the effects of `store`, `mail` and `echo`
/// declared beside those of `runtara.core`.
pub fn ready(source: &str) -> Ready {
    ready_starting(source, false)
}

/// [`ready`], where with `start` every effect can also be started: a parallel form's
/// bodies then run in waves, starting their calls ahead of their turn.
pub fn ready_starting(source: &str, start: bool) -> Ready {
    let declared = declarations_that_start(&["store/get-order", "mail/send", "echo/e"], &[], start);
    let forms = TestForms::new(&declared);
    let compiled = compile_with(source, &declared, &forms, durable_runtime_bytes())
        .unwrap_or_else(|e| panic!("{e}\n{source}"));
    let engine = Engine::default();
    let module = Module::new(&engine, &compiled.module).unwrap();
    Ready {
        compiled,
        engine,
        module,
    }
}

/// Which captures the store keeps.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Keeps {
    /// None: every resume replays from the start.
    None,
    Every,
    /// One in this many: the others are not kept, and the one kept before stays.
    OneIn(usize),
}

/// When the host crashes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Crash {
    Never,
    /// In every run, once it has answered this many calls.
    EveryRun(usize),
    /// Once, when it has answered this many calls in all.
    Once(usize),
    /// In every run, right after the next store `put` completes.
    AfterPut,
}

/// How a workflow ended, driven to its end.
#[derive(Debug)]
pub struct Driven {
    pub ended: Ended,
    pub calls: Vec<Call>,
    /// The store's reads, in all the runs.
    pub gets: usize,
    pub runs: usize,
    pub crashes: usize,
}

/// Run `ready` until it ends: again after each suspension, and after each crash.
pub fn drive(
    ready: &Ready,
    data: &Value,
    script: &[(&str, Answer)],
    keeps: Keeps,
    crash: Crash,
) -> Driven {
    let Ready {
        compiled,
        engine,
        module,
    } = ready;
    let mut host = Host::default();
    for (effect, answer) in script {
        host.script(effect, answer.clone());
    }
    if let Crash::Once(at) = crash {
        host.crash_at = Some(at);
    }
    let input = json!({"data": data, "variables": {}, "run": {}});
    let (mut suspensions, mut runs, mut crashes) = (0, 0, 0);
    loop {
        runs += 1;
        assert!(runs < 5_000, "the workflow does not end");
        let kept: Vec<(Vec<u8>, Vec<u8>)> = host
            .store
            .iter()
            .filter(|(k, _)| k.ends_with(b"_c"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if let Crash::EveryRun(n) = crash {
            host.crash_at = Some(host.calls.len() + n);
        }
        if matches!(crash, Crash::AfterPut) {
            host.crash_at_put = Some(host.puts + 1);
        }
        let (ended, after) = run(engine, module, &compiled.description, host, &input);
        host = after;
        if host.crashed {
            crashes += 1;
            assert!(crashes < 5_000, "the workflow crashes without end");
            continue;
        }
        let Ended::Suspended(_) = ended else {
            return Driven {
                ended,
                calls: host.calls,
                gets: host.gets,
                runs,
                crashes,
            };
        };
        suspensions += 1;
        let keep = match keeps {
            Keeps::None => false,
            Keeps::Every => true,
            Keeps::OneIn(n) => suspensions % n == 0,
        };
        if !keep {
            host.store.retain(|k, _| !k.ends_with(b"_c"));
            for (k, v) in kept {
                host.store.insert(k, v);
            }
        }
    }
}

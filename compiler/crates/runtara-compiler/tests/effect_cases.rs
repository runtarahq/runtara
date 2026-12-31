// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The language's effect cases: `effect_cases.txt` beside `cases.tsv` in `runtara-lisp`.
//!
//! Each case is compiled and run over the fake host three ways, and must give its recorded
//! calls and result each time:
//!
//! - with no plug, where the host's imports wait;
//! - with the durable plug, run again after each suspension until it ends: resumed from the
//!   capture the plug keeps where it suspended, and again with a store that keeps none, so
//!   that each resume replays from the start;
//! - with the durable plug once more over the store that run left, where it must end the
//!   same way without calling any effect.
//!
//! A case with parallel bodies runs all three again with effects that can be started, so that
//! its bodies' calls overlap: it must give the same result and make the same calls, in
//! whatever order.

mod common;

use std::collections::BTreeMap;
use std::path::Path;

use common::{durable_runtime_bytes, runtime_bytes};
use runtara_compiler::workflow::{compile_keeping, compile_with};
use runtara_test_host::forms::TestForms;
use runtara_test_host::{Answer, Call, Ended, Host, declarations_that_start, run};
use serde_json::{Value, json};
use wasmtime::{Engine, Module};

const HEADER: &str = "(ns case (:require [runtara.core :as wf] [store :as store] \
                      [mail :as mail]))\n(def config {:name \"Case\"})\n";

#[derive(Debug, Clone, PartialEq)]
enum Expected {
    Value(Value),
    Error(Value),
    ErrorCode(String),
}

#[derive(Debug, Default)]
struct Case {
    line: usize,
    title: String,
    program: String,
    input: Value,
    require: Vec<(String, String)>,
    script: Vec<(String, Answer)>,
    calls: Vec<Call>,
    /// How many times the program runs under the durable plug before it ends, where that is
    /// not one more than the script's "not yet" answers: parallel bodies suspend together.
    runs: Option<usize>,
    /// Whether the calls may come in any order: parallel bodies that wait are answered in
    /// one order by a host that waits and in another by a program that suspends.
    any_order: bool,
    /// How many milliseconds each answered call takes on the host's clock.
    time: i64,
    /// The source of each workflow the program runs in place, by its namespace.
    children: BTreeMap<String, String>,
    result: Option<Expected>,
}

fn json_of(text: &str, line: usize) -> Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("line {line}: `{text}` is not JSON: {e}"))
}

fn cases() -> Vec<Case> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../runtara-lisp/tests/language_cases/effect_cases.txt");
    let text = std::fs::read_to_string(path).expect("read effect_cases.txt");
    let mut cases: Vec<Case> = Vec::new();
    let mut section = "";
    let mut child = String::new();
    for (i, raw) in text.lines().enumerate() {
        let line = i + 1;
        if let Some(title) = raw.strip_prefix("=== ") {
            cases.push(Case {
                line,
                title: title.to_string(),
                input: json!({}),
                ..Case::default()
            });
            section = "program";
            continue;
        }
        let Some(case) = cases.last_mut() else {
            assert!(
                raw.is_empty() || raw.starts_with('#'),
                "line {line}: text before the first case"
            );
            continue;
        };
        if raw == "--- calls, in any order" {
            case.any_order = true;
            section = "calls";
            continue;
        }
        if let Some(namespace) = raw.strip_prefix("--- child ") {
            child = namespace.trim().to_string();
            case.children.insert(child.clone(), String::new());
            section = "child";
            continue;
        }
        if let Some(name) = raw.strip_prefix("--- ") {
            section = match name {
                "input" => "input",
                "require" => "require",
                "script" => "script",
                "calls" => "calls",
                "runs" => "runs",
                "time" => "time",
                "result" => "result",
                other => panic!("line {line}: no section `{other}`"),
            };
            continue;
        }
        if section == "program" {
            case.program.push_str(raw);
            case.program.push('\n');
            continue;
        }
        if section == "child" {
            let source = case.children.get_mut(&child).expect("the child was begun");
            source.push_str(raw);
            source.push('\n');
            continue;
        }
        if raw.trim().is_empty() {
            continue;
        }
        match section {
            "input" => case.input = json_of(raw, line),
            "require" => {
                let (effect, input) = raw
                    .split_once(' ')
                    .unwrap_or_else(|| panic!("line {line}: `effect input`"));
                case.require.push((effect.to_string(), input.to_string()));
            }
            "script" => {
                let mut parts = raw.splitn(3, ' ');
                let (effect, arrow, value) = (
                    parts.next().unwrap(),
                    parts.next().unwrap_or(""),
                    json_of(parts.next().unwrap_or(""), line),
                );
                let answer = match arrow {
                    "=>" => Answer::Value(value),
                    "!>" => Answer::Error(value),
                    "~>" => Answer::NotYet(value),
                    other => panic!("line {line}: no answer `{other}`"),
                };
                case.script.push((effect.to_string(), answer));
            }
            "calls" => {
                let (effect, arguments) = raw
                    .split_once(' ')
                    .unwrap_or_else(|| panic!("line {line}: `effect arguments`"));
                case.calls.push(Call {
                    effect: effect.to_string(),
                    arguments: json_of(arguments, line),
                });
            }
            "time" => {
                case.time = raw
                    .trim()
                    .parse()
                    .unwrap_or_else(|_| panic!("line {line}: milliseconds"));
            }
            "runs" => {
                case.runs = Some(
                    raw.trim()
                        .parse()
                        .unwrap_or_else(|_| panic!("line {line}: a number of runs")),
                );
            }
            "result" => {
                assert!(case.result.is_none(), "line {line}: a second result");
                case.result = Some(if let Some(code) = raw.strip_prefix("!code ") {
                    Expected::ErrorCode(code.to_string())
                } else if let Some(error) = raw.strip_prefix("! ") {
                    Expected::Error(json_of(error, line))
                } else if let Some(value) = raw.strip_prefix("= ") {
                    Expected::Value(json_of(value, line))
                } else {
                    panic!("line {line}: a result is `= value`, `! error` or `!code CODE`")
                });
            }
            _ => unreachable!(),
        }
    }
    for case in &cases {
        assert!(
            case.result.is_some(),
            "line {}: `{}` has no result",
            case.line,
            case.title
        );
    }
    assert!(cases.len() >= 61, "effect_cases.txt lost its cases");
    cases
}

fn host_for(case: &Case, waits: bool) -> Host {
    let mut host = Host {
        waits,
        call_takes: case.time,
        ..Host::default()
    };
    for (effect, answer) in &case.script {
        host.script(effect, answer.clone());
    }
    host
}

/// What is wrong with how a run ended and what it called, if anything.
fn check(case: &Case, ended: &Ended, host: &Host, any_order: bool) -> Result<(), String> {
    let expected = case.result.as_ref().expect("checked");
    let ends_as_expected = match (expected, ended) {
        (Expected::Value(want), Ended::Value(got)) => want == got,
        (Expected::Error(want), Ended::Error(got)) => want == got,
        (Expected::ErrorCode(code), Ended::Error(got)) => got["code"] == code.as_str(),
        _ => false,
    };
    if !ends_as_expected {
        return Err(format!("ended with {ended:?}, expected {expected:?}"));
    }
    let sorted = |calls: &[Call]| {
        let mut calls: Vec<String> = calls
            .iter()
            .map(|call| format!("{} {}", call.effect, call.arguments))
            .collect();
        calls.sort();
        calls
    };
    let same_calls = if case.any_order || any_order {
        sorted(&host.calls) == sorted(&case.calls)
    } else {
        host.calls == case.calls
    };
    if !same_calls {
        return Err(format!(
            "called {:#?}\n    expected {:#?}",
            host.calls, case.calls
        ));
    }
    if !host.script_is_spent() {
        return Err(format!("left answers in the script: {:?}", host.script));
    }
    Ok(())
}

/// Where a run suspended at a site with a live map, a capture took a value for each of the
/// map's entries, in the snapshot encoding, and refused nothing; at one with none, or where
/// the run did not suspend, it took nothing.
fn check_capture(
    ended: &Ended,
    host: &Host,
    description: &runtara_compiler::workflow::Description,
) -> Result<(), String> {
    let taken = match (ended, &host.snapshot) {
        (Ended::Suspended(_), Some(taken)) => taken,
        (_, None) => return Ok(()),
        (_, Some(taken)) => return Err(format!("took {taken} where it did not suspend")),
    };
    if let Some(why) = taken.get("refused") {
        return Err(format!("the capture was refused: {why}"));
    }
    let branch = taken["branch"].as_u64().ok_or("no branch")? as usize;
    let pc = taken["pc"].as_u64().ok_or("no pc")? as u32;
    let Some(live) = description.branches.get(branch).and_then(|b| b.get(&pc)) else {
        return Err(format!(
            "took {taken} at branch {branch} pc {pc}, which has no live map"
        ));
    };
    let values = runtara_lisp_rt::snapshot::decode(&taken["values"]).map_err(|e| e.0)?;
    if values.len() != live.len() {
        return Err(format!("took {} values for {live:?}", values.len()));
    }
    Ok(())
}

#[test]
fn every_effect_case_gives_its_result_with_no_plug_and_with_the_durable_plug() {
    let engine = Engine::default();
    let mut failures = Vec::new();
    let mut suspensions = 0;
    let cases = cases();
    for case in &cases {
        let mut fail = |mode: &str, why: String| {
            failures.push(format!(
                "line {}: {} [{mode}]\n    {why}",
                case.line, case.title
            ));
        };
        let effects = ["store/get-order", "mail/send"];
        let required: Vec<(&str, &str)> = case
            .require
            .iter()
            .map(|(effect, input)| (effect.as_str(), input.as_str()))
            .collect();
        // A program with parallel bodies runs again with effects that can be started: its
        // bodies' calls then overlap, and it must give the same.
        let parallel = case.program.contains("future") || case.program.contains("pmap");
        for start in [false, true] {
            if start && !parallel {
                continue;
            }
            let mode = |name: &str| match start {
                true => format!("{name}, calls started"),
                false => name.to_string(),
            };
            let declared = declarations_that_start(&effects, &required, start);
            // The forms an embedder would supply: here, the test host's.
            let mut forms = TestForms::new(&declared);
            forms.children = case.children.clone();
            // A program that begins its own file has its own requires.
            let source = match case.program.trim_start().starts_with("(ns") {
                true => case.program.clone(),
                false => format!("{HEADER}{}", case.program),
            };
            let input = json!({"data": case.input, "variables": {}, "run": {}});
            let not_yet = case
                .script
                .iter()
                .filter(|(_, answer)| matches!(answer, Answer::NotYet(_)))
                .count();

            // With no plug.
            let plain = match compile_with(&source, &declared, &forms, runtime_bytes()) {
                Ok(compiled) => compiled,
                Err(e) => {
                    fail(&mode("compiling"), e.to_string());
                    continue;
                }
            };
            let module = Module::new(&engine, &plain.module).expect("wasmtime compiles the module");
            let (ended, host) = run(
                &engine,
                &module,
                &plain.description,
                host_for(case, true),
                &input,
            );
            if let Err(why) = check(case, &ended, &host, start) {
                fail(&mode("no plug"), why);
            }
            if (host.gets, host.puts) != (0, 0) {
                fail(&mode("no plug"), "the store was used".to_string());
            }

            // With the durable plug, resumed until it ends. The module keeps what a capture
            // took where it suspends, so that each can be checked.
            let durable = compile_keeping(
                &source,
                &declared,
                &forms,
                durable_runtime_bytes(),
                &["rt_snapshot_taken"],
            )
            .expect("compiles");
            let module =
                Module::new(&engine, &durable.module).expect("wasmtime compiles the module");
            // Resumed from each capture the plug keeps, and again with a store that keeps
            // none, so that each resume replays from the start.
            let mut finished = None;
            for keep in [true, false] {
                let mode = |name: &str| match keep {
                    true => mode(name),
                    false => mode(&format!("{name}, no capture kept")),
                };
                let mut host = host_for(case, false);
                let expected_runs = case.runs.unwrap_or(not_yet + 1);
                let mut runs = 0;
                let ended = loop {
                    let (ended, after) = run(&engine, &module, &durable.description, host, &input);
                    host = after;
                    runs += 1;
                    if !keep {
                        host.store.retain(|k, _| !k.ends_with(b"_c"));
                    }
                    if let Err(why) = check_capture(&ended, &host, &durable.description) {
                        fail(&mode("durable plug, captured"), why);
                    }
                    match ended {
                        Ended::Suspended(_) if runs <= not_yet => {}
                        other => break other,
                    }
                };
                if let Err(why) = check(case, &ended, &host, start) {
                    fail(&mode("durable plug"), why);
                }
                if host.not_yet != not_yet || runs != expected_runs {
                    fail(
                        &mode("durable plug"),
                        format!(
                            "suspended {} times in {runs} runs; the script has {not_yet}",
                            host.not_yet
                        ),
                    );
                }
                if !start && keep {
                    suspensions += not_yet;
                }
                if keep {
                    finished = Some((ended, host));
                }
            }
            let (ended, host) = finished.expect("resumed with captures kept");

            // Once more over the same store: nothing is called and nothing is recorded.
            let (calls, puts) = (host.calls.len(), host.puts);
            let (again, host) = run(&engine, &module, &durable.description, host, &input);
            if again != ended {
                fail(
                    &mode("durable plug, replayed"),
                    format!("ended with {again:?}, not {ended:?}"),
                );
            }
            if host.calls.len() != calls || host.not_yet != not_yet {
                fail(
                    &mode("durable plug, replayed"),
                    format!("called an effect again: {:?}", &host.calls[calls..]),
                );
            }
            if host.puts != puts {
                fail(
                    &mode("durable plug, replayed"),
                    "recorded something again".to_string(),
                );
            }
        }
    }
    println!(
        "{} effect cases, each with no plug, with the durable plug restored and replayed, and \
         replayed whole; {} suspensions resumed",
        cases.len(),
        suspensions
    );
    assert!(
        failures.is_empty(),
        "{} failure(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

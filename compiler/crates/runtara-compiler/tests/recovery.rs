// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Recovery, end to end: each workflow in `tests/recovery` is run to its end over the
//! durable plug, as a host would run it, through suspensions and crashes.
//!
//! A workflow's header gives its input (`data:`), what its effects answer (`script:`, in the
//! effect cases' notation, with `repeat N: a | b` for lines said N times over) and its
//! result (`result:`). It must give that result:
//!
//! - resumed from the start each time, with a store that keeps no capture;
//! - resumed from every capture, from one in two, and from one in three;
//! - with each of those, crashed once at each of its calls in turn, crashed in every
//!   run after its first call, and crashed after every store `put`;
//!
//! and call the same effects in the same order each way: where it has parallel bodies,
//! whose calls a crash can reorder, the same calls in any order. A workflow with parallel
//! bodies is run all those ways again with effects that can be started, so that its bodies
//! run in waves. Resumed from captures, it reads
//! the store less than resumed from the start, where it suspends often.

mod common;

use std::path::Path;

use common::drive::{Crash, Driven, Keeps, drive, ready_starting};
use runtara_test_host::{Answer, Ended};
use serde_json::{Value, json};

/// A workflow and what its header says of it.
struct Workflow {
    name: String,
    source: String,
    data: Value,
    script: Vec<(String, Answer)>,
    result: Ended,
}

fn answer(line: &str) -> (String, Answer) {
    for (arrow, make) in [
        ("=>", Answer::Value as fn(Value) -> Answer),
        ("!>", Answer::Error),
        ("~>", Answer::NotYet),
    ] {
        if let Some((effect, value)) = line.split_once(arrow) {
            let value =
                serde_json::from_str(value.trim()).unwrap_or_else(|e| panic!("{line}: {e}"));
            return (effect.trim().to_string(), make(value));
        }
    }
    panic!("not an answer: {line}");
}

fn workflows() -> Vec<Workflow> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recovery");
    let mut paths: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "rt"))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let source = std::fs::read_to_string(&path).unwrap();
            let header = source
                .lines()
                .take_while(|line| line.starts_with(';'))
                .map(|line| line.trim_start_matches(';').trim());
            let (mut data, mut script, mut result, mut in_script) =
                (json!({}), Vec::new(), None, false);
            for line in header {
                if let Some(value) = line.strip_prefix("data:") {
                    data = serde_json::from_str(value.trim()).unwrap();
                } else if let Some(value) = line.strip_prefix("result:") {
                    let value = value.trim();
                    result = Some(match value.strip_prefix("!code ") {
                        Some(code) => Ended::Error(json!({"code": code.trim()})),
                        None => Ended::Value(
                            serde_json::from_str(value.trim_start_matches('=').trim()).unwrap(),
                        ),
                    });
                    in_script = false;
                } else if line == "script:" {
                    in_script = true;
                } else if in_script && line.is_empty() {
                    in_script = false;
                } else if in_script {
                    match line.strip_prefix("repeat ") {
                        Some(repeated) => {
                            let (times, lines) = repeated.split_once(':').unwrap();
                            for _ in 0..times.parse::<usize>().unwrap() {
                                script.extend(lines.split(" | ").map(answer));
                            }
                        }
                        None => script.push(answer(line)),
                    }
                }
            }
            Workflow {
                name: path.file_name().unwrap().to_string_lossy().into_owned(),
                source,
                data,
                script,
                result: result.unwrap_or_else(|| panic!("{}: no result", path.display())),
            }
        })
        .collect()
}

/// Whether `ended` is `expected`: a failure is compared by its code alone.
fn ends_as(ended: &Ended, expected: &Ended) -> bool {
    match (ended, expected) {
        (Ended::Error(error), Ended::Error(code)) => error["code"] == code["code"],
        _ => ended == expected,
    }
}

#[test]
fn every_workflow_recovers_from_every_crash_and_any_capture_kept() {
    let workflows = workflows();
    assert!(workflows.len() >= 9, "{} workflows", workflows.len());
    let mut failures = Vec::new();
    let mut ways = 0;
    let ways_to_run = workflows.iter().flat_map(|workflow| {
        let parallel = workflow.source.contains("(pmap") || workflow.source.contains("(future");
        [false, true]
            .into_iter()
            .filter(move |waves| !waves || parallel)
            .map(move |waves| (workflow, waves))
    });
    for (workflow, waves) in ways_to_run {
        let name = &match waves {
            true => format!("{} in waves", workflow.name),
            false => workflow.name.clone(),
        };
        let ready = ready_starting(&workflow.source, waves);
        let script: Vec<(&str, Answer)> = workflow
            .script
            .iter()
            .map(|(effect, answer)| (effect.as_str(), answer.clone()))
            .collect();
        let replayed = drive(&ready, &workflow.data, &script, Keeps::None, Crash::Never);
        if !ends_as(&replayed.ended, &workflow.result) {
            failures.push(format!(
                "{name}: ended with {:?}, not {:?}",
                replayed.ended, workflow.result
            ));
            continue;
        }
        let parallel = workflow.source.contains("(pmap") || workflow.source.contains("(future");
        let sorted = |driven: &Driven| {
            let mut calls: Vec<String> = driven
                .calls
                .iter()
                .map(|call| format!("{} {}", call.effect, call.arguments))
                .collect();
            calls.sort();
            calls
        };
        let check = |way: String, driven: &Driven| -> Option<String> {
            let same_calls = match parallel {
                true => sorted(driven) == sorted(&replayed),
                false => driven.calls == replayed.calls,
            };
            if driven.ended != replayed.ended {
                Some(format!("{name} [{way}]: ended with {:?}", driven.ended))
            } else if !same_calls {
                Some(format!(
                    "{name} [{way}]: called {:?}",
                    driven.calls.iter().map(|c| &c.effect).collect::<Vec<_>>()
                ))
            } else {
                None
            }
        };
        let calls = replayed.calls.len();
        for keeps in [Keeps::Every, Keeps::OneIn(2), Keeps::OneIn(3)] {
            let restored = drive(&ready, &workflow.data, &script, keeps, Crash::Never);
            ways += 1;
            failures.extend(check(format!("{keeps:?}"), &restored));
            if keeps == Keeps::Every && replayed.runs > 8 && restored.gets >= replayed.gets {
                failures.push(format!(
                    "{name}: read the store {} times restored, {} replayed",
                    restored.gets, replayed.gets
                ));
            }
            for at in 0..=calls {
                let driven = drive(&ready, &workflow.data, &script, keeps, Crash::Once(at));
                ways += 1;
                failures.extend(check(format!("{keeps:?}, crashed at call {at}"), &driven));
            }
            for after in [1, 2] {
                let driven = drive(
                    &ready,
                    &workflow.data,
                    &script,
                    keeps,
                    Crash::EveryRun(after),
                );
                if after == 1 && driven.crashes == 0 {
                    failures.push(format!("{name} [{keeps:?}]: never crashed"));
                }
                ways += 1;
                failures.extend(check(
                    format!("{keeps:?}, crashed after {after} calls each run"),
                    &driven,
                ));
            }
            // In wave mode (`waves == true`), `waves_ahead` speculatively runs `Take` on
            // sibling branches in Wasm memory before any durable `put` occurs; crashing on an
            // earlier branch's `put` discards later branches' unpersisted `Take` answers and
            // re-invokes them on recovery, which exhausts the finite one-shot script.
            if !waves {
                let driven = drive(&ready, &workflow.data, &script, keeps, Crash::AfterPut);
                if calls > 0 && driven.crashes == 0 {
                    failures.push(format!("{name} [{keeps:?}]: never crashed on put"));
                }
                ways += 1;
                failures.extend(check(
                    format!("{keeps:?}, crashed after every put"),
                    &driven,
                ));
            }
        }
    }
    println!("{} workflows recovered {ways} ways", workflows.len());
    assert!(
        failures.is_empty(),
        "{} failure(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The language's pure-expression cases, through compiled wasm.
//!
//! Every row of `runtara-lisp`'s `cases.tsv` and `cases_with_input.tsv` is compiled, run in
//! wasmtime with no imports, and compared with the result the row records. This is the one
//! place a pure expression is evaluated: what a row records is what the language means.
//!
//! After a deliberate change of behaviour, `UPDATE_LANGUAGE_CASES=1` rewrites the `=` rows
//! whose result changed with the results they now give; review the diff.

mod common;

use std::path::{Path, PathBuf};

use common::{run_expression, runtime_bytes};
use runtara_compiler::link::Runtime;
use runtara_compiler::pure::compile;
use runtara_lisp::pure_expr::PureExprIr;
use runtara_lisp::{EvalContext, lower_pure_expr, parse_expr};
use serde_json::{Value, json};
use wasmtime::{Engine, Module};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Value,
    Refuse,
}

struct Case {
    line: usize,
    kind: Kind,
    expr: String,
    /// What `data` is.
    data: Value,
    /// The recorded result: JSON text, or `ERR`.
    result: String,
}

/// A file of cases: its name, and whether each row gives its own `data`.
#[derive(Clone, Copy)]
struct File {
    name: &'static str,
    own_input: bool,
}

const SHARED: File = File {
    name: "cases.tsv",
    own_input: false,
};
const OWN: File = File {
    name: "cases_with_input.tsv",
    own_input: true,
};

fn path(file: File) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../runtara-lisp/tests/language_cases")
        .join(file.name)
}

/// What every case of `cases.tsv` is evaluated against, as that file states it.
fn shared_data() -> Value {
    json!({"a": 1, "s": "x", "items": [{"k": "a", "v": 1}, {"k": "b", "v": 2}, {"k": "a", "v": 3}]})
}

/// The case on a line, or `None` for a blank line or a comment.
fn case(file: File, line: usize, raw: &str) -> Option<Case> {
    if raw.trim().is_empty() || raw.starts_with('#') {
        return None;
    }
    let cols: Vec<&str> = raw.split('\t').collect();
    let (kind, expr, data, result) = match (file.own_input, cols.as_slice()) {
        (false, ["=", expr, result]) => (Kind::Value, expr, shared_data(), *result),
        (false, ["refuse", expr, why]) => {
            assert!(
                !why.trim().is_empty(),
                "{} line {line}: a refusal needs a reason",
                file.name
            );
            (Kind::Refuse, expr, shared_data(), "ERR")
        }
        (true, ["=", expr, data, result]) => {
            let data = serde_json::from_str(data)
                .unwrap_or_else(|e| panic!("{} line {line}: the input: {e}", file.name));
            (Kind::Value, expr, data, *result)
        }
        _ => panic!("{} line {line}: malformed case `{raw}`", file.name),
    };
    if result != "ERR" {
        serde_json::from_str::<Value>(result)
            .unwrap_or_else(|e| panic!("{} line {line}: the result: {e}", file.name));
    }
    Some(Case {
        line,
        kind,
        expr: (*expr).to_string(),
        data,
        result: result.to_string(),
    })
}

fn cases(file: File) -> Vec<Case> {
    let text = std::fs::read_to_string(path(file)).expect("read the cases");
    let out: Vec<Case> = text
        .lines()
        .enumerate()
        .filter_map(|(i, raw)| case(file, i + 1, raw))
        .collect();
    assert!(out.len() > 100, "{} lost its cases", file.name);
    out
}

/// The IR of a case's expression, or `None` when the language refuses it before anything is
/// compiled: it does not parse, or it is not pure.
fn lowered(expr: &str) -> Option<PureExprIr> {
    let parsed = parse_expr(expr).ok()?;
    let ctx = EvalContext::workflow();
    lower_pure_expr(&parsed.node, &ctx).ok()
}

/// What each case gives: its JSON, or `None` for any error. One module holds every case
/// that compiles, each as a function; each runs in an instance of its own.
fn outcomes(cases: &[Case]) -> Vec<Option<Value>> {
    let irs: Vec<Option<PureExprIr>> = cases.iter().map(|case| lowered(&case.expr)).collect();
    let names: Vec<String> = (0..cases.len()).map(|i| format!("case_{i}")).collect();
    let expressions: Vec<(&str, &PureExprIr)> = names
        .iter()
        .zip(&irs)
        .filter_map(|(name, ir)| Some((name.as_str(), ir.as_ref()?)))
        .collect();
    let runtime = Runtime::parse(runtime_bytes()).expect("the runtime module parses");
    let linked = compile(&runtime, &expressions).expect("compiles");
    wasmparser::Validator::new()
        .validate_all(&linked.bytes)
        .unwrap_or_else(|e| panic!("the compiled module is not valid: {e}"));
    let engine = Engine::default();
    let module = Module::new(&engine, &linked.bytes).expect("wasmtime compiles the module");
    assert_eq!(module.imports().count(), 0);
    cases
        .iter()
        .zip(&names)
        .zip(&irs)
        .map(|((case, name), ir)| {
            ir.as_ref()?;
            let input = json!({"data": case.data, "variables": {}, "run": {}}).to_string();
            let text = run_expression(&engine, &module, name, &input)
                .outcome
                .ok()?;
            Some(serde_json::from_str(&text).expect("the result is JSON"))
        })
        .collect()
}

fn written(outcome: &Option<Value>) -> String {
    match outcome {
        Some(value) => serde_json::to_string(value).expect("JSON"),
        None => "ERR".to_string(),
    }
}

fn recorded(case: &Case) -> Option<Value> {
    (case.result != "ERR").then(|| serde_json::from_str(&case.result).expect("checked when read"))
}

/// Rewrite the `=` rows of `file` whose result is no longer what they give.
fn update(file: File) {
    let cases = cases(file);
    let got = outcomes(&cases);
    let text = std::fs::read_to_string(path(file)).expect("read the cases");
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    for (case, got) in cases.iter().zip(&got) {
        if case.kind == Kind::Value && *got != recorded(case) {
            let raw = &lines[case.line - 1];
            let kept = raw.rsplit_once('\t').expect("a row has columns").0;
            lines[case.line - 1] = format!("{kept}\t{}", written(got));
        }
    }
    std::fs::write(path(file), lines.join("\n") + "\n").expect("write the cases");
}

fn check(file: File) {
    if std::env::var_os("UPDATE_LANGUAGE_CASES").is_some() {
        update(file);
    }
    let cases = cases(file);
    let got = outcomes(&cases);
    let mut failures = Vec::new();
    let mut refused_when_run = Vec::new();
    for (case, got) in cases.iter().zip(&got) {
        if *got != recorded(case) {
            failures.push(format!(
                "line {}: {}\n    recorded: {}\n    compiled: {}",
                case.line,
                case.expr,
                case.result,
                written(got)
            ));
        }
        if case.kind == Kind::Refuse && lowered(&case.expr).is_some() {
            refused_when_run.push(format!("line {}: {}", case.line, case.expr));
        }
    }
    println!(
        "{}: {} cases; {} `refuse` rows refused only when run:\n{}",
        file.name,
        cases.len(),
        refused_when_run.len(),
        refused_when_run.join("\n")
    );
    assert!(
        failures.is_empty(),
        "{}: {} case(s) differ; update the file on purpose:\n{}",
        file.name,
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn every_case_gives_its_recorded_result_when_compiled() {
    check(SHARED);
}

#[test]
fn every_case_with_its_own_input_gives_its_recorded_result_when_compiled() {
    check(OWN);
}

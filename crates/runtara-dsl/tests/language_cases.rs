// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The language's pure-expression cases: `language_cases/cases.tsv` holds each expression with
//! the result it gives (`=`), or the reason it is refused (`refuse`).
//!
//! After a deliberate change of behaviour, `UPDATE_LANGUAGE_CASES=1` rewrites the `=` rows
//! whose result changed with the results they now give; review the diff.

use std::path::{Path, PathBuf};

use runtara_dsl::lisp::{EvalContext, eval_pure_expr, parse_expr};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Value,
    Refuse,
}

struct Case {
    line: usize,
    kind: Kind,
    expr: String,
    /// The recorded result for `=` (`ERR` for an error); `ERR` for `refuse`.
    result: String,
}

fn cases_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/language_cases/cases.tsv")
}

fn cases() -> Vec<Case> {
    let text = std::fs::read_to_string(cases_path()).expect("read cases.tsv");
    let mut out = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = i + 1;
        if raw.trim().is_empty() || raw.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = raw.split('\t').collect();
        let case = match cols.as_slice() {
            ["=", expr, result] => Case {
                line,
                kind: Kind::Value,
                expr: (*expr).to_string(),
                result: (*result).to_string(),
            },
            ["refuse", expr, why] => {
                assert!(
                    !why.trim().is_empty(),
                    "line {line}: a refusal needs a reason"
                );
                Case {
                    line,
                    kind: Kind::Refuse,
                    expr: (*expr).to_string(),
                    result: "ERR".to_string(),
                }
            }
            _ => panic!("line {line}: malformed case `{raw}`"),
        };
        out.push(case);
    }
    assert!(out.len() > 100, "cases.tsv lost its cases");
    out
}

/// The JSON `data` every case sees.
fn data() -> Value {
    json!({"a": 1, "s": "x", "items": [{"k": "a", "v": 1}, {"k": "b", "v": 2}, {"k": "a", "v": 3}]})
}

/// A result: `ERR`, or a JSON value.
#[derive(Debug, PartialEq)]
enum Outcome {
    Err,
    Value(Value),
}

fn recorded(text: &str, line: usize) -> Outcome {
    if text == "ERR" {
        return Outcome::Err;
    }
    Outcome::Value(
        serde_json::from_str(text)
            .unwrap_or_else(|e| panic!("line {line}: result `{text}` is not JSON: {e}")),
    )
}

fn runtara(expr: &str) -> Outcome {
    let ctx = EvalContext::workflow(data(), json!({}), json!({}));
    match parse_expr(expr) {
        Err(_) => Outcome::Err,
        Ok(e) => match eval_pure_expr(&e.node, &ctx) {
            Ok(v) => Outcome::Value(v),
            Err(_) => Outcome::Err,
        },
    }
}

/// `result` written as a case's result column.
fn written(result: &Outcome) -> String {
    match result {
        Outcome::Err => "ERR".to_string(),
        Outcome::Value(v) => serde_json::to_string(v).expect("JSON"),
    }
}

#[test]
fn every_case_gives_its_recorded_result() {
    if std::env::var_os("UPDATE_LANGUAGE_CASES").is_some() {
        let text = std::fs::read_to_string(cases_path()).expect("read cases.tsv");
        let updated: Vec<String> = text
            .lines()
            .map(|raw| match raw.split('\t').collect::<Vec<_>>().as_slice() {
                ["=", expr, result] if runtara(expr) != recorded(result, 0) => {
                    format!("=\t{expr}\t{}", written(&runtara(expr)))
                }
                _ => raw.to_string(),
            })
            .collect();
        std::fs::write(cases_path(), updated.join("\n") + "\n").expect("write cases.tsv");
    }
    let mut failures = Vec::new();
    for case in cases() {
        let got = runtara(&case.expr);
        if case.kind == Kind::Refuse {
            if parse_expr(&case.expr).is_ok() && got != Outcome::Err {
                failures.push(format!(
                    "line {}: `{}` must be refused, gives {got:?}",
                    case.line, case.expr
                ));
            }
            continue;
        }
        let want = recorded(&case.result, case.line);
        if got != want {
            failures.push(format!(
                "line {}: {}\n    recorded: {}\n    runtara:  {:?}",
                case.line, case.expr, case.result, got
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} case(s) changed; update cases.tsv on purpose:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

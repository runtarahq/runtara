// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Formal grammar test oracle: validates `docs/grammar.pest` via `pest_meta`, recognizes every
//! workflow and pure expression across the workspace via `pest_vm`, checks bidirectional parity
//! between the grammar's terminal lists and the Rust tables, and checks operator coverage.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use pest_meta::ast::{Expr as PestExpr, Rule as PestRule};
use pest_meta::{optimizer, parser as pest_parser, validator};
use pest_vm::Vm;
use runtara_lisp::ast::{PureOp, RequireKind};
use runtara_lisp::parse::SUGAR_HEADS;
use runtara_lisp_analysis::reference::{
    CORE_FUNCTIONS, EXAMPLE_WORKFLOW, SPECIAL_FORMS, STRING_FUNCTIONS,
};
use runtara_lisp_rt::time::{FIELDS, MODES, UNITS};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn load_grammar_ast() -> Vec<PestRule> {
    let path = repo_root().join("docs/grammar.pest");
    let src = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let pairs = pest_parser::parse(pest_parser::Rule::grammar_rules, &src)
        .unwrap_or_else(|e| panic!("grammar.pest failed to parse:\n{e}"));
    let _ = validator::validate_pairs(pairs.clone())
        .unwrap_or_else(|e| panic!("grammar.pest failed validation:\n{e:#?}"));
    pest_parser::consume_rules(pairs).unwrap_or_else(|e| panic!("consume_rules failed:\n{e:#?}"))
}

fn load_vm() -> Vm {
    let ast = load_grammar_ast();
    Vm::new(optimizer::optimize(ast))
}

/// Collect every string literal occurring inside `expr` (excluding lookahead predicates).
fn collect_str_literals(expr: &PestExpr, out: &mut BTreeSet<String>) {
    match expr {
        PestExpr::Str(s) | PestExpr::Insens(s) => {
            out.insert(s.clone());
        }
        PestExpr::Seq(a, b) | PestExpr::Choice(a, b) => {
            collect_str_literals(a, out);
            collect_str_literals(b, out);
        }
        PestExpr::Opt(inner)
        | PestExpr::Rep(inner)
        | PestExpr::RepOnce(inner)
        | PestExpr::RepExact(inner, _)
        | PestExpr::RepMin(inner, _)
        | PestExpr::RepMax(inner, _)
        | PestExpr::RepMinMax(inner, _, _)
        | PestExpr::Push(inner)
        | PestExpr::PosPred(inner) => collect_str_literals(inner, out),
        PestExpr::NegPred(_)
        | PestExpr::Ident(_)
        | PestExpr::Range(_, _)
        | PestExpr::Skip(_)
        | PestExpr::PeekSlice(_, _) => {}
    }
}

fn rule_literals(ast: &[PestRule], name: &str) -> BTreeSet<String> {
    let rule = ast
        .iter()
        .find(|r| r.name == name)
        .unwrap_or_else(|| panic!("rule `{name}` not found in docs/grammar.pest"));
    let mut out = BTreeSet::new();
    collect_str_literals(&rule.expr, &mut out);
    out
}

fn record_rules(pairs: pest::iterators::Pairs<'_, &str>, seen: &mut BTreeSet<String>) {
    for pair in pairs {
        seen.insert(pair.as_rule().to_string());
        record_rules(pair.into_inner(), seen);
    }
}

#[test]
fn grammar_is_valid_and_synced_with_rust_tables() {
    let ast = load_grammar_ast();

    // 1. Core functions: grammar `core_op_name` == `CORE_FUNCTIONS` == `PureOp::parse_core_symbol`
    let grammar_core = rule_literals(&ast, "core_op_name");
    let ref_core: BTreeSet<String> = CORE_FUNCTIONS.iter().map(|s| (*s).to_string()).collect();
    let ast_core: BTreeSet<String> = PureOp::ALL
        .iter()
        .filter(|op| op.namespaced_member().is_none())
        .map(|op| op.as_symbol())
        .filter(|sym| PureOp::parse_core_symbol(sym).is_some())
        .map(str::to_string)
        .collect();
    assert_eq!(
        grammar_core, ref_core,
        "grammar `core_op_name` vs reference::CORE_FUNCTIONS"
    );
    assert_eq!(
        grammar_core, ast_core,
        "grammar `core_op_name` vs PureOp::parse_core_symbol"
    );

    // 2. Built-in namespaces: str, math, time
    let grammar_str = rule_literals(&ast, "string_op_member");
    let ref_str: BTreeSet<String> = STRING_FUNCTIONS.iter().map(|s| (*s).to_string()).collect();
    let ast_str: BTreeSet<String> = PureOp::ALL
        .iter()
        .filter_map(|op| op.namespaced_member())
        .filter(|(k, _)| *k == RequireKind::RuntaraString)
        .map(|(_, m)| m.to_string())
        .collect();
    assert_eq!(
        grammar_str, ref_str,
        "grammar string ops vs STRING_FUNCTIONS"
    );
    assert_eq!(grammar_str, ast_str, "grammar string ops vs PureOp::ALL");

    let grammar_math = rule_literals(&ast, "math_op_member");
    let ast_math: BTreeSet<String> = PureOp::ALL
        .iter()
        .filter_map(|op| op.namespaced_member())
        .filter(|(k, _)| *k == RequireKind::RuntaraMath)
        .map(|(_, m)| m.to_string())
        .collect();
    assert_eq!(grammar_math, ast_math, "grammar math ops vs PureOp::ALL");

    let grammar_time = rule_literals(&ast, "time_op_member");
    let ast_time: BTreeSet<String> = PureOp::ALL
        .iter()
        .filter_map(|op| op.namespaced_member())
        .filter(|(k, _)| *k == RequireKind::RuntaraTime)
        .map(|(_, m)| m.to_string())
        .collect();
    assert_eq!(grammar_time, ast_time, "grammar time ops vs PureOp::ALL");

    // 3. `runtara.time` units, rounding modes, fields == runtime constants
    let grammar_units = rule_literals(&ast, "time_unit");
    let rt_units: BTreeSet<String> = UNITS.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(
        grammar_units, rt_units,
        "grammar time_unit vs rt::time::UNITS"
    );

    let grammar_modes = rule_literals(&ast, "time_mode");
    let rt_modes: BTreeSet<String> = MODES.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(
        grammar_modes, rt_modes,
        "grammar time_mode vs rt::time::MODES"
    );

    let grammar_fields = rule_literals(&ast, "time_field");
    let rt_fields: BTreeSet<String> = FIELDS.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(
        grammar_fields, rt_fields,
        "grammar time_field vs rt::time::FIELDS"
    );

    // 4. Special & sugar forms: grammar `coll_head` U expression `kw_*` == `SPECIAL_FORMS`
    let mut grammar_forms = rule_literals(&ast, "coll_head");
    for rule_name in [
        "kw_let",
        "kw_future",
        "kw_do",
        "kw_if_let",
        "kw_if_not",
        "kw_if",
        "kw_when_let",
        "kw_when_not",
        "kw_when",
        "kw_and",
        "kw_or",
        "kw_case",
        "kw_cond",
        "kw_try",
        "kw_loop",
        "kw_recur",
        "kw_deref",
        "kw_update_in",
        "kw_update",
        "kw_thread_first",
        "kw_thread_last",
        "kw_some_thread_first",
        "kw_some_thread_last",
        "kw_cond_thread_first",
        "kw_cond_thread_last",
    ] {
        grammar_forms.extend(rule_literals(&ast, rule_name));
    }
    let ref_forms: BTreeSet<String> = SPECIAL_FORMS.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(
        grammar_forms, ref_forms,
        "grammar special/sugar forms vs reference::SPECIAL_FORMS"
    );
    for head in SUGAR_HEADS {
        assert!(
            grammar_forms.contains(*head) || grammar_core.contains(*head),
            "SUGAR_HEADS `{head}` missing from grammar"
        );
    }
}

#[test]
fn grammar_recognizes_all_corpus_examples_and_language_cases() {
    let vm = load_vm();
    let mut seen_rules = BTreeSet::new();

    // 1. All 12 corpus workflows
    let corpus_dir = repo_root().join("crates/runtara-lisp/tests/corpus");
    let mut corpus_count = 0;
    for entry in fs::read_dir(&corpus_dir).expect("read corpus") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|s| s.to_str()) == Some("rt") {
            let src = fs::read_to_string(&path).expect("read corpus file");
            let pairs = vm.parse("workflow", &src).unwrap_or_else(|e| {
                panic!(
                    "corpus `{}` rejected by docs/grammar.pest:\n{e}",
                    path.display()
                )
            });
            record_rules(pairs, &mut seen_rules);
            corpus_count += 1;
        }
    }
    assert_eq!(corpus_count, 12, "expected 12 corpus workflows");

    // 2. Reference example workflow
    let pairs = vm
        .parse("workflow", EXAMPLE_WORKFLOW)
        .unwrap_or_else(|e| panic!("EXAMPLE_WORKFLOW rejected by docs/grammar.pest:\n{e}"));
    record_rules(pairs, &mut seen_rules);

    // 3. All examples/plain/*.rt workflows
    let plain_dir = repo_root().join("examples/plain");
    let mut plain_count = 0;
    for entry in fs::read_dir(&plain_dir).expect("read examples/plain") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|s| s.to_str()) == Some("rt") {
            let src = fs::read_to_string(&path).expect("read example");
            let pairs = vm.parse("workflow", &src).unwrap_or_else(|e| {
                panic!("{} rejected by docs/grammar.pest:\n{e}", path.display())
            });
            record_rules(pairs, &mut seen_rules);
            plain_count += 1;
        }
    }
    assert!(
        plain_count >= 8,
        "expected plain examples, found {plain_count}"
    );

    // 4. Every accepted row in cases.tsv and cases_with_input.tsv
    let cases_dir = repo_root().join("crates/runtara-lisp/tests/language_cases");
    for file in ["cases.tsv", "cases_with_input.tsv"] {
        let text = fs::read_to_string(cases_dir.join(file)).expect("read cases");
        for (line_no, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let parts: Vec<&str> = line.split('\t').collect();
            if parts[0] != "=" {
                continue;
            }
            let expr = parts[1];
            let pairs = vm.parse("expr_only", expr).unwrap_or_else(|e| {
                panic!(
                    "{file}:{} `{expr}` rejected by docs/grammar.pest:\n{e}",
                    line_no + 1
                )
            });
            record_rules(pairs, &mut seen_rules);
        }
    }

    // 5. Every workflow in effect_cases.txt
    let effect_text = fs::read_to_string(cases_dir.join("effect_cases.txt")).expect("effect_cases");
    let mut case_name = String::new();
    let mut body = String::new();
    let mut in_body = false;
    let mut effect_count = 0;
    let check_effect = |name: &str, src: &str, seen: &mut BTreeSet<String>| {
        let trimmed = src.trim();
        if trimmed.is_empty() {
            return;
        }
        let full = if trimmed.starts_with("(ns ") {
            trimmed.to_string()
        } else {
            format!(
                "(ns workflow.effect\n  (:require [runtara.core :as wf]\n            [store :as store]\n            [http :as http]))\n\n{trimmed}\n"
            )
        };
        let pairs = vm.parse("workflow", &full).unwrap_or_else(|e| {
            panic!("effect case `{name}` rejected by docs/grammar.pest:\n{e}\n{full}")
        });
        record_rules(pairs, seen);
    };
    for line in effect_text.lines() {
        if let Some(rest) = line.strip_prefix("=== ") {
            if in_body {
                check_effect(&case_name, &body, &mut seen_rules);
                effect_count += 1;
            }
            case_name = rest.to_string();
            body.clear();
            in_body = true;
        } else if line.starts_with("--- ") {
            if in_body {
                check_effect(&case_name, &body, &mut seen_rules);
                effect_count += 1;
                in_body = false;
            }
        } else if in_body {
            body.push_str(line);
            body.push('\n');
        }
    }
    assert!(
        effect_count >= 50,
        "expected >=50 effect cases, got {effect_count}"
    );

    // 6. Verify every core structural rule in docs/grammar.pest was exercised.
    for required_rule in [
        "workflow",
        "ns_form",
        "config_form",
        "helper_form",
        "run_form",
        "let_form",
        "future_form",
        "do_form",
        "if_form",
        "if_not_form",
        "when_form",
        "when_not_form",
        "if_let_form",
        "when_let_form",
        "and_form",
        "or_form",
        "case_form",
        "cond_form",
        "try_form",
        "loop_form",
        "recur_form",
        "fn_form",
        "anon_fn",
        "meta_expr",
        "deref_expr",
        "thread_form",
        "some_thread_form",
        "cond_thread_form",
        "update_form",
        "update_in_form",
        "coll_form",
        "keyword_lookup",
        "core_op_call",
        "namespaced_call",
        "helper_call",
        "keys_pattern",
        "vector_pattern",
        "map_literal",
        "vector_literal",
        "set_literal",
        "regex",
        "bigint_lit",
        "float_lit",
        "int_lit",
    ] {
        assert!(
            seen_rules.contains(required_rule),
            "grammar rule `{required_rule}` was never exercised by any corpus/example/case"
        );
    }
}

#[test]
fn every_user_facing_pure_op_is_tested_in_language_cases() {
    let cases_dir = repo_root().join("crates/runtara-lisp/tests/language_cases");
    let combined = [
        fs::read_to_string(cases_dir.join("cases.tsv")).expect("cases.tsv"),
        fs::read_to_string(cases_dir.join("cases_with_input.tsv")).expect("cases_with_input.tsv"),
        fs::read_to_string(cases_dir.join("effect_cases.txt")).expect("effect_cases.txt"),
    ]
    .join("\n");

    let mut missing = Vec::new();
    for &op in PureOp::ALL {
        if matches!(
            op,
            PureOp::NoMatchingClause | PureOp::Deref | PureOp::RaiseUnread
        ) {
            continue;
        }
        let needle = format!("({}", op.as_symbol());
        let bare_ref = format!(" {}", op.as_symbol());
        if !combined.contains(&needle) && !combined.contains(&bare_ref) {
            missing.push(op.as_symbol());
        }
    }
    assert!(
        missing.is_empty(),
        "PureOps with zero coverage in cases.tsv / cases_with_input.tsv / effect_cases.txt: {missing:?}"
    );
}

#[test]
fn grammar_and_parser_agree_on_rejected_surface_syntax() {
    let vm = load_vm();
    let bad_workflows = [
        "(ns &)\n(defn run [data] data)",
        "(ns __internal)\n(defn run [data] data)",
        "(ns t)\n(defn run [data] data)\n(def config {:name \"late\"})",
        "(ns t)\n(defn run [data] ::bad)",
        "(ns t)\n(defn run [data] 1_000)",
        "(ns t)\n(defn run [data] ^:flag (mapv inc [1 2]))",
    ];
    for src in bad_workflows {
        assert!(
            vm.parse("workflow", src).is_err(),
            "grammar.pest unexpectedly accepted:\n{src}"
        );
        assert!(
            runtara_lisp_analysis::parse_workflow(src).is_err(),
            "parse_workflow unexpectedly accepted:\n{src}"
        );
    }
}

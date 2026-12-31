// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Execution-level property tests in compiled wasm (`proptest`):
//! - sugar forms vs canonical expansions evaluate identically under shadowing,
//! - `runtara.time` parse-time literal checks agree with runtime dynamic checks,
//! - randomized durable suspension/value/error schedules produce identical results across
//!   plain, durable (`start = false`), durable (`start = true`), and store replay.

mod common;

use common::{durable_runtime_bytes, run_expression, runtime_bytes};
use proptest::prelude::*;
use runtara_compiler::link::Runtime;
use runtara_compiler::pure;
use runtara_compiler::workflow::compile_with;
use runtara_lisp::{EvalContext, lower_pure_expr, parse_expr};
use runtara_lisp_analysis::{format_workflow, parse_workflow};
use runtara_test_host::forms::TestForms;
use runtara_test_host::{Answer, Ended, Host, declarations, declarations_that_start, run};
use serde_json::{Value, json};
use wasmtime::{Engine, Module};

fn engine_and_rt() -> (&'static Engine, &'static Runtime<'static>) {
    use std::sync::OnceLock;
    static CELL: OnceLock<(Engine, Runtime<'static>)> = OnceLock::new();
    let (e, r) = CELL.get_or_init(|| {
        (
            Engine::default(),
            Runtime::parse(runtime_bytes()).expect("parse runtime"),
        )
    });
    (e, r)
}

fn eval_pure_batch(exprs: &[(&str, &str)]) -> Vec<Result<Value, String>> {
    let (engine, rt) = engine_and_rt();
    let mut parsed: Vec<Result<runtara_lisp::pure_expr::PureExprIr, String>> = Vec::new();
    let mut compiled_entries: Vec<(usize, String, runtara_lisp::pure_expr::PureExprIr)> =
        Vec::new();
    for (idx, (name, src)) in exprs.iter().enumerate() {
        match parse_expr(src)
            .map_err(|d| format!("parse: {d}"))
            .and_then(|e| {
                lower_pure_expr(&e.node, &EvalContext::default()).map_err(|d| format!("lower: {d}"))
            }) {
            Ok(ir) => {
                compiled_entries.push((idx, (*name).to_string(), ir.clone()));
                parsed.push(Ok(ir));
            }
            Err(e) => parsed.push(Err(e)),
        }
    }
    let mut results: Vec<Result<Value, String>> =
        parsed.into_iter().map(|r| r.map(|_| Value::Null)).collect();
    if compiled_entries.is_empty() {
        return results;
    }
    let borrowed: Vec<(&str, &runtara_lisp::pure_expr::PureExprIr)> = compiled_entries
        .iter()
        .map(|(_, n, ir)| (n.as_str(), ir))
        .collect();
    let compiled = pure::compile(rt, &borrowed).expect("compile batch");
    let module = Module::new(engine, &compiled.bytes).unwrap();
    for (idx, name, _) in compiled_entries {
        let ran = run_expression(engine, &module, &name, "{}");
        results[idx] = ran
            .outcome
            .map(|s| serde_json::from_str(&s).expect("valid json"));
    }
    results
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 24,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// Sugar expressions and their formatted / canonical expansions must evaluate to identical
    /// values in compiled wasm, even with shadowed user variables.
    #[test]
    fn sugar_and_canonical_expansion_evaluate_identically_in_wasm(
        a in -20i64..20i64,
        b in -20i64..20i64,
        flag in any::<bool>(),
        xs in prop::collection::vec(-10i64..10i64, 0..6),
        kind in 0u8..8,
    ) {
        let vec_lit = format!(
            "[{}]",
            xs.iter().map(i64::to_string).collect::<Vec<_>>().join(" ")
        );
        // All 8 sugar forms — even those that expand using internal `__` locals — must format
        // cleanly to valid, reparsable canonical Lisp and evaluate identically in compiled wasm!
        let expr = match kind {
            0 => format!("(-> {a} (+ {b}) (* 2) inc)"),
            1 => format!("(->> {vec_lit} (filter even?) (mapv #(+ % {a})))"),
            2 => format!("(when {flag} (+ {a} {b}))"),
            3 => format!("(when-not {flag} (+ {a} {b}))"),
            4 => format!("(if-not {flag} {a} {b})"),
            5 => format!("(some-> (if {flag} {a} nil) (+ {b}) inc)"),
            6 => format!("(sort (fn [x y] (- y x)) {vec_lit})"),
            _ => format!("(let [x {a}] (or (and {flag} (+ x {b})) {b}))"),
        };

        let wf_src = format!(
            "(ns workflow.sugar-eq\n  (:require [runtara.string :as str]))\n\n(defn run [data]\n  {expr})\n"
        );
        let mut wf = parse_workflow(&wf_src).expect("parses");
        wf.surface = Default::default();
        let canonical_wf = format_workflow(&wf);
        let reparsed = parse_workflow(&canonical_wf)
            .unwrap_or_else(|d| panic!("canonical expansion failed to reparse: {d}\n{canonical_wf}"));
        let canonical_expr = runtara_lisp_analysis::format_expr(&reparsed.body.node);
        let outs = eval_pure_batch(&[("s", &expr), ("c", &canonical_expr)]);
        let with_sugar = outs[0].clone().expect("sugar runs");
        let with_canon = outs[1].clone().unwrap_or_else(|e| {
            panic!("canonical expansion failed: {e}\n  sugar: {expr}\n  canon: {canonical_expr}")
        });
        prop_assert_eq!(
            with_sugar,
            with_canon,
            "sugar vs canonical mismatch:\n  sugar: {}\n  canon: {}",
            expr,
            canonical_expr
        );
    }

    /// For `runtara.time` units, modes, and fields, literal parse-time validation must match
    /// dynamic runtime validation: either both accept with identical results or both refuse.
    #[test]
    fn time_literal_vs_dynamic_parity_in_wasm(
        unit in prop::sample::select(vec![
            ":millis", ":seconds", ":minutes", ":hours", ":days", ":weeks", ":months", ":years",
            "\"days\"", "\":days\"", ":milliseconds", ":fortnights", "\":minutes\"",
        ]),
        mode in prop::sample::select(vec![
            ":floor", ":ceil", ":half-expand", "\"floor\"", "\":floor\"", ":nearest",
        ]),
        field in prop::sample::select(vec![
            ":year", ":month", ":day", ":hour", ":minute", ":second", ":millis",
            ":day-of-week", ":day-of-year", ":offset-seconds", "\":day\"", ":century",
        ]),
    ) {
        let p_lit = format!("(time/plus 1705314600000 2 {unit})");
        let p_dyn = format!("(let [u {unit}] (time/plus 1705314600000 2 u))");
        let r_lit = format!("(time/round 1705314600000 {unit} {mode})");
        let r_dyn = format!("(let [u {unit} m {mode}] (time/round 1705314600000 u m))");
        let f_lit = format!("(time/field 1705314600000 {field})");
        let f_dyn = format!("(let [f {field}] (time/field 1705314600000 f))");

        let batch = eval_pure_batch(&[
            ("p_lit", &p_lit),
            ("p_dyn", &p_dyn),
            ("r_lit", &r_lit),
            ("r_dyn", &r_dyn),
            ("f_lit", &f_lit),
            ("f_dyn", &f_dyn),
        ]);
        let pairs = [
            (&p_lit, &p_dyn, &batch[0], &batch[1]),
            (&r_lit, &r_dyn, &batch[2], &batch[3]),
            (&f_lit, &f_dyn, &batch[4], &batch[5]),
        ];

        for (lit_expr, dyn_expr, lit_res, dyn_res) in pairs {
            match (lit_res, dyn_res) {
                (Ok(lv), Ok(dv)) => prop_assert_eq!(lv, dv, "{} vs {}", lit_expr, dyn_expr),
                (Err(_), Err(_)) => {}
                (l, d) => prop_assert!(
                    false,
                    "literal vs dynamic parity broken!\n  lit `{}` -> {:?}\n  dyn `{}` -> {:?}",
                    lit_expr,
                    l,
                    dyn_expr,
                    d
                ),
            }
        }
    }

    /// Randomized durable suspension schedules across `futures` + bounded `pmap` must match
    /// plain execution in both `start = false` and `start = true` modes, with zero duplicate
    /// store puts on resume/replay and zero calls on final replay.
    #[test]
    fn randomized_durable_suspension_schedules_agree_with_plain(
        suspend_flags in prop::collection::vec(any::<bool>(), 5),
        vals in prop::collection::vec(1i64..50i64, 5),
    ) {
        let src = r#"(ns t (:require [runtara.core :as wf] [store :as store]))
(defn run [data]
  (let [a (future (:v ^{:id "one"} (store/get-order {:id 1})))
        b (future (:v ^{:id "two"} (store/get-order {:id 2})))
        xs ^{:parallelism 2} (pmap (fn [id] (:v (store/get-order {:id id}))) [3 4 5])]
    (+ @a @b (reduce + 0 xs))))
"#;
        let (engine, _) = engine_and_rt();
        let expected_sum: i64 = vals.iter().sum();
        let input = json!({"data": {}, "variables": {}, "run": {}});

        // Compile & run plain (no plug, waits=true).
        let plain_decls = declarations(&["store/get-order"], &[]);
        let plain_forms = TestForms::new(&plain_decls);
        let plain_compiled =
            compile_with(src, &plain_decls, &plain_forms, runtime_bytes()).unwrap();
        let plain_mod = Module::new(engine, &plain_compiled.module).unwrap();
        let mut plain_host = Host {
            waits: true,
            ..Host::default()
        };
        for (&susp, &v) in suspend_flags.iter().zip(&vals) {
            if susp {
                plain_host.script("store/get-order", Answer::NotYet(json!({"v": v})));
            }
            plain_host.script("store/get-order", Answer::Value(json!({"v": v})));
        }
        let (plain_ended, _) = run(
            engine,
            &plain_mod,
            &plain_compiled.description,
            plain_host,
            &input,
        );
        prop_assert_eq!(plain_ended, Ended::Value(json!(expected_sum)));

        // Run durable with both `start = false` and `start = true`.
        for use_start in [false, true] {
            let decls = declarations_that_start(&["store/get-order"], &[], use_start);
            let forms = TestForms::new(&decls);
            let compiled =
                compile_with(src, &decls, &forms, durable_runtime_bytes()).unwrap();
            let module = Module::new(engine, &compiled.module).unwrap();

            let mut host = Host::default();
            for (&susp, &v) in suspend_flags.iter().zip(&vals) {
                if susp {
                    host.script("store/get-order", Answer::NotYet(json!({"w": v})));
                }
                host.script("store/get-order", Answer::Value(json!({"v": v})));
            }

            // A record is put once. Pair captures (`*_c`) may be put again at each suspension.
            let records = |host: &Host| host.store.keys().filter(|k| !k.ends_with(b"_c")).count();
            let mut prev_keys = 0usize;
            let mut runs = 0usize;
            let ended = loop {
                runs += 1;
                prop_assert!(runs <= 15, "did not converge in 15 runs (use_start={use_start})");
                host.put_keys.clear();
                let (e, next) = run(engine, &module, &compiled.description, host, &input);
                host = next;
                let new_keys = records(&host) - prev_keys;
                let puts = host.put_keys.iter().filter(|k| !k.ends_with(b"_c")).count();
                prop_assert_eq!(
                    puts,
                    new_keys,
                    "duplicate store put on run {} (use_start={}): puts={}, new_keys={}",
                    runs,
                    use_start,
                    puts,
                    new_keys
                );
                prev_keys = records(&host);
                match e {
                    Ended::Suspended(wakes) => {
                        prop_assert!(
                            wakes.as_array().is_some_and(|a| !a.is_empty()),
                            "empty wake array on suspension"
                        );
                    }
                    other => break other,
                }
            };
            prop_assert_eq!(
                ended,
                Ended::Value(json!(expected_sum)),
                "durable mismatch (use_start={})",
                use_start
            );

            // Final replay from store makes zero calls and zero puts.
            let replay_host = Host {
                store: host.store,
                ..Host::default()
            };
            let (replayed, replay_host) =
                run(engine, &module, &compiled.description, replay_host, &input);
            prop_assert_eq!(replayed, Ended::Value(json!(expected_sum)));
            prop_assert_eq!(replay_host.calls.len(), 0);
            prop_assert_eq!(replay_host.puts, 0);
        }
    }
}

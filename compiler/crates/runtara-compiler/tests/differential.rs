// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Differential and cross-layer invariant tests across `runtara-lisp-analysis`,
//! `runtara-lisp-forms`, `runtara-compiler`, `runtara-lisp-rt`, and `runtara-plug-durable`.

mod common;

use std::fs;
use std::path::Path;

use common::{durable_runtime_bytes, run_expression, runtime_bytes};
use runtara_compiler::link::Runtime;
use runtara_compiler::pure;
use runtara_compiler::workflow::{compile, compile_with};
use runtara_lisp::pure_expr::PureExprIr;
use runtara_lisp::{
    EffectDeclaration, EffectDeclarations, EffectImports, EffectInput, EffectName, EffectSignature,
    EvalContext, ImportName, lower_pure_expr, parse_expr,
};
use runtara_lisp_analysis::{fold_constant, format_workflow, parse_workflow};
use runtara_test_host::forms::TestForms;
use runtara_test_host::{Answer, Ended, Host, declarations, declarations_that_start, run};
use serde_json::{Value, json};
use wasmtime::{Engine, Module};

const DEFAULT_CASE_INPUT: &str =
    r#"{"a":1,"s":"x","items":[{"k":"a","v":1},{"k":"b","v":2},{"k":"a","v":3}]}"#;

fn run_until_done(
    engine: &Engine,
    module: &Module,
    desc: &runtara_compiler::workflow::Description,
    mut host: Host,
    input: &Value,
) -> (Ended, Host, Vec<Value>, usize) {
    let mut wakes_seen = Vec::new();
    let mut runs = 0;
    loop {
        runs += 1;
        assert!(runs <= 30, "workflow did not finish after 30 resumes");
        let (ended, next_host) = run(engine, module, desc, host, input);
        host = next_host;
        match ended {
            Ended::Suspended(wakes) => {
                wakes_seen.push(wakes);
            }
            other => return (other, host, wakes_seen, runs),
        }
    }
}

/// Every constant row in `cases.tsv` where `fold_constant` returns `Some` must equal what the
/// compiled wasm module computes.
#[test]
fn fold_constant_matches_compiled_wasm_across_cases_tsv() {
    let cases_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../runtara-lisp/tests/language_cases/cases.tsv");
    let text = fs::read_to_string(&cases_path).expect("read cases.tsv");
    let engine = Engine::default();
    let rt = Runtime::parse(runtime_bytes()).expect("parse runtime");
    let eval_ctx = EvalContext::default();

    let mut batch: Vec<(String, String, Value)> = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts[0] != "=" {
            continue;
        }
        let expr_src = parts[1];
        let expected_str = parts[2];
        let Ok(expr) = parse_expr(expr_src) else {
            continue;
        };
        if let Some(folded) = fold_constant(&expr.node) {
            assert_ne!(
                expected_str,
                "ERR",
                "cases.tsv:{}: `{expr_src}` folded to {folded} but runtime expects ERR",
                i + 1
            );
            batch.push((format!("f_{}", i + 1), expr_src.to_string(), folded));
        }
    }
    assert!(
        batch.len() >= 150,
        "expected >=150 foldable rows in cases.tsv, got {}",
        batch.len()
    );

    let irs: Vec<(String, PureExprIr)> = batch
        .iter()
        .map(|(name, src, _)| {
            let expr = parse_expr(src).unwrap();
            let ir = lower_pure_expr(&expr.node, &eval_ctx).unwrap();
            (name.clone(), ir)
        })
        .collect();
    let borrowed: Vec<(&str, &PureExprIr)> = irs.iter().map(|(n, ir)| (n.as_str(), ir)).collect();
    let compiled = pure::compile(&rt, &borrowed).expect("compile pure batch");
    let module = Module::new(&engine, &compiled.bytes).expect("load wasm");
    for (name, src, folded) in &batch {
        let ran = run_expression(&engine, &module, name, DEFAULT_CASE_INPUT);
        let wasm_json: Value = serde_json::from_str(
            ran.outcome
                .as_ref()
                .unwrap_or_else(|e| panic!("`{src}` folded to {folded} but wasm refused: {e}")),
        )
        .expect("wasm json");
        assert_eq!(
            &wasm_json, folded,
            "`{src}`: fold_constant gave {folded}, wasm gave {wasm_json}"
        );
    }
}

/// Compiling pure expressions through `workflow::compile` must agree with `pure::compile`
/// (verifying `KExpr -> GExpr -> emit.rs` parity with `PureExprIr -> pure.rs`).
#[test]
fn pure_compile_matches_workflow_compile_on_representative_cases() {
    let cases = [
        "(+ 1 2 3)",
        "(/ 10 4)",
        "(let [{:keys [a b] :or {b 10}} {:a 3}] (+ a b))",
        "(let [{:keys [a] :as m} {:a 1 :b 2}] [a (:b m)])",
        "(loop [i 0 acc 0] (if (< i 5) (recur (inc i) (+ acc i)) acc))",
        "(try (fn [] (/ 1 0)) (fn [e] (string? (:message e))))",
        "(try (fn [] (fail {:code \"X\" :n 7})) (fn [{:keys [code n]}] [code n]))",
        "(case :b :a 1 :b 2 3)",
        "(cond (= 1 2) :no :else :yes)",
        "(-> {:a 1} (assoc :b 2) (update :a inc))",
        "(->> [1 2 3 4] (filter even?) (mapv #(* % 10)))",
        "(some-> {:a {:b 5}} :a :b inc)",
        "(cond-> 1 true (+ 2) false (* 10) true inc)",
        "(sort (fn [a b] (- b a)) [3 1 4 1 5])",
        "(into (vec (range 3)) (rest [9 8 7]))",
        "(str/split \"a,b,c\" #\",\" 2)",
        "(math/round 220.7999 2)",
        "(time/format-iso (time/round 1705314600000 :hours :floor))",
        "(>= 3 2 2 1)",
        "[(set? #{1}) (coll? [1]) (integer? 1N) (int? 1N) (double? 1.0)]",
    ];

    let engine = Engine::default();
    let rt = Runtime::parse(runtime_bytes()).expect("parse runtime");
    let eval_ctx = EvalContext::default();
    let empty_decls = EffectDeclarations::new();
    let input = json!({});

    for expr_src in cases {
        let expr = parse_expr(expr_src).unwrap_or_else(|d| panic!("{expr_src}: {d}"));
        let ir = lower_pure_expr(&expr.node, &eval_ctx).unwrap();
        let pure_mod = pure::compile(&rt, &[("e", &ir)]).expect("pure compile");
        let pure_wasm = Module::new(&engine, &pure_mod.bytes).unwrap();
        let pure_res: Value = serde_json::from_str(
            &run_expression(&engine, &pure_wasm, "e", "{}")
                .outcome
                .unwrap_or_else(|e| panic!("pure `{expr_src}` failed: {e}")),
        )
        .unwrap();

        let wf_src = format!(
            "(ns t\n  (:require [runtara.string :as str]\n            [runtara.math :as math]\n            [runtara.time :as time]))\n\n(defn run [data]\n  {expr_src})\n"
        );
        let wf_compiled = compile(&wf_src, &empty_decls, runtime_bytes())
            .unwrap_or_else(|e| panic!("workflow `{expr_src}` failed to compile: {e}"));
        let wf_wasm = Module::new(&engine, &wf_compiled.module).unwrap();
        let (ended, _) = run(
            &engine,
            &wf_wasm,
            &wf_compiled.description,
            Host::default(),
            &input,
        );
        assert_eq!(
            ended,
            Ended::Value(pure_res.clone()),
            "workflow vs pure mismatch for `{expr_src}`"
        );
    }
}

/// Every corpus workflow must compile cleanly, pass `wasmparser::Validator`, satisfy step/site
/// invariants, and produce identical bytes and `Description` before and after `format_workflow`.
#[test]
fn corpus_workflows_compile_identically_before_and_after_formatting() {
    let corpus_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../runtara-lisp/tests/corpus");
    let decls = declarations(
        &[
            "crm/get-order",
            "warehouse/reserve",
            "http/http-request",
            "runtara.core/ai-agent",
            "workflow.child-sync-wf/run",
        ],
        &[],
    );
    let forms = TestForms::new(&decls);

    let mut count = 0;
    for entry in fs::read_dir(&corpus_dir).expect("read corpus") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|s| s.to_str()) != Some("rt") {
            continue;
        }
        let src = fs::read_to_string(&path).expect("read corpus file");
        let wf = parse_workflow(&src).unwrap_or_else(|d| panic!("{}: {d}", path.display()));
        let formatted = format_workflow(&wf);

        let c1 = compile_with(&src, &decls, &forms, durable_runtime_bytes())
            .unwrap_or_else(|e| panic!("{}: compile raw failed: {e}", path.display()));
        let c2 = compile_with(&formatted, &decls, &forms, durable_runtime_bytes())
            .unwrap_or_else(|e| panic!("{}: compile formatted failed: {e}", path.display()));

        wasmparser::Validator::new()
            .validate_all(&c1.module)
            .unwrap_or_else(|e| panic!("{}: invalid wasm: {e}", path.display()));
        assert_eq!(
            c1.description.steps,
            c2.description.steps,
            "{}: steps changed after format_workflow",
            path.display()
        );
        assert_eq!(
            c1.description.sites,
            c2.description.sites,
            "{}: sites changed after format_workflow",
            path.display()
        );
        assert_eq!(
            c1.description.imports,
            c2.description.imports,
            "{}: imports changed after format_workflow",
            path.display()
        );
        assert_eq!(
            c1.module,
            c2.module,
            "{}: wasm bytes changed after format_workflow",
            path.display()
        );

        for (idx, step) in c1.description.steps.iter().enumerate() {
            if let Some(parent) = step.parent {
                assert!(
                    (parent as usize) < idx,
                    "{}: step {idx} parent {parent} not earlier",
                    path.display()
                );
            }
        }
        for site in &c1.description.sites {
            if let Some(group) = site.group {
                assert!(
                    (group as usize) < c1.description.steps.len(),
                    "{}: site group {group} out of bounds",
                    path.display()
                );
            }
        }
        count += 1;
    }
    assert_eq!(count, 12);
}

/// Regression & invariant test for commit `8ee9282`: `^{:parallelism 2}` with 4 items and
/// suspension actually enters the chunked branch (`overlap = true && limit.is_some()`), suspends
/// after chunk 1 without starting chunk 2, and finishes cleanly on resume.
#[test]
fn bounded_parallelism_with_suspension_caps_in_flight_items() {
    let src = r#"(ns t (:require [runtara.core :as wf] [store :as store]))
(defn run [data]
  ^{:parallelism 2}
  (pmap (fn [id]
          (let [_ (wf/delay id)]
            (:v (store/get-order {:id id}))))
        (:ids data)))
"#;
    let engine = Engine::default();

    for use_start in [false, true] {
        let decls = declarations_that_start(&["store/get-order"], &[], use_start);
        let forms = TestForms::new(&decls);
        let compiled = compile_with(src, &decls, &forms, durable_runtime_bytes()).unwrap();
        let module = Module::new(&engine, &compiled.module).unwrap();

        let mut host = Host::default();
        // Chunk 1 (items 1, 2): both suspend on delay, then resolve.
        host.script("runtara.core/delay", Answer::NotYet(json!({"timer": 1})));
        host.script("runtara.core/delay", Answer::NotYet(json!({"timer": 2})));
        host.script("runtara.core/delay", Answer::Value(json!(null)));
        host.script("runtara.core/delay", Answer::Value(json!(null)));
        host.script("store/get-order", Answer::Value(json!({"v": 10})));
        host.script("store/get-order", Answer::Value(json!({"v": 20})));
        // Chunk 2 (items 3, 4): item 3 suspends, item 4 completes immediately.
        host.script("runtara.core/delay", Answer::NotYet(json!({"timer": 3})));
        host.script("runtara.core/delay", Answer::Value(json!(null)));
        host.script("store/get-order", Answer::Value(json!({"v": 40})));
        // Resume chunk 2: item 3 completes.
        host.script("runtara.core/delay", Answer::Value(json!(null)));
        host.script("store/get-order", Answer::Value(json!({"v": 30})));

        let input = json!({"data": {"ids": [1, 2, 3, 4]}, "variables": {}, "run": {}});

        // Run 1: must suspend with ONLY chunk 1's 2 timers (never starting items 3 or 4!).
        let (ended1, host) = run(&engine, &module, &compiled.description, host, &input);
        assert_eq!(
            ended1,
            Ended::Suspended(json!([{"timer": 1}, {"timer": 2}])),
            "use_start={use_start}: run 1 must only suspend chunk 1 (parallelism 2)"
        );
        assert_eq!(
            host.calls.len(),
            0,
            "use_start={use_start}: no calls completed yet"
        );

        // Run 2: chunk 1 completes, chunk 2 suspends with timer 3 (item 4 finishes).
        let (ended2, host) = run(&engine, &module, &compiled.description, host, &input);
        assert_eq!(
            ended2,
            Ended::Suspended(json!([{"timer": 3}])),
            "use_start={use_start}: run 2 should suspend on chunk 2"
        );

        // Run 3: finishes with all 4 results in order.
        let (ended3, host) = run(&engine, &module, &compiled.description, host, &input);
        assert_eq!(
            ended3,
            Ended::Value(json!([10, 20, 30, 40])),
            "use_start={use_start}"
        );

        // Replay over the filled store makes zero effect calls and zero store puts.
        let replay_host = Host {
            store: host.store,
            ..Host::default()
        };
        let (replayed, replay_host) =
            run(&engine, &module, &compiled.description, replay_host, &input);
        assert_eq!(replayed, Ended::Value(json!([10, 20, 30, 40])));
        assert_eq!(replay_host.calls.len(), 0);
        assert_eq!(replay_host.puts, 0);
    }
}

/// Nested parallel forms (`pmap` inside `futures`) under `start = true` must not let inner
/// `rt_ahead_end` steal outer wave tickets, and must complete identically with & without `start`.
#[test]
fn nested_parallel_forms_with_start_and_suspension_complete_and_replay() {
    let src = r#"(ns t (:require [runtara.core :as wf] [store :as store]))
(defn run [data]
  (let [a (future (let [x (:v ^{:id "one"} (store/get-order {:id 1}))]
                    (+ x (:v ^{:id "two"} (store/get-order {:id 2})))))
        b (future (pmap (fn [id] (:v (store/get-order {:id id}))) [10 20]))]
    {:a @a :b @b}))
"#;
    let engine = Engine::default();

    for use_start in [false, true] {
        let decls = declarations_that_start(&["store/get-order"], &[], use_start);
        let forms = TestForms::new(&decls);
        let compiled = compile_with(src, &decls, &forms, durable_runtime_bytes()).unwrap();
        let module = Module::new(&engine, &compiled.module).unwrap();

        let mut host = Host::default();
        host.script("store/get-order", Answer::NotYet(json!({"wait": "first"})));
        host.script("store/get-order", Answer::Value(json!({"v": 100})));
        host.script("store/get-order", Answer::Value(json!({"v": 200})));
        host.script("store/get-order", Answer::Value(json!({"v": 1})));
        host.script("store/get-order", Answer::Value(json!({"v": 2})));

        let (ended, host, wakes, _) =
            run_until_done(&engine, &module, &compiled.description, host, &json!({}));
        assert!(
            matches!(ended, Ended::Value(Value::Object(_))),
            "use_start={use_start}: expected object value, got {ended:?}"
        );
        assert_eq!(wakes.len(), 1, "use_start={use_start}: wakes={wakes:?}");
        assert_eq!(host.calls.len(), 4, "use_start={use_start}");

        // Replay must make zero calls and zero puts and match result identically.
        let replay_host = Host {
            store: host.store,
            ..Host::default()
        };
        let (replayed, replay_host) = run(
            &engine,
            &module,
            &compiled.description,
            replay_host,
            &json!({}),
        );
        assert_eq!(replayed, ended, "use_start={use_start}");
        assert_eq!(replay_host.calls.len(), 0);
        assert_eq!(replay_host.puts, 0);
    }
}

/// If item 1 of a parallel `pmap` suspends and item 2 fails, and an enclosing `try` catches
/// item 2's failure, item 1's wake must NOT leak into a later parallel form's suspension!
#[test]
fn try_catching_parallel_sibling_failure_does_not_leak_suspension_wakes() {
    let src = r#"(ns t (:require [runtara.core :as wf] [store :as store]))
(defn run [data]
  (let [recovered (try
                    (fn []
                      (pmap (fn [id]
                              (if (= id 1)
                                (wf/delay 1)
                                (store/get-order {:id id})))
                            [1 2]))
                    (fn [err] (:code err)))
        after (let [c (future (wf/delay 2))]
                @c)]
    {:recovered recovered :after after}))
"#;
    let engine = Engine::default();
    let decls = declarations(&["store/get-order"], &[]);
    let forms = TestForms::new(&decls);
    let compiled = compile_with(src, &decls, &forms, durable_runtime_bytes()).unwrap();
    let module = Module::new(&engine, &compiled.module).unwrap();

    let mut host = Host::default();
    host.script("runtara.core/delay", Answer::NotYet(json!({"leaked": 1})));
    host.script("store/get-order", Answer::Error(json!({"code": "BOOM"})));
    host.script("runtara.core/delay", Answer::NotYet(json!({"expected": 2})));
    host.script("runtara.core/delay", Answer::Value(json!("done")));

    // Run 1: first parallel form fails and is caught by `try`; second parallel form suspends
    // with ONLY `{"expected": 2}` — never `{"leaked": 1}`!
    let (ended1, host) = run(&engine, &module, &compiled.description, host, &json!({}));
    assert_eq!(
        ended1,
        Ended::Suspended(json!([{"expected": 2}])),
        "wake from aborted parallel form inside try leaked!"
    );

    // Run 2: completes cleanly.
    let (ended2, _) = run(&engine, &module, &compiled.description, host, &json!({}));
    assert_eq!(
        ended2,
        Ended::Value(json!({"recovered": "BOOM", "after": "done"}))
    );
}

/// Mixing `start`-capable and non-`start`-capable effects inside one parallel form exercises
/// `rt_effect_deferred` and produces the exact same result as non-`start`.
#[test]
fn mixed_start_and_non_start_effects_exercise_rt_effect_deferred() {
    let src = r#"(ns t (:require [store :as store] [mail :as mail]))
(defn run [data]
  (let [a (future (:v (store/get-order {:id 1})))
        b (future (:ok (mail/send {:to "a@example.com"})))]
    {:a @a :b @b}))
"#;
    let engine = Engine::default();

    // `store/get-order` supports `start`, `mail/send` does NOT (deferred).
    let mut decls = EffectDeclarations::new();
    decls
        .declare(EffectDeclaration {
            name: EffectName::parse("store/get-order").unwrap(),
            imports: EffectImports {
                handed: None,
                call: ImportName::new("effects", "store/get-order"),
                start: Some(ImportName::new("effects", "store/get-order!start")),
            },
            signature: EffectSignature {
                inputs: vec![EffectInput::new("id", None, true)],
                output: Default::default(),
            },
            positional: Vec::new(),
            kind: None,
            clock: false,
            starts_run: None,
        })
        .unwrap();
    decls
        .declare(EffectDeclaration {
            name: EffectName::parse("mail/send").unwrap(),
            imports: EffectImports {
                handed: None,
                call: ImportName::new("effects", "mail/send"),
                start: None,
            },
            signature: EffectSignature::default(),
            positional: Vec::new(),
            kind: None,
            clock: false,
            starts_run: None,
        })
        .unwrap();

    let forms = TestForms::new(&decls);
    let compiled = compile_with(src, &decls, &forms, durable_runtime_bytes()).unwrap();
    let module = Module::new(&engine, &compiled.module).unwrap();

    let mut host = Host::default();
    host.script("store/get-order", Answer::Value(json!({"v": 7})));
    host.script("mail/send", Answer::Value(json!({"ok": true})));

    let (ended, host) = run(&engine, &module, &compiled.description, host, &json!({}));
    assert_eq!(ended, Ended::Value(json!({"a": 7, "b": true})));
    assert!(
        host.events.iter().any(|e| e.starts_with("start ")),
        "expected start event: {:?}",
        host.events
    );
    assert!(
        host.events.iter().any(|e| e.starts_with("call mail/send")),
        "expected deferred direct call to mail/send: {:?}",
        host.events
    );
}

/// Under `start = true`, replaying already-recorded effects across parallel branches must never
/// overwrite `Durable::replayed` and issue duplicate `store.put` calls on intermediate resumes.
#[test]
fn durable_replay_with_start_waves_never_double_puts_store_keys() {
    let src = r#"(ns t (:require [runtara.core :as wf] [store :as store]))
(defn run [data]
  (let [a (future (let [x (:v ^{:id "one"} (store/get-order {:id 1}))]
                    (+ x (or (wf/delay 1) 0))))
        b (future (let [y (:v ^{:id "two"} (store/get-order {:id 2}))]
                    (+ y (:v ^{:id "three"} (store/get-order {:id 3})))))]
    (+ @a @b)))
"#;
    let engine = Engine::default();
    let decls = declarations_that_start(&["store/get-order"], &[], true);
    let forms = TestForms::new(&decls);
    let compiled = compile_with(src, &decls, &forms, durable_runtime_bytes()).unwrap();
    let module = Module::new(&engine, &compiled.module).unwrap();

    let mut host = Host::default();
    host.script("store/get-order", Answer::Value(json!({"v": 10})));
    host.script("store/get-order", Answer::Value(json!({"v": 20})));
    host.script("runtara.core/delay", Answer::NotYet(json!({"timer": 1})));
    host.script("store/get-order", Answer::Value(json!({"v": 30})));
    host.script("runtara.core/delay", Answer::Value(json!(5)));

    // Run 1: completes store/get-order(1,2,3), suspends on delay(1).
    let (ended1, mut host) = run(&engine, &module, &compiled.description, host, &json!({}));
    assert_eq!(ended1, Ended::Suspended(json!([{"timer": 1}])));
    let keys_after_run1 = host.store.len();
    assert_eq!(
        host.puts, keys_after_run1,
        "run 1 should put each new key at most once (puts={}, keys={keys_after_run1})",
        host.puts
    );

    // Run 2: replays store/get-order(1,2,3), completes delay(1) and finishes.
    host.puts = 0;
    let (ended2, host) = run(&engine, &module, &compiled.description, host, &json!({}));
    assert_eq!(ended2, Ended::Value(json!(65)));
    let new_keys_in_run2 = host.store.len() - keys_after_run1;
    assert_eq!(
        host.puts, new_keys_in_run2,
        "run 2 re-put an already-recorded store key! (puts={}, new_keys={new_keys_in_run2})",
        host.puts
    );
}

/// `encode_exact` / `decode_exact` must preserve small `BigInt` (`5N`), huge `BigInt`, whole
/// `Double >= 2^63` (`1e20`), `Set`, and non-string-keyed `Map` across both `try`/`fail` and
/// durable group replay.
#[test]
fn durable_replay_and_fail_preserve_bigint_large_double_set_and_map() {
    let src = r#"(ns t (:require [runtara.core :as wf] [store :as store] [runtara.math :as math]))
(defn run [data]
  (let [step-vals (let [_ (store/get-order {:id 1})]
                    {:small-big 5N
                     :huge-big 100000000000000000000N
                     :large-dbl (math/pow 10 20)
                     :s #{1 2 3}
                     :m (assoc {} 1 "one" 2 "two")})
        _ (wf/delay 1)
        caught (try
                 (fn []
                   (fail {:small-big 5N
                          :huge-big 100000000000000000000N
                          :large-dbl 1e20}))
                 (fn [e]
                   [(pr-str (:small-big e))
                    (str (:huge-big e))
                    (= (:large-dbl e) 1e20)]))]
    [(pr-str (:small-big step-vals))
     (str (:huge-big step-vals))
     (= (:large-dbl step-vals) 1e20)
     (set? (:s step-vals))
     (get (:m step-vals) 2)
     caught]))
"#;
    let engine = Engine::default();
    let decls = declarations(&["store/get-order"], &[]);
    let forms = TestForms::new(&decls);
    let compiled = compile_with(src, &decls, &forms, durable_runtime_bytes()).unwrap();
    let module = Module::new(&engine, &compiled.module).unwrap();

    let mut host = Host::default();
    host.script("store/get-order", Answer::Value(json!({"ok": true})));
    host.script("runtara.core/delay", Answer::NotYet(json!({"timer": 1})));
    host.script("runtara.core/delay", Answer::Value(json!(null)));

    let expected = json!([
        "5N",
        "100000000000000000000",
        true,
        true,
        "two",
        ["5N", "100000000000000000000", true]
    ]);
    let (ended, host, wakes, _) =
        run_until_done(&engine, &module, &compiled.description, host, &json!({}));
    assert_eq!(wakes.len(), 1);
    assert_eq!(ended, Ended::Value(expected.clone()));

    // Full replay from store must give the exact same result!
    let replay_host = Host {
        store: host.store,
        ..Host::default()
    };
    let (replayed, replay_host) = run(
        &engine,
        &module,
        &compiled.description,
        replay_host,
        &json!({}),
    );
    assert_eq!(replayed, Ended::Value(expected));
    assert_eq!(replay_host.calls.len(), 0);
}

/// Every workflow in `examples/plain/*.rt` must compile cleanly to valid wasm and produce
/// identical wasm bytes before and after `format_workflow`.
#[test]
fn plain_examples_compile_identically_before_and_after_formatting() {
    let plain_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/plain");
    let empty_decls = EffectDeclarations::new();
    let mut count = 0;
    for entry in fs::read_dir(&plain_dir).expect("read examples/plain") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|s| s.to_str()) != Some("rt") {
            continue;
        }
        let src = fs::read_to_string(&path).expect("read example");
        let wf = parse_workflow(&src).unwrap_or_else(|d| panic!("{}: {d}", path.display()));
        let formatted = format_workflow(&wf);
        let c1 = compile(&src, &empty_decls, runtime_bytes())
            .unwrap_or_else(|e| panic!("{}: raw compile failed: {e}", path.display()));
        let c2 = compile(&formatted, &empty_decls, runtime_bytes())
            .unwrap_or_else(|e| panic!("{}: formatted compile failed: {e}", path.display()));
        wasmparser::Validator::new()
            .validate_all(&c1.module)
            .unwrap_or_else(|e| panic!("{}: invalid wasm: {e}", path.display()));
        assert_eq!(
            c1.module,
            c2.module,
            "{}: wasm bytes changed after format_workflow",
            path.display()
        );
        count += 1;
    }
    assert!(count >= 8, "expected >=8 plain examples, found {count}");
}

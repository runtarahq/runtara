// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Kernel-form conformance cases, one by one:
//! `pmap` over pure functions gives `mapv`'s values, a pure `loop` and local recursion are
//! refused, and a local may shadow a form's name. `language_cases/cases.tsv` holds the same
//! rows.

use runtara_dsl::lisp::{EvalContext, eval_pure_expr, parse_expr};
use serde_json::{Value, json};

fn data() -> Value {
    json!({"a": 1, "s": "x", "items": [{"k": "a", "v": 1}, {"k": "b", "v": 2}, {"k": "a", "v": 3}]})
}

fn value(expr: &str) -> Value {
    let parsed = parse_expr(expr).unwrap_or_else(|e| panic!("{expr}: {e}"));
    let ctx = EvalContext::workflow(data(), json!({}), json!({}));
    eval_pure_expr(&parsed.node, &ctx).unwrap_or_else(|e| panic!("{expr}: {e}"))
}

fn refused(expr: &str) -> String {
    match parse_expr(expr) {
        Err(d) => d.code,
        Ok(_) => panic!("{expr} must be refused"),
    }
}

#[test]
fn pmap_over_pure_functions_gives_mapvs_values() {
    assert_eq!(value("(pmap inc [1 2 3])"), json!([2, 3, 4]));
    assert_eq!(
        value("(pmap (fn [x] (* x x)) (range 4))"),
        json!([0, 1, 4, 9])
    );
    assert_eq!(value("(pmap :v (:items data))"), json!([1, 2, 3]));
    assert_eq!(value("(pmap inc nil)"), json!([]));
}

#[test]
fn a_pure_loop_and_local_recursion_are_refused() {
    // A `loop` must contain an effect or a wait: pure code always terminates.
    assert_eq!(
        refused("(loop [i 0] (if (< i 3) (recur (inc i)) i))"),
        "L010"
    );
    // No local named functions or recursion.
    assert!(!refused("(letfn [(f [n] (if (= n 0) 0 (f (dec n))))] (f 3))").is_empty());
}

#[test]
fn a_local_may_shadow_a_forms_name() {
    assert_eq!(value("(let [cond 1] cond)"), json!(1));
    assert_eq!(value("(let [case 2] (inc case))"), json!(3));
    assert_eq!(value("(let [loop 3] loop)"), json!(3));
    assert_eq!(value("(let [future 4] future)"), json!(4));
    assert_eq!(value("(let [if 5] if)"), json!(5));
}

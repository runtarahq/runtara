// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What the parser refuses of the kernel's forms, one by one: a `recur` that is not a
//! loop's tail, and local recursion. What the forms give when they run is in `language_cases/cases.tsv`, which is
//! run through compiled wasm.

use runtara_lisp::parse_expr;

fn refused(expr: &str) -> String {
    match parse_expr(expr) {
        Err(d) => d.code,
        Ok(_) => panic!("{expr} must be refused"),
    }
}

#[test]
fn a_pure_loop_parses_and_local_recursion_is_refused() {
    // A `loop` needs no effect in it.
    assert!(parse_expr("(loop [i 0] (if (< i 3) (recur (inc i)) i))").is_ok());
    // A `recur` that is not a loop's tail is refused.
    assert_eq!(refused("(loop [i 0] (inc (recur i)))"), "L010");
    assert_eq!(refused("(recur 1)"), "L010");
    // No local named functions or recursion.
    assert!(!refused("(letfn [(f [n] (if (= n 0) 0 (f (dec n))))] (f 3))").is_empty());
}

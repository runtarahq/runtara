// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Compiled pure expressions: what the cases file does not say. References into the input,
//! the reason of a refusal, IR the parser does not write, and what handle scopes release.

mod common;

use common::{Ran, run_expression, runtime_bytes};
use runtara_compiler::link::Runtime;
use runtara_compiler::pure::{CompileError, compile};
use runtara_lisp::pure_expr::{PureExprIr, PureExprOp};
use runtara_lisp::{EvalContext, lower_pure_expr, parse_expr};
use serde_json::{Value, json};
use wasmtime::{Engine, Module};

fn runtime() -> Runtime<'static> {
    Runtime::parse(runtime_bytes()).expect("the runtime module parses")
}

fn ir(source: &str) -> PureExprIr {
    let parsed = parse_expr(source).unwrap_or_else(|e| panic!("`{source}` does not parse: {e:?}"));
    let ctx = EvalContext::workflow();
    lower_pure_expr(&parsed.node, &ctx).unwrap_or_else(|e| panic!("`{source}` is not pure: {e}"))
}

fn run_ir(expr: &PureExprIr, input: &Value) -> Ran {
    let linked = compile(&runtime(), &[("main", expr)]).expect("compiles");
    wasmparser::Validator::new()
        .validate_all(&linked.bytes)
        .unwrap_or_else(|e| panic!("the compiled module is not valid: {e}"));
    let engine = Engine::default();
    let module = Module::new(&engine, &linked.bytes).expect("wasmtime compiles the module");
    run_expression(&engine, &module, "main", &input.to_string())
}

/// The result of `source` compiled and run against `input`, which holds `data`.
fn compiled(source: &str, data: Value) -> Result<Value, String> {
    run_ir(&ir(source), &json!({"data": data}))
        .outcome
        .map(|text| serde_json::from_str(&text).expect("the result is JSON"))
}

/// The compiled result of `source`, which must be a value.
fn value(source: &str, data: Value) -> Value {
    compiled(source, data).expect("the compiled expression gives a value")
}

#[test]
fn a_reference_reads_a_path_into_the_input() {
    let data = json!({"order": {"lines": [{"qty": 2, "price": 1.5}, {"qty": 1, "price": 4}]}});
    assert_eq!(
        value(
            "(reduce + 0 (mapv (fn [l] (* (:qty l) (:price l))) (:lines (:order data))))",
            data.clone()
        ),
        json!(7.0)
    );
    assert_eq!(value("(:missing data)", data.clone()), json!(null));
    assert_eq!(value("(:x (:missing data) 5)", data), json!(5));

    // A path of several names, and names the input does not have.
    let input = json!({"steps": {"fetch": {"outputs": {"total": 12}}}, "data": 3});
    let path = |path: &str| PureExprIr::Ref {
        path: path.to_string(),
    };
    let read = |path_text: &str| run_ir(&path(path_text), &input).outcome;
    assert_eq!(read("steps.fetch.outputs.total").unwrap(), "12");
    assert_eq!(read("steps.fetch.outputs").unwrap(), r#"{"total":12}"#);
    assert_eq!(read("steps.other.outputs.total").unwrap(), "null");
    assert_eq!(read("data.total").unwrap(), "null");
    assert_eq!(read("variables").unwrap(), "null");
}

#[test]
fn a_refusal_gives_its_reason_and_no_result() {
    let refusal_message = |raw: String| -> String {
        let v: Value = serde_json::from_str(&raw).expect("status 0 error is JSON");
        assert_eq!(v["code"], Value::Null, "{v}");
        assert_eq!(v["category"], "unknown", "{v}");
        assert_eq!(v["severity"], "error", "{v}");
        v["message"].as_str().expect("message string").to_string()
    };
    assert_eq!(
        refusal_message(compiled("(/ 1 0)", json!({})).unwrap_err()),
        "division by zero"
    );
    let reason = refusal_message(compiled("(inc (:s data))", json!({"s": "x"})).unwrap_err());
    assert!(reason.contains("inc"), "{reason}");
    // Inside a loop, inside a call's arguments.
    let reason = refusal_message(
        compiled("(str \"a\" (mapv (fn [x] (/ 10 x)) [1 2 0 5]))", json!({})).unwrap_err(),
    );
    assert_eq!(reason, "division by zero");
    let reason =
        refusal_message(compiled("(reduce (fn [a b] (str a b)) [])", json!({})).unwrap_err());
    assert!(reason.contains("reduce"), "{reason}");
    let reason = refusal_message(compiled("(let [[a b] 5] a)", json!({})).unwrap_err());
    assert!(reason.contains("let"), "{reason}");
    // `fail` raises its exact JSON payload, matching `workflow::compile`.
    let failed: Value =
        serde_json::from_str(&compiled("(fail {:code \"CUSTOM\" :n 7})", json!({})).unwrap_err())
            .expect("fail error is JSON");
    assert_eq!(failed, json!({"code": "CUSTOM", "n": 7}));
    // A branch not taken refuses nothing.
    assert_eq!(
        compiled("(if true 1 (/ 1 0))", json!({})).unwrap(),
        json!(1)
    );
}

#[test]
fn input_that_is_not_json_is_refused() {
    let linked = compile(&runtime(), &[("main", &ir("1"))]).unwrap();
    let engine = Engine::default();
    let module = Module::new(&engine, &linked.bytes).unwrap();
    let raw = run_expression(&engine, &module, "main", "{")
        .outcome
        .unwrap_err();
    let err: Value = serde_json::from_str(&raw).expect("refusal is JSON");
    assert_eq!(err["code"], Value::Null, "{err}");
    assert_eq!(err["severity"], "error", "{err}");
    assert!(
        err["message"]
            .as_str()
            .unwrap_or("")
            .starts_with("invalid JSON"),
        "{err}"
    );
}

#[test]
fn a_map_key_that_is_a_number_is_written_as_its_text() {
    // JSON has no key but a string.
    assert_eq!(compiled("(assoc {} 1 2)", json!({})), Ok(json!({"1": 2})));
}

#[test]
fn ir_the_parser_does_not_write_compiles_too() {
    let lit = |value: Value| PureExprIr::Lit { value };
    let input = json!({});
    let run = |expr: &PureExprIr| run_ir(expr, &input).outcome.unwrap();

    // A map with string keys, a literal that is a collection, an integer past a long.
    let map = PureExprIr::Entries {
        entries: vec![
            (lit(json!("a")), lit(json!(18_446_744_073_709_551_615_u64))),
            (lit(json!("b")), lit(json!([1, 2.0, {"k": null}]))),
        ],
    };
    assert_eq!(
        run(&map),
        r#"{"a":18446744073709551615,"b":[1,2.0,{"k":null}]}"#
    );
    // A name nothing binds is nil.
    let unbound = PureExprIr::Local {
        name: "nobody".to_string(),
    };
    assert_eq!(run(&unbound), "null");
    // 3-arg `get` uses the default only when the key is absent: `nil` under the key is found.
    let lookup = |target: Value| PureExprIr::Call {
        op: PureExprOp::Get,
        args: vec![
            lit(target),
            PureExprIr::Kw {
                name: "k".to_string(),
            },
            PureExprIr::Call {
                op: PureExprOp::Add,
                args: vec![lit(json!(1)), lit(json!(2))],
            },
        ],
    };
    assert_eq!(run(&lookup(json!({"k": null}))), "null");
    assert_eq!(run(&lookup(json!({"j": 1}))), "3");
    assert_eq!(run(&lookup(json!(null))), "3");
}

#[test]
fn several_expressions_share_one_module() {
    let (first, second) = (ir("(+ 1 2)"), ir("(str \"a\" (:n data))"));
    let runtime = runtime();
    let linked = compile(&runtime, &[("first", &first), ("second", &second)]).unwrap();
    let engine = Engine::default();
    let module = Module::new(&engine, &linked.bytes).unwrap();
    let exports: Vec<&str> = module.exports().map(|e| e.name()).collect();
    assert_eq!(exports, ["memory", "alloc", "first", "second"]);
    assert_eq!(module.imports().count(), 0);
    let input = r#"{"data": {"n": 7}}"#;
    let run = |export: &str| {
        run_expression(&engine, &module, export, input)
            .outcome
            .unwrap()
    };
    assert_eq!(run("first"), "3");
    assert_eq!(run("second"), "\"a7\"");

    // The same expressions give the same bytes.
    let again = compile(&runtime, &[("first", &first), ("second", &second)]).unwrap();
    assert_eq!(linked.bytes, again.bytes);
    // A small program leaves much of the runtime out.
    assert!(linked.kept_functions < linked.runtime_functions * 2 / 3);
}

#[test]
fn a_name_is_used_once() {
    let one = ir("1");
    let runtime = runtime();
    for names in [["a", "a"], ["alloc", "b"], ["memory", "b"]] {
        let result = compile(&runtime, &[(names[0], &one), (names[1], &one)]);
        assert!(matches!(result, Err(CompileError::Name(_))), "{names:?}");
    }
}

#[test]
fn a_loop_holds_one_iteration_s_values() {
    // 4,000 iterations, each making 100 strings: 400,000 values in all. With a scope around
    // each iteration the memory stays where a few iterations put it.
    let source = "(reduce (fn [acc i] (+ acc (count (mapv (fn [x] (str x \"-\" i)) (range 100))))) \
                  0 (range 4000))";
    let small = run_ir(&ir("(count (range 4000))"), &json!({}));
    let ran = run_ir(&ir(source), &json!({}));
    assert_eq!(ran.outcome.unwrap(), "400000");
    assert!(
        ran.memory <= small.memory + 2 * 65_536,
        "memory grew from {} to {} bytes",
        small.memory,
        ran.memory
    );
}

#[test]
fn a_value_carried_out_of_a_loop_outlives_its_scope() {
    // What `some` and `reduce` give was made inside an iteration's scope, or outside the
    // loop altogether; either way it is still there after.
    assert_eq!(
        value(
            "(let [found (some (fn [x] (if (> x 2) {:hit x})) [1 2 3 4])] [found found])",
            json!({})
        ),
        json!([{"hit": 3}, {"hit": 3}])
    );
    assert_eq!(
        value(
            "(let [big [1 2 3] kept (reduce (fn [acc x] (if (> x 1) big acc)) big [0 1 2 3])] \
             [kept big (count big)])",
            json!({})
        ),
        json!([[1, 2, 3], [1, 2, 3], 3])
    );
    assert_eq!(
        value(
            "(let [v [5 6]] [(reduce (fn [acc x] x) v) (filter (fn [x] (= x 6)) v) v])",
            json!({})
        ),
        json!([6, [6], [5, 6]])
    );
    // Loops inside loops, and a collection form in a call's later argument.
    assert_eq!(
        value(
            "(+ 1 (count (mapcat (fn [x] (mapv (fn [y] (* x y)) [1 2 3])) [1 2])) \
             (reduce + (map-indexed (fn [i x] (* i x)) [5 6 7])))",
            json!({})
        ),
        json!(27)
    );
    assert_eq!(
        value(
            "(group-by (fn [x] (:k x)) (sort-by (fn [x] (- (:v x))) (:items data)))",
            json!({"items": [{"k": "a", "v": 1}, {"k": "b", "v": 2}, {"k": "a", "v": 3}]})
        ),
        json!({"a": [{"k": "a", "v": 3}, {"k": "a", "v": 1}], "b": [{"k": "b", "v": 2}]})
    );
}

#[test]
fn inlined_ops_direct_get_key_root_caching_and_leave_replace_preserve_semantics() {
    // Fixed-handle predicates, truthiness, and comparisons against nil/true/false.
    assert_eq!(
        value(
            "[(not nil) (not false) (not true) (not 0) \
              (boolean nil) (boolean false) (boolean true) (boolean 0) \
              (nil? nil) (nil? false) (some? nil) (some? false) \
              (boolean? nil) (boolean? true) (boolean? false) (boolean? 1) \
              (= (:a data) nil) (not= (:b data) false) (= (:c data) true) \
              (if (not (:a data)) :t1 :f1) (if (nil? (:a data)) :t2 :f2) \
              (if (some? (:b data)) :t3 :f3) (if (= (:b data) false) :t4 :f4)]",
            json!({"a": null, "b": false, "c": true})
        ),
        json!([
            true, true, false, false, false, false, true, true, true, false, false, true, false,
            true, true, false, true, false, true, "t1", "t2", "t3", "t4"
        ])
    );

    // Direct `rt_get_key`: map hits (including nil values), misses, sets, and non-collections.
    assert_eq!(
        value(
            "[(get (:m data) :a) (get (:m data) :missing :fallback) \
              (get (:m data) :n :fallback) (get #{\"x\" \"y\"} \"x\") \
              (get #{\"x\"} \"z\" :none) (get [1 2] \"a\" :none) \
              (:a (:m data) :fallback)]",
            json!({"m": {"a": 1, "n": null}})
        ),
        json!([1, "fallback", null, "x", "none", "none", 1])
    );

    // 3-arg `get` evaluates its default eagerly, even when the key exists.
    let eager = run_ir(&ir("(get (:m data) :a (/ 1 0))"), &json!({"m": {"a": 1}}));
    assert!(
        eager.outcome.is_err(),
        "3-arg get must evaluate default eagerly"
    );

    // Repeated `data` root references cached across loop iterations.
    assert_eq!(
        value(
            "(+ (:base data) (reduce + 0 (mapv (fn [x] (+ x (:bonus data))) (:xs data))))",
            json!({"base": 10, "bonus": 2, "xs": [1, 2, 3]})
        ),
        json!(22)
    );

    // 1-binding `loop`/`recur` exercising `rt_scope_leave_replace` with inner and outer values.
    assert_eq!(
        value(
            "(let [keep {:k 1}] \
              [(loop [n 5] (if (= n 0) keep (recur (dec n)))) keep])",
            json!({})
        ),
        json!([{"k": 1}, {"k": 1}])
    );

    // An expression using only inlined fixed-handle ops keeps no more runtime functions than a
    // plain literal expression.
    let runtime = runtime();
    let literal = compile(&runtime, &[("f", &ir("true"))]).unwrap();
    let inlined = compile(
        &runtime,
        &[(
            "f",
            &ir("(if (not (nil? (boolean (boolean? (= nil false))))) true false)"),
        )],
    )
    .unwrap();
    assert_eq!(inlined.kept_functions, literal.kept_functions);
}

#[test]
fn a_helper_call_lowered_without_its_helper_fails_instead_of_giving_an_argument() {
    let wf = runtara_lisp::parse_workflow(
        "(ns t.h)\n(defn- add2 [a b] (+ a b))\n(defn run [data]\n  (add2 1 2))\n",
    )
    .expect("parses");
    let ctx = EvalContext::workflow();
    // With its helper the call is the helper's body.
    let with = runtara_lisp::eval::lower_pure_expr_with_helpers(&wf.body.node, &wf.helpers, &ctx)
        .expect("pure");
    assert_eq!(run_ir(&with, &json!({"data": {}})).outcome.unwrap(), "3");
    // Without it the call fails, naming the helper, rather than giving `2`.
    let without = lower_pure_expr(&wf.body.node, &ctx).expect("pure");
    let error = run_ir(&without, &json!({"data": {}})).outcome.unwrap_err();
    assert!(error.contains("`add2`"), "{error}");
}

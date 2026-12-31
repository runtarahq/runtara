// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What is live where a program suspends: the live map the description gives each site,
//! and what a capture there takes, read back through the snapshot encoding.
//!
//! Each program runs under the durable plug over the fake host, compiled so that the module
//! keeps `rt_snapshot_taken`. Nothing is restored from what is taken: these check that it is
//! all a program holds, named as the map names it.

mod common;

use common::durable_runtime_bytes;
use runtara_compiler::workflow::{Compiled, Live, compile_keeping};
use runtara_lisp_rt::snapshot;
use runtara_test_host::forms::TestForms;
use runtara_test_host::{Answer, Ended, Host, declarations, declarations_that_start, run};
use serde_json::{Value, json};
use wasmtime::{Engine, Module};

const HEADER: &str = "(ns case (:require [runtara.core :as wf] [store :as store]))\n\
                      (def config {:name \"Case\"})\n";

fn compile(program: &str) -> Compiled {
    let declared = declarations(&["store/get-order"], &[]);
    let forms = TestForms::new(&declared);
    compile_keeping(
        &format!("{HEADER}{program}"),
        &declared,
        &forms,
        durable_runtime_bytes(),
        &["rt_snapshot_taken"],
    )
    .unwrap_or_else(|e| panic!("{e}"))
}

/// Run `program` over `script` until it suspends, and give what it took and the live map of
/// the site where it did.
fn suspend(program: &str, data: Value, script: &[(&str, Answer)]) -> (Value, Option<Vec<Live>>) {
    let compiled = compile(program);
    let engine = Engine::default();
    let module = Module::new(&engine, &compiled.module).unwrap();
    let mut host = Host::default();
    for (effect, answer) in script {
        host.script(effect, answer.clone());
    }
    let input = json!({"data": data, "variables": {}, "run": {}});
    let (ended, host) = run(&engine, &module, &compiled.description, host, &input);
    assert!(matches!(ended, Ended::Suspended(_)), "{ended:?}");
    let taken = host.snapshot.expect("a capture where it suspended");
    let branch = taken["branch"].as_u64().unwrap() as usize;
    let pc = taken["pc"].as_u64().unwrap() as u32;
    (
        taken,
        compiled.description.branches[branch].get(&pc).cloned(),
    )
}

#[test]
fn a_capture_names_the_build_it_is_good_for() {
    let program = "(defn run [data] (:total (store/get-order {:id 1})))";
    let compiled = compile(program);
    let (taken, _) = suspend(program, json!({}), &[("store/get-order", not_yet())]);
    assert_eq!(taken["build"], json!(compiled.description.build));
    assert_eq!(compiled.description.build.len(), 64);
}

#[test]
fn the_build_is_the_same_for_the_same_program_and_changes_with_it() {
    let a = "(defn run [data] (let [x (:a data)] (store/get-order {:id x})))";
    let b = "(defn run [data] (let [y (:a data)] (store/get-order {:id y})))";
    assert_eq!(compile(a).description.build, compile(a).description.build);
    assert_ne!(compile(a).description.build, compile(b).description.build);
    // Laid out otherwise, it is the same program: a capture is good for both.
    let a_spread = "(defn run [data]\n  (let [x (:a data)]\n    (store/get-order {:id x})))";
    assert_eq!(
        compile(a).description.build,
        compile(a_spread).description.build
    );
}

/// What was taken, as the JSON of each value, beside what the map says it is.
fn values(taken: &Value) -> Vec<Value> {
    snapshot::decode(&taken["values"])
        .expect("the values decode")
        .iter()
        .map(|v| runtara_lisp_rt::value::encode(v).unwrap())
        .collect()
}

fn not_yet() -> Answer {
    Answer::NotYet(json!("later"))
}

#[test]
fn a_let_holds_the_bindings_before_the_call() {
    let (taken, live) = suspend(
        "(defn run [data]
           (let [a     (:a data)
                 [x y] [1 2]
                 order (store/get-order {:id a})]
             [a x y order]))",
        json!({"a": 7}),
        &[("store/get-order", not_yet())],
    );
    assert_eq!(
        live,
        Some(vec![
            Live::Let(Some("a".into())),
            Live::Let(Some("x".into())),
            Live::Let(Some("y".into())),
        ])
    );
    assert_eq!(values(&taken), vec![json!(7), json!(1), json!(2)]);
    assert_eq!(taken["path"], json!([]));
    assert_eq!(taken["deadlines"], json!([]));
}

#[test]
fn a_loop_holds_its_bindings_on_the_pass_under_way() {
    let (taken, live) = suspend(
        "(defn run [data]
           (loop [n 0 total 10]
             (if (< n 5)
               (let [message (wf/wait-for-signal)]
                 (recur (inc n) (+ total (:k message))))
               total)))",
        json!({}),
        &[
            (
                "runtara.core/wait-for-signal",
                Answer::Value(json!({"k": 1})),
            ),
            (
                "runtara.core/wait-for-signal",
                Answer::Value(json!({"k": 2})),
            ),
            ("runtara.core/wait-for-signal", not_yet()),
        ],
    );
    assert_eq!(
        live,
        Some(vec![
            Live::Let(None),
            Live::Loop(Some("n".into())),
            Live::Loop(Some("total".into())),
        ])
    );
    assert_eq!(values(&taken), vec![json!(false), json!(2), json!(13)]);
    assert_eq!(taken["path"], json!([2]), "the pass is in the path");
}

#[test]
fn an_effect_among_arguments_is_taken_with_the_arguments_before_it() {
    let (taken, live) = suspend(
        "(defn run [data]
           (str (:name data) \"-\" (:tag (store/get-order {:id 1}))))",
        json!({"name": "order"}),
        &[("store/get-order", not_yet())],
    );
    // Settled: the argument before the call is bound, under a name no program can write.
    let Some([Live::Let(Some(name))]) = live.as_deref() else {
        panic!("{live:?}")
    };
    assert!(name.starts_with('#'), "{name}");
    assert_eq!(values(&taken), vec![json!("order")]);
}

#[test]
fn a_mapping_form_holds_its_items_and_its_results_so_far() {
    let (taken, live) = suspend(
        "(defn run [data]
           (mapv (fn [id] (:total (store/get-order {:id id}))) (:ids data)))",
        json!({"ids": [4, 5, 6]}),
        &[
            ("store/get-order", Answer::Value(json!({"total": 40}))),
            ("store/get-order", not_yet()),
        ],
    );
    assert_eq!(
        live,
        Some(vec![
            Live::EachItems,
            Live::Let(None),
            Live::Let(Some("id".into())),
            Live::EachResults,
        ])
    );
    assert_eq!(
        values(&taken),
        vec![json!([4, 5, 6]), json!(3), json!(5), json!([40])]
    );
    assert_eq!(taken["path"], json!([1]));
}

#[test]
fn a_handler_holds_its_error() {
    let (taken, live) = suspend(
        "(defn run [data]
           (try
             (fn [] (store/get-order {:id 1}))
             (fn [e] (let [_ (wf/wait-for-signal)] (:code e)))))",
        json!({}),
        &[
            ("store/get-order", Answer::Error(json!({"code": "GONE"}))),
            ("runtara.core/wait-for-signal", not_yet()),
        ],
    );
    assert_eq!(live, Some(vec![Live::Handler("e".into())]));
    let error = &values(&taken)[0];
    assert_eq!(error["code"], json!("GONE"));
}

#[test]
fn a_deadline_around_the_call_is_taken() {
    let (taken, live) = suspend(
        "(defn run [data]
           ^{:timeout-ms 1000} (loop [n 0]
             (if (< n 1)
               (let [m (wf/wait-for-signal)] (recur (inc n)))
               n)))",
        json!({}),
        &[
            ("runtara.core/now", Answer::Value(json!(500))),
            ("runtara.core/wait-for-signal", not_yet()),
        ],
    );
    assert_eq!(
        live,
        Some(vec![Live::Let(None), Live::Loop(Some("n".into()))])
    );
    assert_eq!(taken["deadlines"], json!([1500]));
}

#[test]
fn a_future_s_failure_is_taken_with_whether_it_was_raised() {
    let (taken, live) = suspend(
        "(defn run [data]
           (let [f (future (fail {:code \"UNPAID\"}))]
             (let [_ (wf/wait-for-signal)]
               (try (fn [] @f) (fn [e] (:code e))))))",
        json!({}),
        &[("runtara.core/wait-for-signal", not_yet())],
    );
    // The futures of a `let` are one map, each under its name: the failure is held in it.
    assert_eq!(live, Some(vec![Live::Let(Some("__futures_1".into()))]));
    assert_eq!(
        taken["values"]["values"],
        json!([{"~m": [["f", {"~d": 0}]]}]),
        "{taken}"
    );
    assert_eq!(
        taken["values"]["deferred"],
        json!([{"id": "f_c", "error": {"~m": [["code", "UNPAID"]]}, "raised": false}])
    );
}

#[test]
fn a_call_inside_a_parallel_form_has_a_live_map_and_each_branch_captures_its_own_pair() {
    let compiled = compile(
        "(defn run [data]
           (let [a (future (store/get-order {:id 1}))
                 b (future (store/get-order {:id 2}))]
             [@a @b]))",
    );
    assert!(!compiled.description.live.is_empty());
    assert!(compiled.description.live.iter().all(Option::is_some));
    assert_eq!(compiled.description.branches.len(), 3);
    let engine = Engine::default();
    let module = Module::new(&engine, &compiled.module).unwrap();
    let mut host = Host::default();
    host.script("store/get-order", not_yet());
    host.script("store/get-order", not_yet());
    let input = json!({"data": {}, "variables": {}, "run": {}});
    let (ended, host) = run(&engine, &module, &compiled.description, host, &input);
    assert!(matches!(ended, Ended::Suspended(_)), "{ended:?}");
    let taken = host.snapshot.expect("a capture at the root form");
    assert_eq!(taken["branch"], 0, "{taken}");
    assert_eq!(taken["path"], json!([]), "{taken}");
    assert!(host.store.contains_key(b"_c".as_slice()));
    assert!(host.store.contains_key(b"a_c".as_slice()));
    assert!(host.store.contains_key(b"b_c".as_slice()));
}

#[test]
fn after_a_parallel_form_whose_calls_overlapped_the_runtime_holds_nothing_of_it() {
    // Effects that can be started: the futures' calls run ahead and overlap.
    let declared = declarations_that_start(&["store/get-order"], &[], true);
    let forms = TestForms::new(&declared);
    let compiled = compile_keeping(
        &format!(
            "{HEADER}(defn run [data]
               (let [a (future (store/get-order {{:id 1}}))
                     b (future (store/get-order {{:id 2}}))]
                 (let [both [@a @b]
                       _    (wf/wait-for-signal)]
                   both)))"
        ),
        &declared,
        &forms,
        durable_runtime_bytes(),
        &["rt_snapshot_taken"],
    )
    .unwrap();
    let engine = Engine::default();
    let module = Module::new(&engine, &compiled.module).unwrap();
    let mut host = Host::default();
    host.script("store/get-order", Answer::Value(json!(1)));
    host.script("store/get-order", Answer::Value(json!(2)));
    host.script("runtara.core/wait-for-signal", not_yet());
    let input = json!({"data": {}, "variables": {}, "run": {}});
    let (ended, host) = run(&engine, &module, &compiled.description, host, &input);
    assert!(matches!(ended, Ended::Suspended(_)), "{ended:?}");
    assert!(
        host.events.iter().any(|e| e.starts_with("start")),
        "{:?}",
        host.events
    );
    let taken = host.snapshot.expect("a capture at the wait");
    assert!(taken.get("refused").is_none(), "{taken}");
}

#[test]
fn a_run_that_ends_takes_nothing() {
    let compiled = compile("(defn run [data] (:total (store/get-order {:id 1})))");
    let engine = Engine::default();
    let module = Module::new(&engine, &compiled.module).unwrap();
    let mut host = Host::default();
    host.script("store/get-order", Answer::Value(json!({"total": 3})));
    let input = json!({"data": {}, "variables": {}, "run": {}});
    let (ended, host) = run(&engine, &module, &compiled.description, host, &input);
    assert_eq!(ended, Ended::Value(json!(3)));
    assert_eq!(host.snapshot, None);
}

#[test]
fn a_discarded_sequential_mapping_form_elides_its_results_buffer() {
    let (taken, live) = suspend(
        "(defn run [data]
           (let [_ (mapv (fn [id] (store/get-order {:id id})) (:ids data))]
             :done))",
        json!({"ids": [4, 5, 6]}),
        &[
            ("store/get-order", Answer::Value(json!({"total": 40}))),
            ("store/get-order", not_yet()),
        ],
    );
    assert_eq!(
        live,
        Some(vec![Live::EachItems, Live::Let(Some("id".into()))]),
        "discarded sequential mapv must not capture EachResults"
    );
    assert_eq!(values(&taken), vec![json!([4, 5, 6]), json!(5)]);
    assert_eq!(taken["path"], json!([1]));
}

#[test]
fn an_effect_result_only_read_by_keyword_fields_is_auto_narrowed_in_snapshots() {
    let (taken, live) = suspend(
        "(defn run [data]
           (let [order (store/get-order {:id 1})
                 _     (wf/wait-for-signal)]
             {:id (:id order) :total (:total order)}))",
        json!({}),
        &[
            (
                "store/get-order",
                Answer::Value(json!({
                    "id": "ord-9",
                    "total": 99,
                    "huge_blob": "x".repeat(4096)
                })),
            ),
            ("runtara.core/wait-for-signal", not_yet()),
        ],
    );
    assert_eq!(
        live,
        Some(vec![
            Live::Let(Some("order:id".into())),
            Live::Let(Some("order:total".into())),
        ]),
        "full `order` map should not be captured at the suspension"
    );
    assert_eq!(values(&taken), vec![json!("ord-9"), json!(99)]);
    assert!(
        !taken.to_string().contains("huge_blob"),
        "snapshot must not contain unused fields: {taken}"
    );
}

#[test]
fn pure_map_bindings_and_nested_static_paths_are_auto_narrowed_in_snapshots() {
    let (taken, live) = suspend(
        "(defn run [data]
           (let [order (store/get-order {:id 1})
                 meta  (assoc (:raw data) :tag \"v2\")
                 _     (wf/wait-for-signal)]
             {:cid (:id (:customer order))
              :zip (get-in order [:customer :address :zip])
              :tag (:tag meta)
              :mid (get-in meta [:nested :id])}))",
        json!({
            "raw": {
                "nested": {"id": "m-7", "secret_blob": "q".repeat(2048)},
                "unused_top": "r".repeat(2048)
            }
        }),
        &[
            (
                "store/get-order",
                Answer::Value(json!({
                    "customer": {
                        "id": "cust-3",
                        "address": {"zip": "00-001", "notes": "n".repeat(2048)},
                        "history": "h".repeat(2048)
                    },
                    "huge_blob": "x".repeat(4096)
                })),
            ),
            ("runtara.core/wait-for-signal", not_yet()),
        ],
    );
    assert_eq!(
        live,
        Some(vec![
            Live::Let(Some("order:customer.address.zip".into())),
            Live::Let(Some("order:customer.id".into())),
            Live::Let(Some("meta:nested.id".into())),
            Live::Let(Some("meta:tag".into())),
        ]),
        "pure map bindings and nested static paths should be auto-narrowed"
    );
    assert_eq!(
        values(&taken),
        vec![json!("00-001"), json!("cust-3"), json!("m-7"), json!("v2")]
    );
    let snap = taken.to_string();
    for forbidden in ["huge_blob", "history", "notes", "secret_blob", "unused_top"] {
        assert!(
            !snap.contains(forbidden),
            "snapshot must not contain unused field `{forbidden}`: {snap}"
        );
    }
}

#[test]
fn every_site_outside_a_parallel_form_has_a_live_map() {
    let compiled = compile(
        "(defn run [data]
           (let [a (store/get-order {:id 1})
                 b (mapv (fn [id] (store/get-order {:id id})) [1 2])]
             (loop [n 0]
               (if (< n 2) (let [_ (wf/wait-for-signal)] (recur (inc n))) [a b]))))",
    );
    assert!(compiled.description.live.iter().all(Option::is_some));
    assert_eq!(
        compiled.description.live.len(),
        compiled.description.sites.len()
    );
}

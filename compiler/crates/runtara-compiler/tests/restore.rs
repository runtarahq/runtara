// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Resuming from a capture: a run that suspends is run again over the durable plug's store,
//! and goes straight down to where its last kept capture was taken, replaying only what was
//! recorded after it.
//!
//! Every program here is run to its end three ways over the fake host, and must end the
//! same way and call the same effects in the same order each time:
//!
//! - with a store that keeps no capture: every resume replays from the start, as before
//!   captures were restored;
//! - with a store that keeps every capture;
//! - with a store that keeps one capture in three, so that a resume restores an older one
//!   and replays what came after it.
//!
//! and again with a host that crashes partway through runs. A store that keeps captures
//! must be read less than one that keeps none.

mod common;

use common::drive::{CAPTURE, Crash, Driven, Keeps, Ready, drive};
use proptest::prelude::*;
use runtara_test_host::{Answer, Ended, Host, run};
use serde_json::{Value, json};

const HEADER: &str = "(ns case (:require [runtara.core :as wf] [store :as store] \
                      [echo :as echo] [mail :as mail]))\n(def config {:name \"Case\"})\n";

fn ready(program: &str) -> Ready {
    common::drive::ready(&format!("{HEADER}{program}"))
}

/// [`ready`], with every effect one that can be started: parallel bodies run in waves.
fn ready_in_waves(program: &str) -> Ready {
    common::drive::ready_starting(&format!("{HEADER}{program}"), true)
}

/// Drive `program` every way, check each ends as the replay does, and give the replay's and
/// the restored runs' reads.
fn every_way(program: &str, data: Value, script: &[(&str, Answer)]) -> (Driven, Driven) {
    let compiled = ready(program);
    let replayed = drive(&compiled, &data, script, Keeps::None, Crash::Never);
    assert!(
        !matches!(replayed.ended, Ended::Aborted(_)),
        "{program}\n{:?}",
        replayed.ended
    );
    let restored = drive(&compiled, &data, script, Keeps::Every, Crash::Never);
    for (way, driven) in [
        ("every capture kept", &restored),
        (
            "one capture in three kept",
            &drive(&compiled, &data, script, Keeps::OneIn(3), Crash::Never),
        ),
        (
            "every capture kept, crashing",
            &drive(&compiled, &data, script, Keeps::Every, Crash::EveryRun(2)),
        ),
        (
            "one capture in two kept, crashing",
            &drive(
                &compiled,
                &data,
                script,
                Keeps::OneIn(2),
                Crash::EveryRun(1),
            ),
        ),
    ] {
        assert_eq!(driven.ended, replayed.ended, "{way}: {program}");
        assert_eq!(driven.calls, replayed.calls, "{way}: {program}");
    }
    (replayed, restored)
}

/// Each answer of `effect` comes after a "not yet": the program suspends at every call.
fn suspending(
    effect: &'static str,
    answers: impl IntoIterator<Item = Value>,
) -> Vec<(&'static str, Answer)> {
    answers
        .into_iter()
        .flat_map(|value| {
            [
                (effect, Answer::NotYet(json!("later"))),
                (effect, Answer::Value(value)),
            ]
        })
        .collect()
}

/// A program that suspends often reads the store less where captures are kept.
fn reads_less(replayed: &Driven, restored: &Driven) {
    assert!(
        restored.gets < replayed.gets,
        "restored {} reads, replayed {}",
        restored.gets,
        replayed.gets
    );
}

#[test]
fn a_let_resumes_after_its_bindings() {
    let (replayed, restored) = every_way(
        "(defn run [data]
           (let [first  (store/get-order {:id 1})
                 second (store/get-order {:id 2})
                 [a b]  [(:total first) (:total second)]
                 [x y]  [(+ a b) (:k data)]
                 third  (store/get-order {:id 3})
                 fourth (store/get-order {:id 4})]
             [a b x y (:total third) (:total fourth)]))",
        json!({"k": "kept"}),
        &suspending("store/get-order", (1..=4).map(|n| json!({"total": n * 10}))),
    );
    assert_eq!(
        replayed.ended,
        Ended::Value(json!([10, 20, 30, "kept", 30, 40]))
    );
    reads_less(&replayed, &restored);
}

#[test]
fn a_loop_resumes_on_the_pass_it_was_on() {
    let (replayed, restored) = every_way(
        "(defn run [data]
           (loop [n 0 total 10 seen []]
             (if (< n 12)
               (let [message (wf/wait-for-signal)]
                 (recur (inc n) (+ total (:k message)) (conj seen n)))
               [total seen])))",
        json!({}),
        &suspending(
            "runtara.core/wait-for-signal",
            (0..12).map(|k| json!({"k": k})),
        ),
    );
    assert_eq!(
        replayed.ended,
        Ended::Value(json!([76, [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]]))
    );
    reads_less(&replayed, &restored);
}

#[test]
fn nested_loops_resume_on_both_passes() {
    let (replayed, restored) = every_way(
        "(defn run [data]
           (loop [i 0 out []]
             (if (< i 3)
               (recur (inc i)
                      (conj out ^{:id \"inner\"} (loop [j 0 sum 0]
                                  (if (< j 3)
                                    (recur (inc j) (+ sum (* i (:k ^{:id \"signal\"} (wf/wait-for-signal)))))
                                    sum))))
               out)))",
        json!({}),
        &suspending("runtara.core/wait-for-signal", (1..=9).map(|k| json!({"k": k}))),
    );
    assert_eq!(replayed.ended, Ended::Value(json!([0, 15, 48])));
    // Nine short passes: a resume reads about as much restored as replayed, the capture
    // and the steps around its site against the few steps before it.
    assert!(
        restored.gets <= replayed.gets + 9 * 2,
        "{} {}",
        restored.gets,
        replayed.gets
    );
}

#[test]
fn a_mapping_form_resumes_at_its_item_with_its_results_so_far() {
    let (replayed, restored) = every_way(
        "(defn run [data]
           (mapv (fn [id] (+ id (:total (store/get-order {:id id})))) (:ids data)))",
        json!({"ids": [1, 2, 3, 4, 5, 6]}),
        &suspending(
            "store/get-order",
            (1..=6).map(|n| json!({"total": n * 100})),
        ),
    );
    assert_eq!(
        replayed.ended,
        Ended::Value(json!([101, 202, 303, 404, 505, 606]))
    );
    reads_less(&replayed, &restored);
}

#[test]
fn a_mapping_form_inside_a_loop_resumes_at_both() {
    let (replayed, _) = every_way(
        "(defn run [data]
           (loop [round 0 out []]
             (if (< round 2)
               (recur (inc round)
                      (conj out (mapv (fn [x] (* x (:k (wf/wait-for-signal)))) [1 2 3])))
               out)))",
        json!({}),
        &suspending(
            "runtara.core/wait-for-signal",
            (1..=6).map(|k| json!({"k": k})),
        ),
    );
    assert_eq!(
        replayed.ended,
        Ended::Value(json!([[1, 4, 9], [4, 10, 18]]))
    );
}

#[test]
fn a_handler_resumes_with_the_error_it_caught() {
    let mut script = vec![(
        "store/get-order",
        Answer::Error(json!({"code": "GONE", "id": 1})),
    )];
    script.extend(suspending(
        "runtara.core/wait-for-signal",
        [json!({"k": 1}), json!({"k": 2})],
    ));
    let (replayed, _) = every_way(
        "(defn run [data]
           (try
             (fn [] (store/get-order {:id 1}))
             (fn [e]
               (let [a (wf/wait-for-signal)
                     b (wf/wait-for-signal)]
                 [(:code e) (:id e) (:k a) (:k b)]))))",
        json!({}),
        &script,
    );
    assert_eq!(replayed.ended, Ended::Value(json!(["GONE", 1, 1, 2])));
}

#[test]
fn a_body_under_a_handler_resumes_inside_it_and_its_failure_is_still_caught() {
    let mut script = suspending("runtara.core/wait-for-signal", [json!({"k": 1})]);
    script.push(("store/get-order", Answer::NotYet(json!("later"))));
    script.push(("store/get-order", Answer::Error(json!({"code": "GONE"}))));
    let (replayed, _) = every_way(
        "(defn run [data]
           (try
             (fn [] (let [a (wf/wait-for-signal)
                          o (store/get-order {:id (:k a)})]
                      [a o]))
             (fn [e] (str \"caught \" (:code e)))))",
        json!({}),
        &script,
    );
    assert_eq!(replayed.ended, Ended::Value(json!("caught GONE")));
}

#[test]
fn a_deadline_is_entered_again_on_the_way_down() {
    let mut script = vec![("runtara.core/now", Answer::Value(json!(500)))];
    script.extend(suspending(
        "runtara.core/wait-for-signal",
        (0..4).map(|k| json!({"k": k})),
    ));
    let (replayed, _) = every_way(
        "(defn run [data]
           ^{:timeout-ms 1000} (loop [n 0 acc 0]
             (if (< n 4)
               (recur (inc n) (+ acc (:k (wf/wait-for-signal))))
               acc)))",
        json!({}),
        &script,
    );
    assert_eq!(replayed.ended, Ended::Value(json!(6)));
}

#[test]
fn an_effect_among_arguments_resumes_with_the_arguments_before_it() {
    let (replayed, _) = every_way(
        "(defn run [data]
           (str (:name data) \"-\" (:tag ^{:id \"one\"} (store/get-order {:id 1})) \"-\"
                (:tag ^{:id \"two\"} (store/get-order {:id 2}))))",
        json!({"name": "order"}),
        &suspending(
            "store/get-order",
            [json!({"tag": "a"}), json!({"tag": "b"})],
        ),
    );
    assert_eq!(replayed.ended, Ended::Value(json!("order-a-b")));
}

#[test]
fn a_held_failure_is_restored_as_one_failure() {
    let (replayed, _) = every_way(
        "(defn run [data]
           (let [f (future (fail {:code \"UNPAID\"}))]
             (let [_ ^{:id \"one\"} (wf/wait-for-signal)
                   _ ^{:id \"two\"} (wf/wait-for-signal)]
               [(try (fn [] @f) (fn [e] (:code e)))
                (try (fn [] @f) (fn [e] (:code e)))])))",
        json!({}),
        &suspending("runtara.core/wait-for-signal", [json!({}), json!({})]),
    );
    assert_eq!(replayed.ended, Ended::Value(json!(["UNPAID", "UNPAID"])));
}

#[test]
fn a_run_inside_a_parallel_form_resumes_from_the_capture_before_it() {
    let mut script = suspending(
        "runtara.core/wait-for-signal",
        [json!({"k": 1}), json!({"k": 2})],
    );
    // The futures' calls may come in either order: both are answered alike.
    script.extend(suspending(
        "store/get-order",
        [json!({"total": 3}), json!({"total": 3})],
    ));
    let (replayed, _) = every_way(
        "(defn run [data]
           (let [a (wf/wait-for-signal)
                 b (wf/wait-for-signal)
                 f (future (store/get-order {:id 1}))
                 g (future (store/get-order {:id 2}))]
             [(:k a) (:k b) (:total @f) (:total @g)]))",
        json!({}),
        &script,
    );
    assert_eq!(replayed.ended, Ended::Value(json!([1, 2, 3, 3])));
}

#[test]
fn a_long_loop_resumes_in_constant_reads() {
    let compiled = ready(
        "(defn run [data]
           (loop [n 0 acc 0]
             (if (< n 200)
               (recur (inc n) (+ acc (:k (wf/wait-for-signal))))
               acc)))",
    );
    let script = suspending(
        "runtara.core/wait-for-signal",
        (0..200).map(|k| json!({"k": k})),
    );
    let replayed = drive(&compiled, &json!({}), &script, Keeps::None, Crash::Never);
    let restored = drive(&compiled, &json!({}), &script, Keeps::Every, Crash::Never);
    assert_eq!(restored.ended, Ended::Value(json!(19900)));
    assert_eq!(restored.ended, replayed.ended);
    assert_eq!(restored.runs, 201);
    // Replayed, the resumes read every pass recorded before: some 200 * 201 / 2. Restored,
    // each reads a handful whatever came before.
    assert!(replayed.gets > 20_000, "{}", replayed.gets);
    assert!(restored.gets < 201 * 12, "{}", restored.gets);
}

/// A loop of 100 passes with two branches in each, every call answered after a "not yet".
const BRANCHES_IN_A_LOOP: &str = "(defn run [data]
  (loop [n 0 acc 0]
    (if (< n 100)
      (let [left  (future (store/get-order {:id n}))
            right (future (store/get-order {:id (+ n 1000)}))]
        (recur (inc n) (+ acc (:total @left) (:total @right))))
      acc)))";

/// Drive [`BRANCHES_IN_A_LOOP`] replayed and restored: they end alike, and restored, a
/// resume reads the store about as much at its last pass as at its first.
fn branches_in_a_loop(ready: &Ready) {
    let script = suspending("store/get-order", (0..200).map(|_| json!({"total": 1})));
    let replayed = drive(ready, &json!({}), &script, Keeps::None, Crash::Never);
    let restored = drive(ready, &json!({}), &script, Keeps::Every, Crash::Never);
    assert_eq!(replayed.ended, Ended::Value(json!(200)));
    assert_eq!(restored.ended, replayed.ended);
    let calls = |driven: &Driven| {
        let mut calls: Vec<String> = driven
            .calls
            .iter()
            .map(|c| c.arguments.to_string())
            .collect();
        calls.sort();
        calls
    };
    assert_eq!(calls(&restored), calls(&replayed));
    // Replayed, each resume reads every pass before it: some thousands in all. Restored, a
    // handful each.
    let per_resume = restored.gets / restored.runs;
    assert!(
        per_resume < 20,
        "{} reads in {} runs",
        restored.gets,
        restored.runs
    );
    assert!(
        replayed.gets > 10 * restored.gets,
        "replayed {}, restored {}",
        replayed.gets,
        restored.gets
    );
}

#[test]
fn branches_in_a_long_loop_resume_from_the_form_in_their_pass() {
    branches_in_a_loop(&ready(BRANCHES_IN_A_LOOP));
}

#[test]
fn branches_in_a_long_loop_resume_from_the_form_in_their_pass_in_waves() {
    branches_in_a_loop(&ready_in_waves(BRANCHES_IN_A_LOOP));
}

#[test]
fn items_that_overlap_in_a_long_loop_resume_from_the_form_in_their_pass() {
    let compiled = ready(
        "(defn run [data]
           (loop [n 0 acc 0]
             (if (< n 50)
               (recur (inc n)
                      (reduce + acc (pmap (fn [i] (:total (store/get-order {:id i}))) [n (+ n 1)])))
               acc)))",
    );
    let script = suspending("store/get-order", (0..100).map(|_| json!({"total": 2})));
    let replayed = drive(&compiled, &json!({}), &script, Keeps::None, Crash::Never);
    let restored = drive(&compiled, &json!({}), &script, Keeps::Every, Crash::Never);
    assert_eq!(replayed.ended, Ended::Value(json!(200)));
    assert_eq!(restored.ended, replayed.ended);
    // A resume reads a handful, however many passes came before.
    assert!(
        restored.gets / restored.runs < 15,
        "{} reads in {} runs",
        restored.gets,
        restored.runs
    );
    // Each item is one call, so nothing inside an item is skipped; the plug reads whether the
    // steps around each item that waits have ended, a few reads more for each resume.
    assert!(
        replayed.gets > 2 * restored.gets,
        "replayed {} in {} runs, restored {} in {} runs",
        replayed.gets,
        replayed.runs,
        restored.gets,
        restored.runs
    );
}

/// Two branches, each a loop of `n` calls, each of which suspends once: the run suspends
/// `2n` times inside the one form.
fn long_branches(n: usize) -> String {
    format!(
        "(defn run [data]
  (let [left  (future (loop [i 0 acc 0]
                        (if (< i {n})
                          (recur (inc i) (+ acc (:total ^{{:id \"l\"}} (store/get-order {{:id i}}))))
                          acc)))
        right (future (loop [i 0 acc 0]
                        (if (< i {n})
                          (recur (inc i) (+ acc (:total ^{{:id \"r\"}} (store/get-order {{:id (+ i 1000)}}))))
                          acc)))]
    (+ @left @right)))"
    )
}

/// The three items of a mapping form, each a loop of `n` calls.
fn long_items(n: usize) -> String {
    format!(
        "(defn run [data]
  (reduce + 0 (pmap (fn [i]
                      (loop [j 0 acc 0]
                        (if (< j {n})
                          (recur (inc j) (+ acc (:total (store/get-order {{:id (+ (* i 100) j)}}))))
                          acc)))
                    [0 1 2])))"
    )
}

/// Drive the program `program(n)` makes, with `calls_for(n)` calls that each suspend
/// once, every way: it ends as the replay does. And restored, a resume goes down into each
/// body that waits: at twice the length, a resume reads as much as before, where replayed,
/// it runs every body from its start and reads more.
fn long_bodies_calls(
    program: impl Fn(usize) -> String,
    calls_for: impl Fn(usize) -> usize,
    waves: bool,
) {
    let reads = |n: usize| {
        let source = program(n);
        let ready = match waves {
            true => ready_in_waves(&source),
            false => ready(&source),
        };
        let calls = calls_for(n);
        let script = suspending("store/get-order", (0..calls).map(|_| json!({"total": 1})));
        let replayed = drive(&ready, &json!({}), &script, Keeps::None, Crash::Never);
        assert_eq!(replayed.ended, Ended::Value(json!(calls)));
        let sorted = |driven: &Driven| {
            let mut calls: Vec<String> = driven
                .calls
                .iter()
                .map(|c| c.arguments.to_string())
                .collect();
            calls.sort();
            calls
        };
        for (way, keeps, crash) in [
            ("every capture kept", Keeps::Every, Crash::Never),
            ("one capture in three kept", Keeps::OneIn(3), Crash::Never),
            (
                "every capture kept, crashing",
                Keeps::Every,
                Crash::EveryRun(2),
            ),
            (
                "one in two kept, crashing",
                Keeps::OneIn(2),
                Crash::EveryRun(1),
            ),
        ] {
            let driven = drive(&ready, &json!({}), &script, keeps, crash);
            assert_eq!(driven.ended, replayed.ended, "{way}");
            assert_eq!(sorted(&driven), sorted(&replayed), "{way}");
        }
        let restored = drive(&ready, &json!({}), &script, Keeps::Every, Crash::Never);
        (
            replayed.gets as f64 / replayed.runs as f64,
            restored.gets as f64 / restored.runs as f64,
        )
    };
    let (replayed, restored) = reads(40);
    let (replayed_twice, restored_twice) = reads(80);
    assert!(
        restored_twice < restored * 1.1,
        "a resume restored reads {restored:.1}, then {restored_twice:.1} at twice the length"
    );
    assert!(
        replayed_twice > replayed * 1.6,
        "a resume replayed reads {replayed:.1}, then {replayed_twice:.1} at twice the length"
    );
}

fn long_bodies(program: impl Fn(usize) -> String, bodies: usize, waves: bool) {
    long_bodies_calls(program, |n| bodies * n, waves);
}

/// 2-level nested (`NESTED`): an outer `future` runs a `loop` of `n` passes, each
/// spawning two inner `future`s beside a sibling outer `future`.
fn nested_two_levels(n: usize) -> String {
    format!(
        "(defn run [data]
  (let [order (future (store/get-order {{:id 0}}))
        total (future ^{{:id \"outer-loop\"}}
                      (loop [i 0 acc 0]
                        (if (< i {n})
                          (let [left  (future (store/get-order {{:id (+ (* i 2) 1)}}))
                                right (future (store/get-order {{:id (+ (* i 2) 2)}}))]
                            (recur (inc i) (+ acc (:total @left) (:total @right))))
                          acc)))]
    (+ (:total @order) @total)))"
    )
}

/// 3-level nested: an outer `future` contains both a `future` and a chunked `pmap`,
/// each running a `loop` of `n` passes with an inner `future` per pass.
fn nested_three_levels(n: usize) -> String {
    format!(
        "(defn run [data]
  (let [outer (future
                (let [mid (future ^{{:id \"mid-loop\"}}
                                  (loop [i 0 acc 0]
                                    (if (< i {n})
                                      (let [mid-leaf (future (store/get-order {{:id (+ i 1)}}))]
                                        (recur (inc i) (+ acc (:total @mid-leaf))))
                                      acc)))
                      fan ^{{:id \"mid-fan\" :parallelism 2}}
                          (pmap (fn [k]
                                  ^{{:id \"fan-loop\"}}
                                  (loop [j 0 acc 0]
                                    (if (< j {n})
                                      (let [fan-leaf (future (store/get-order {{:id (+ (* (+ k 1) 1000) j)}}))]
                                        (recur (inc j) (+ acc (:total @fan-leaf))))
                                      acc)))
                                [0 1])]
                  (+ @mid (reduce + 0 fan))))
        side  (future (store/get-order {{:id 9999}}))]
    (+ @outer (:total @side))))"
    )
}

#[test]
fn long_branches_resume_inside_the_branch_that_waits() {
    long_bodies(long_branches, 2, false);
}

#[test]
fn long_branches_resume_inside_the_branch_that_waits_in_waves() {
    long_bodies(long_branches, 2, true);
}

#[test]
fn long_items_that_overlap_resume_inside_the_item_that_waits() {
    long_bodies(long_items, 3, false);
}

#[test]
fn long_items_that_overlap_resume_inside_the_item_that_waits_in_waves() {
    long_bodies(long_items, 3, true);
}

#[test]
fn nested_two_levels_resume_inside_the_branch_that_waits() {
    long_bodies_calls(nested_two_levels, |n| 2 * n + 1, false);
}

#[test]
fn nested_two_levels_resume_inside_the_branch_that_waits_in_waves() {
    long_bodies_calls(nested_two_levels, |n| 2 * n + 1, true);
}

#[test]
fn nested_three_levels_resume_inside_the_branch_that_waits() {
    long_bodies_calls(nested_three_levels, |n| 3 * n + 1, false);
}

#[test]
fn nested_three_levels_resume_inside_the_branch_that_waits_in_waves() {
    long_bodies_calls(nested_three_levels, |n| 3 * n + 1, true);
}

fn check_cross_branch_deferred(program: &str, script: &[(&str, Answer)]) {
    let sorted = |driven: &Driven| {
        let mut calls: Vec<String> = driven
            .calls
            .iter()
            .map(|c| format!("{} {}", c.effect, c.arguments))
            .collect();
        calls.sort();
        calls
    };
    for waves in [false, true] {
        let compiled = match waves {
            true => ready_in_waves(program),
            false => ready(program),
        };
        let replayed = drive(&compiled, &json!({}), script, Keeps::None, Crash::Never);
        assert!(
            !matches!(replayed.ended, Ended::Aborted(_)),
            "waves={waves}: {:?}",
            replayed.ended
        );
        for (way, keeps, crash) in [
            ("every capture kept", Keeps::Every, Crash::Never),
            ("one capture in three kept", Keeps::OneIn(3), Crash::Never),
            (
                "every capture kept, crashing every run",
                Keeps::Every,
                Crash::EveryRun(1),
            ),
            (
                "one in two kept, crashing every run",
                Keeps::OneIn(2),
                Crash::EveryRun(1),
            ),
        ] {
            let driven = drive(&compiled, &json!({}), script, keeps, crash);
            assert_eq!(driven.ended, replayed.ended, "waves={waves} {way}");
            assert_eq!(sorted(&driven), sorted(&replayed), "waves={waves} {way}");
        }
    }
}

#[test]
fn cross_branch_deferred_error_and_raise_unread_match_replay() {
    let signal_script = suspending(
        "runtara.core/wait-for-signal",
        [
            json!({"k": 7, "read": false}),
            json!({"k": 7, "read": false}),
        ],
    );

    // 1-level caught cross-branch (both direct failure and suspend-then-fail on `f`).
    for f_script in [
        vec![("store/get-order", Answer::Error(json!({"code": "GONE"})))],
        vec![
            ("store/get-order", Answer::NotYet(json!("later"))),
            ("store/get-order", Answer::Error(json!({"code": "GONE"}))),
        ],
    ] {
        let mut script = f_script;
        script.extend(signal_script.clone());
        let caught_1 = "(defn run [data]
          (let [f (future (store/get-order {:id 0}))]
            (let [b1 (future (let [_ (wf/wait-for-signal)] (try (fn [] @f) (fn [e] (:code e)))))
                  b2 (future (let [m (wf/wait-for-signal)] (:k m)))]
              [@b1 @b2])))";
        let compiled = ready(caught_1);
        let replayed = drive(&compiled, &json!({}), &script, Keeps::None, Crash::Never);
        assert_eq!(replayed.ended, Ended::Value(json!(["GONE", 7])));
        check_cross_branch_deferred(caught_1, &script);

        // 1-level unread cross-branch: `b1` takes the false branch so `raise-unread` fires.
        let unread_1 = "(defn run [data]
          (let [f (future (store/get-order {:id 0}))]
            (let [b1 (future (let [m1 (wf/wait-for-signal)] (if (:read m1) @f \"skipped\")))
                  b2 (future (let [m2 (wf/wait-for-signal)] (:k m2)))]
              [@b1 @b2])))";
        let compiled = ready(unread_1);
        let replayed = drive(&compiled, &json!({}), &script, Keeps::None, Crash::Never);
        assert!(
            matches!(&replayed.ended, Ended::Error(err) if err["code"] == "GONE"),
            "{:?}",
            replayed.ended
        );
        check_cross_branch_deferred(unread_1, &script);
    }

    // 2-level nested variants: `f` raised (or skipped) inside a doubly nested branch.
    let signal_script_2 = suspending(
        "runtara.core/wait-for-signal",
        [
            json!({"k": 2, "read": false}),
            json!({"k": 2, "read": false}),
            json!({"k": 2, "read": false}),
        ],
    );
    let mut script_2 = vec![
        ("store/get-order", Answer::NotYet(json!("later"))),
        ("store/get-order", Answer::Error(json!({"code": "GONE"}))),
    ];
    script_2.extend(signal_script_2);

    let caught_2 = "(defn run [data]
      (let [f (future (store/get-order {:id 0}))]
        (let [outer (future
                      (let [inner (future
                                    (let [_ (wf/wait-for-signal)]
                                      (try (fn [] @f) (fn [e] (:code e)))))
                            sib   (future
                                    (let [m2 (wf/wait-for-signal)]
                                      (:k m2)))]
                        [@inner @sib]))
              peer  (future (let [m3 (wf/wait-for-signal)] (:k m3)))]
          [@outer @peer])))";
    let replayed = drive(
        &ready(caught_2),
        &json!({}),
        &script_2,
        Keeps::None,
        Crash::Never,
    );
    assert_eq!(replayed.ended, Ended::Value(json!([["GONE", 2], 2])));
    check_cross_branch_deferred(caught_2, &script_2);

    let unread_2 = "(defn run [data]
      (let [f (future (store/get-order {:id 0}))]
        (let [outer (future
                      (let [inner (future
                                    (let [m1 (wf/wait-for-signal)]
                                      (if (:read m1) @f \"skipped\")))
                            sib   (future
                                    (let [m2 (wf/wait-for-signal)]
                                      (:k m2)))]
                        [@inner @sib]))
              peer  (future (let [m3 (wf/wait-for-signal)] (:k m3)))]
          [@outer @peer])))";
    let replayed = drive(
        &ready(unread_2),
        &json!({}),
        &script_2,
        Keeps::None,
        Crash::Never,
    );
    assert!(
        matches!(&replayed.ended, Ended::Error(err) if err["code"] == "GONE"),
        "{:?}",
        replayed.ended
    );
    check_cross_branch_deferred(unread_2, &script_2);
}

#[test]
fn same_branch_deferred_error_step_wrap_resumes_and_matches_replay() {
    let programs = [
        // Bare `try` on the same branch as `(let [f (future ...)] ...)`.
        "(defn run [data]
          (let [f (future (store/get-order {:id 0}))]
            (let [res (try
                        (fn [] (do @f ^{:id \"body-sig\"} (wf/wait-for-signal) 42))
                        (fn [e] (let [_ ^{:id \"handler-sig\"} (wf/wait-for-signal)] (:code e))))]
              res)))",
        // Step-wrapped `try` (`^{:id "step-wrap"}`) on the same branch as `f` via `loop`.
        "(defn run [data]
          (let [f (future (store/get-order {:id 0}))]
            (let [res ^{:id \"step-wrap\"}
                      (loop [i 0 out nil]
                        (if (< i 1)
                          (recur (inc i)
                                 (try
                                   (fn [] (do @f ^{:id \"body-sig\"} (wf/wait-for-signal) 42))
                                   (fn [e] (let [_ ^{:id \"handler-sig\"} (wf/wait-for-signal)] (:code e)))))
                          out))]
              res)))",
        // Step-wrapped `try` (`^{:id "step-wrap"}`) on a child `future` reading `f`.
        "(defn run [data]
          (let [f (future (store/get-order {:id 0}))]
            (let [res ^{:id \"step-wrap\"}
                      (future
                        (try
                          (fn [] (do @f ^{:id \"body-sig\"} (wf/wait-for-signal) 42))
                          (fn [e] (let [_ ^{:id \"handler-sig\"} (wf/wait-for-signal)] (:code e)))))]
              @res)))",
    ];
    type Scenario<'a> = (&'a str, Vec<(&'a str, Answer)>, Value);
    let scenarios: Vec<Scenario<'_>> = vec![
        (
            "f suspends then succeeds; try body suspends",
            vec![
                ("store/get-order", Answer::NotYet(json!("later"))),
                ("store/get-order", Answer::Value(json!({"total": 10}))),
                ("runtara.core/wait-for-signal", Answer::NotYet(json!("sig"))),
                ("runtara.core/wait-for-signal", Answer::Value(json!({}))),
            ],
            json!(42),
        ),
        (
            "f suspends then fails; try catches and handler suspends",
            vec![
                ("store/get-order", Answer::NotYet(json!("later"))),
                ("store/get-order", Answer::Error(json!({"code": "GONE"}))),
                ("runtara.core/wait-for-signal", Answer::NotYet(json!("sig"))),
                ("runtara.core/wait-for-signal", Answer::Value(json!({}))),
            ],
            json!("GONE"),
        ),
        (
            "f fails immediately; try catches and handler suspends",
            vec![
                ("store/get-order", Answer::Error(json!({"code": "GONE"}))),
                ("runtara.core/wait-for-signal", Answer::NotYet(json!("sig"))),
                ("runtara.core/wait-for-signal", Answer::Value(json!({}))),
            ],
            json!("GONE"),
        ),
    ];

    for program in programs {
        for (label, script, expected) in &scenarios {
            for waves in [false, true] {
                let compiled = if waves {
                    ready_in_waves(program)
                } else {
                    ready(program)
                };
                let replayed = drive(&compiled, &json!({}), script, Keeps::None, Crash::Never);
                assert_eq!(
                    replayed.ended,
                    Ended::Value(expected.clone()),
                    "{label} waves={waves}"
                );
                for (way, keeps, crash) in [
                    ("Keeps::Every", Keeps::Every, Crash::Never),
                    ("Keeps::OneIn(2)", Keeps::OneIn(2), Crash::Never),
                    (
                        "Keeps::Every + Crash::EveryRun(1)",
                        Keeps::Every,
                        Crash::EveryRun(1),
                    ),
                    (
                        "Keeps::OneIn(2) + Crash::EveryRun(1)",
                        Keeps::OneIn(2),
                        Crash::EveryRun(1),
                    ),
                ] {
                    let driven = drive(&compiled, &json!({}), script, keeps, crash);
                    assert_eq!(driven.ended, replayed.ended, "{label} waves={waves} {way}");
                    assert_eq!(driven.calls, replayed.calls, "{label} waves={waves} {way}");
                }
            }
        }
    }
}

/// A program whose capture, taken inside step `sum`, the store keeps after the step has
/// ended, while it drops what was recorded inside the step.
const STALE: &str = "(defn run [data]
  (let [total ^{:id \"sum\"} (loop [n 0 acc 0]
                               (if (< n 2)
                                 (recur (inc n) (+ acc (:k (wf/wait-for-signal))))
                                 acc))
        after (wf/wait-for-signal)]
    [total (:k after)]))";

#[test]
fn a_capture_inside_a_step_that_has_ended_is_not_resumed_from() {
    let Ready {
        compiled,
        engine,
        module,
    } = ready(STALE);
    let mut host = Host::default();
    for (effect, answer) in suspending(
        "runtara.core/wait-for-signal",
        [json!({"k": 1}), json!({"k": 2}), json!({"k": 30})],
    ) {
        host.script(effect, answer);
    }
    let input = json!({"data": {}, "variables": {}, "run": {}});
    // Suspended inside `sum` on its first pass, then on its second: the capture is taken
    // there.
    for _ in 0..2 {
        let (ended, after) = run(&engine, &module, &compiled.description, host, &input);
        assert!(matches!(ended, Ended::Suspended(_)), "{ended:?}");
        host = after;
    }
    let inside = host.store.get(CAPTURE).cloned().unwrap();
    // `sum` ends and the program suspends after it; the store keeps the capture before.
    let (ended, mut host) = run(&engine, &module, &compiled.description, host, &input);
    assert!(matches!(ended, Ended::Suspended(_)), "{ended:?}");
    assert!(
        host.store.contains_key(b"sum".as_slice()),
        "the step has ended"
    );
    host.store.insert(CAPTURE.to_vec(), inside);
    // And drops what was recorded inside `sum`, which its own record stands for now.
    for prefix in runtara_durable_keys::inside("sum") {
        host.store
            .retain(|key, _| !prefix.contains(std::str::from_utf8(key).unwrap()));
    }
    let calls = host.calls.len();
    let (ended, host) = run(&engine, &module, &compiled.description, host, &input);
    // Restored inside `sum`, the run would ask for its signals again, which nobody sends:
    // it replays from the start instead, `sum` from its record.
    assert_eq!(ended, Ended::Value(json!([3, 30])));
    assert_eq!(host.calls.len(), calls + 1);
}

/// Two branches: `left` waits for two signals, and `right` for an order that is a long time
/// coming.
const STALE_BRANCH: &str = "(defn run [data]
  (let [left  (future (loop [n 0 acc 0]
                        (if (< n 2) (recur (inc n) (+ acc (:k (wf/wait-for-signal)))) acc)))
        right (future (:total (store/get-order {:id 1})))]
    [@left @right]))";

#[test]
fn a_branch_that_waits_inside_a_step_that_has_ended_runs_again() {
    let Ready {
        compiled,
        engine,
        module,
    } = ready(STALE_BRANCH);
    let mut host = Host::default();
    for (effect, answer) in suspending(
        "runtara.core/wait-for-signal",
        [json!({"k": 1}), json!({"k": 2})],
    ) {
        host.script(effect, answer);
    }
    for _ in 0..4 {
        host.script("store/get-order", Answer::NotYet(json!("later")));
    }
    host.script("store/get-order", Answer::Value(json!({"total": 7})));
    let input = json!({"data": {}, "variables": {}, "run": {}});
    let run_once = |host: Host| run(&engine, &module, &compiled.description, host, &input);
    // Both wait; then `left` waits for its second signal: the capture is taken with it
    // waiting there, inside its step.
    for _ in 0..2 {
        let (ended, after) = run_once(host);
        assert!(matches!(ended, Ended::Suspended(_)), "{ended:?}");
        host = after;
    }
    let inside = host.store.get(CAPTURE).cloned().unwrap();
    // `left` ends, and the form suspends for `right`; the store keeps the capture before.
    let (ended, mut after) = run_once(host);
    assert!(matches!(ended, Ended::Suspended(_)), "{ended:?}");
    assert!(
        after.store.contains_key(b"left".as_slice()),
        "the branch's step has ended"
    );
    after.store.insert(CAPTURE.to_vec(), inside);
    // And drops what was recorded inside `left`, which its own record stands for now.
    for prefix in runtara_durable_keys::inside("left") {
        after
            .store
            .retain(|key, _| !prefix.contains(std::str::from_utf8(key).unwrap()));
    }
    let signals = |host: &Host| {
        host.calls
            .iter()
            .filter(|c| c.effect == "runtara.core/wait-for-signal")
            .count()
    };
    let asked = signals(&after);
    // `left` is not gone down into, as the plug marks it to run again: from its start, where
    // its step's record stands for it, and no signal is asked for again; `right` goes on
    // from where it waits.
    let (ended, after) = run_once(after);
    assert!(matches!(ended, Ended::Suspended(_)), "{ended:?}");
    let (ended, after) = run_once(after);
    assert_eq!(ended, Ended::Value(json!([3, 7])));
    assert_eq!(signals(&after), asked);
}

#[test]
fn a_capture_of_another_build_is_not_resumed_from() {
    let before = ready(
        "(defn run [data]
           (let [a (wf/wait-for-signal) b (wf/wait-for-signal)] [(:k a) (:k b)]))",
    );
    let after = ready(
        "(defn run [data]
           (let [a (wf/wait-for-signal) b (wf/wait-for-signal)] [(:k b) (:k a) :new]))",
    );
    assert_ne!(
        before.compiled.description.build,
        after.compiled.description.build
    );
    let mut host = Host::default();
    for (effect, answer) in suspending(
        "runtara.core/wait-for-signal",
        [json!({"k": 1}), json!({"k": 2})],
    ) {
        host.script(effect, answer);
    }
    let input = json!({"data": {}, "variables": {}, "run": {}});
    for _ in 0..2 {
        let (ended, after) = run(
            &before.engine,
            &before.module,
            &before.compiled.description,
            host,
            &input,
        );
        assert!(matches!(ended, Ended::Suspended(_)), "{ended:?}");
        host = after;
    }
    assert!(host.store.contains_key(CAPTURE));
    // The new version replays the old one's records from the start, and goes on.
    let (ended, host) = run(
        &after.engine,
        &after.module,
        &after.compiled.description,
        host,
        &input,
    );
    assert_eq!(ended, Ended::Value(json!([2, 1, "new"])));
    assert_eq!(host.calls.len(), 2, "no signal was asked for twice");
}

/// A program that suspends three times, compiled once.
fn three_signals() -> &'static Ready {
    static READY: std::sync::OnceLock<Ready> = std::sync::OnceLock::new();
    READY.get_or_init(|| {
        ready(
            "(defn run [data]
               (loop [n 0 acc []]
                 (if (< n 3)
                   (recur (inc n) (conj acc (:k (wf/wait-for-signal))))
                   acc)))",
        )
    })
}

/// [`three_signals`] and the store after its second suspension.
fn suspended_twice() -> (&'static Ready, Host) {
    let ready = three_signals();
    let Ready {
        compiled,
        engine,
        module,
    } = ready;
    let mut host = Host::default();
    for (effect, answer) in suspending(
        "runtara.core/wait-for-signal",
        [json!({"k": "a"}), json!({"k": "b"}), json!({"k": "c"})],
    ) {
        host.script(effect, answer);
    }
    let input = json!({"data": {}, "variables": {}, "run": {}});
    for _ in 0..2 {
        let (ended, after) = run(engine, module, &compiled.description, host, &input);
        assert!(matches!(ended, Ended::Suspended(_)), "{ended:?}");
        host = after;
    }
    (ready, host)
}

/// Run what [`suspended_twice`] left to its end.
fn finish(ready: &Ready, mut host: Host) -> Ended {
    let Ready {
        compiled,
        engine,
        module,
    } = ready;
    let input = json!({"data": {}, "variables": {}, "run": {}});
    for _ in 0..4 {
        let (ended, after) = run(engine, module, &compiled.description, host, &input);
        if !matches!(ended, Ended::Suspended(_)) {
            return ended;
        }
        host = after;
    }
    panic!("the program does not end");
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, failure_persistence: None, ..ProptestConfig::default() })]

    /// Whatever bytes are kept under `_c`, the run ends as a replay does: a capture that
    /// cannot be read is not resumed from.
    #[test]
    fn a_capture_that_cannot_be_read_is_replayed(bytes in prop::collection::vec(any::<u8>(), 0..64)) {
        let (compiled, mut host) = suspended_twice();
        host.store.insert(CAPTURE.to_vec(), bytes);
        prop_assert_eq!(finish(compiled, host), Ended::Value(json!(["a", "b", "c"])));
    }

    /// A capture cut short, or with its JSON mangled, is not resumed from either.
    #[test]
    fn a_damaged_capture_is_replayed(cut in 0usize..400, flip in 0usize..400, to in any::<u8>()) {
        let (compiled, mut host) = suspended_twice();
        let mut kept = host.store.get(CAPTURE).cloned().unwrap();
        let header = 4 + "capture".len();
        // Damage the JSON, not the envelope: a byte of it changed, then the rest cut off.
        let at = header + flip % (kept.len() - header);
        let changed = kept[at] != to;
        kept[at] = to;
        kept.truncate(header + cut.min(kept.len() - header));
        host.store.insert(CAPTURE.to_vec(), kept);
        let ended = finish(compiled, host);
        // A change that leaves the JSON a capture of this build at a site of the program
        // can only change a value it holds, a number in it: the run then ends otherwise, or
        // aborts where the program takes other than it holds. It never ends in a trap.
        if !changed {
            prop_assert_eq!(ended, Ended::Value(json!(["a", "b", "c"])));
        }
    }
}

#[derive(Debug, Clone)]
enum FuzzExpr {
    Int(i64),
    Signal,
    Echo(i64),
    Order(i64),
    Add(Box<FuzzExpr>, Box<FuzzExpr>),
    Let(Box<FuzzExpr>, Box<FuzzExpr>, Box<FuzzExpr>),
    Loop(i64, Box<FuzzExpr>),
    Mapv(Box<FuzzExpr>),
    Try(Box<FuzzExpr>, Box<FuzzExpr>),
    If(Box<FuzzExpr>, Box<FuzzExpr>, Box<FuzzExpr>),
    FailBig(Box<FuzzExpr>),
    FuturePair(Box<FuzzBranch>, Box<FuzzBranch>),
    Pmap(Option<u32>, Box<FuzzBranch>),
    NestedFutureLoop(i64, Box<FuzzBranch>, Box<FuzzBranch>, Box<FuzzBranch>),
    CrossBranchTry(Box<FuzzBranch>, Box<FuzzBranch>, Box<FuzzBranch>),
}

impl FuzzExpr {
    fn is_effectful(&self) -> bool {
        match self {
            Self::Int(_) => false,
            Self::Signal
            | Self::Echo(_)
            | Self::Order(_)
            | Self::FuturePair(_, _)
            | Self::NestedFutureLoop(_, _, _, _)
            | Self::CrossBranchTry(_, _, _) => true,
            Self::Pmap(_, body) => body.is_effectful(),
            Self::Loop(_, body) | Self::Mapv(body) => body.is_effectful(),
            Self::Add(a, b) | Self::Try(a, b) => a.is_effectful() || b.is_effectful(),
            Self::Let(a, b, c) | Self::If(a, b, c) => {
                a.is_effectful() || b.is_effectful() || c.is_effectful()
            }
            Self::FailBig(inner) => inner.is_effectful(),
        }
    }

    fn render(&self, step_seq: &mut usize, fut_seq: &mut usize) -> String {
        let mut next_step = || {
            *step_seq += 1;
            format!("\"s{}\"", *step_seq)
        };
        match self {
            Self::Int(n) => n.to_string(),
            Self::Signal => format!("(:k ^{{:id {}}} (wf/wait-for-signal))", next_step()),
            Self::Echo(n) => format!("(:n (:echo ^{{:id {}}} (echo/e {{:n {n}}})))", next_step()),
            Self::Order(n) => format!(
                "(:total ^{{:id {}}} (store/get-order {{:id {n}}}))",
                next_step()
            ),
            Self::Add(a, b) => {
                let ra = a.render(step_seq, fut_seq);
                let rb = b.render(step_seq, fut_seq);
                format!("(+ {ra} {rb})")
            }
            Self::Let(a, b, c) => {
                let ra = a.render(step_seq, fut_seq);
                let rb = b.render(step_seq, fut_seq);
                let rc = c.render(step_seq, fut_seq);
                format!("(let [a {ra} b {rb}] (+ a b {rc}))")
            }
            Self::Loop(m, body) => {
                let meta = if body.is_effectful() {
                    format!("^{{:id {}}} ", next_step())
                } else {
                    String::new()
                };
                let rb = body.render(step_seq, fut_seq);
                format!(
                    "{meta}(loop [i 0 acc 0] (if (< i {m}) (recur (inc i) (+ acc i {rb})) acc))"
                )
            }
            Self::Mapv(body) => {
                let meta = if body.is_effectful() {
                    format!("^{{:id {}}} ", next_step())
                } else {
                    String::new()
                };
                let rb = body.render(step_seq, fut_seq);
                format!("(reduce + 0 {meta}(mapv (fn [x] (+ x {rb})) [1 2]))")
            }
            Self::Try(a, b) => {
                let ra = a.render(step_seq, fut_seq);
                let rb = b.render(step_seq, fut_seq);
                format!("(try (fn [] {ra}) (fn [e] {rb}))")
            }
            Self::If(c, a, b) => {
                let rc = c.render(step_seq, fut_seq);
                let ra = a.render(step_seq, fut_seq);
                let rb = b.render(step_seq, fut_seq);
                format!("(if (odd? {rc}) {ra} {rb})")
            }
            Self::FailBig(inner) => {
                let ri = inner.render(step_seq, fut_seq);
                format!("(let [v {ri}] (if (> v 12) (fail {{:code \"BIG\"}}) v))")
            }
            Self::FuturePair(a, b) => render_future_pair(a, b, step_seq, fut_seq),
            Self::Pmap(limit, b) => render_pmap(*limit, b, step_seq, fut_seq),
            Self::NestedFutureLoop(m, a, b, c) => {
                render_nested_future_loop(*m, a, b, c, step_seq, fut_seq)
            }
            Self::CrossBranchTry(f_val, b1, b2) => {
                render_cross_branch_try(f_val, b1, b2, step_seq, fut_seq)
            }
        }
    }
}

/// The body of a parallel branch: its one effect, `mail/send`, answers the same whichever
/// branch calls it first, so that the branches' order cannot change what the program gives.
#[derive(Debug, Clone)]
enum FuzzBranch {
    Int(i64),
    Mail(i64),
    Let(Box<FuzzBranch>, Box<FuzzBranch>),
    Loop(i64, Box<FuzzBranch>),
    Try(Box<FuzzBranch>, Box<FuzzBranch>),
    Pmap(Option<u32>, Box<FuzzBranch>),
    FuturePair(Box<FuzzBranch>, Box<FuzzBranch>),
    NestedFutureLoop(i64, Box<FuzzBranch>, Box<FuzzBranch>, Box<FuzzBranch>),
    CrossBranchTry(Box<FuzzBranch>, Box<FuzzBranch>, Box<FuzzBranch>),
}

impl FuzzBranch {
    fn is_effectful(&self) -> bool {
        match self {
            Self::Int(_) => false,
            Self::Mail(_)
            | Self::FuturePair(_, _)
            | Self::NestedFutureLoop(_, _, _, _)
            | Self::CrossBranchTry(_, _, _) => true,
            Self::Pmap(_, body) | Self::Loop(_, body) => body.is_effectful(),
            Self::Let(a, b) | Self::Try(a, b) => a.is_effectful() || b.is_effectful(),
        }
    }

    fn is_step_expr(&self) -> bool {
        match self {
            Self::Loop(_, body) => body.is_effectful(),
            Self::Try(body, _) => body.is_step_expr(),
            _ => false,
        }
    }

    fn contains_parallel(&self) -> bool {
        match self {
            Self::Int(_) | Self::Mail(_) => false,
            Self::FuturePair(_, _)
            | Self::NestedFutureLoop(_, _, _, _)
            | Self::CrossBranchTry(_, _, _) => true,
            Self::Let(a, b) | Self::Try(a, b) => a.contains_parallel() || b.contains_parallel(),
            Self::Loop(_, body) | Self::Pmap(_, body) => body.contains_parallel(),
        }
    }

    fn render(&self, step_seq: &mut usize, fut_seq: &mut usize) -> String {
        let mut next_step = || {
            *step_seq += 1;
            format!("\"s{}\"", *step_seq)
        };
        match self {
            Self::Int(n) => n.to_string(),
            Self::Mail(n) => format!("(:id ^{{:id {}}} (mail/send {{:n {n}}}))", next_step()),
            Self::Let(a, b) => {
                let ra = a.render(step_seq, fut_seq);
                let rb = b.render(step_seq, fut_seq);
                format!("(let [a {ra}] (+ a {rb}))")
            }
            Self::Loop(m, body) => {
                let meta = if body.is_effectful() {
                    format!("^{{:id {}}} ", next_step())
                } else {
                    String::new()
                };
                let rb = body.render(step_seq, fut_seq);
                format!(
                    "{meta}(loop [i 0 acc 0] (if (< i {m}) (recur (inc i) (+ acc i {rb})) acc))"
                )
            }
            Self::Try(a, b) => {
                let ra = a.render(step_seq, fut_seq);
                let rb = b.render(step_seq, fut_seq);
                // If `a` is an ungrouped step (`Loop`) and the handler `b` spawns a `future`
                // directly under `(future (try ...))`, `lower.rs` would otherwise elide the
                // branch's own group, yielding two `Entry::Branch` entries in a row without an
                // intervening group. Binding `t` ensures the enclosing `future` keeps a group.
                let body = if a.is_step_expr() && b.contains_parallel() {
                    format!("(let [t {ra}] t)")
                } else {
                    ra
                };
                format!("(try (fn [] {body}) (fn [e] {rb}))")
            }
            Self::Pmap(limit, b) => render_pmap(*limit, b, step_seq, fut_seq),
            Self::FuturePair(a, b) => render_future_pair(a, b, step_seq, fut_seq),
            Self::NestedFutureLoop(m, a, b, c) => {
                render_nested_future_loop(*m, a, b, c, step_seq, fut_seq)
            }
            Self::CrossBranchTry(f_val, b1, b2) => {
                render_cross_branch_try(f_val, b1, b2, step_seq, fut_seq)
            }
        }
    }
}

fn next_fut(fut_seq: &mut usize) -> String {
    *fut_seq += 1;
    format!("f{}", *fut_seq)
}

fn render_future_pair(
    a: &FuzzBranch,
    b: &FuzzBranch,
    step_seq: &mut usize,
    fut_seq: &mut usize,
) -> String {
    let f1 = next_fut(fut_seq);
    let f2 = next_fut(fut_seq);
    let ra = a.render(step_seq, fut_seq);
    let rb = b.render(step_seq, fut_seq);
    format!("(let [{f1} (future {ra}) {f2} (future {rb})] (+ @{f1} @{f2}))")
}

fn render_pmap(
    limit: Option<u32>,
    b: &FuzzBranch,
    step_seq: &mut usize,
    fut_seq: &mut usize,
) -> String {
    let meta = if b.is_effectful() {
        *step_seq += 1;
        let id = format!("\"s{}\"", *step_seq);
        match limit {
            Some(lim) => format!("^{{:id {id} :parallelism {lim}}} "),
            None => format!("^{{:id {id}}} "),
        }
    } else {
        String::new()
    };
    let rb = b.render(step_seq, fut_seq);
    match limit {
        Some(_) if b.is_effectful() => {
            format!("(reduce + 0 {meta}(pmap (fn [x] (+ x {rb})) [1 2 3 4]))")
        }
        _ => format!("(reduce + 0 {meta}(pmap (fn [x] (+ x {rb})) [1 2]))"),
    }
}

fn render_nested_future_loop(
    m: i64,
    a: &FuzzBranch,
    b: &FuzzBranch,
    c: &FuzzBranch,
    step_seq: &mut usize,
    fut_seq: &mut usize,
) -> String {
    *step_seq += 1;
    let lp_id = format!("\"s{}\"", *step_seq);
    let f1 = next_fut(fut_seq);
    let f2 = next_fut(fut_seq);
    let g1 = next_fut(fut_seq);
    let g2 = next_fut(fut_seq);
    let ra = a.render(step_seq, fut_seq);
    let rb = b.render(step_seq, fut_seq);
    let rc = c.render(step_seq, fut_seq);
    format!(
        "(let [{f1} (future ^{{:id {lp_id}}} (loop [i 0 acc 0] (if (< i {m}) (let [{g1} (future {ra}) {g2} (future {rb})] (recur (inc i) (+ acc @{g1} @{g2}))) acc))) {f2} (future {rc})] (+ @{f1} @{f2}))"
    )
}

fn render_cross_branch_try(
    f_val: &FuzzBranch,
    b1: &FuzzBranch,
    b2: &FuzzBranch,
    step_seq: &mut usize,
    fut_seq: &mut usize,
) -> String {
    let f = next_fut(fut_seq);
    let s1 = next_fut(fut_seq);
    let s2 = next_fut(fut_seq);
    let rf = f_val.render(step_seq, fut_seq);
    let r1 = b1.render(step_seq, fut_seq);
    let r2 = b2.render(step_seq, fut_seq);
    format!(
        "(let [{f} (future (let [v {rf}] (if (>= v 0) (fail {{:code \"BIG\"}}) v)))] (let [{s1} (future (let [x {r1}] (try (fn [] (+ x @{f})) (fn [e] 1)))) {s2} (future {r2})] (+ @{s1} @{s2})))"
    )
}

/// A program the fuzz below writes: effects that suspend and effects that do not, inside
/// lets, loops, mapping forms, handlers, branches and failures, nested.
fn program() -> impl Strategy<Value = String> {
    let leaf = prop_oneof![
        (0i64..9).prop_map(FuzzExpr::Int),
        Just(FuzzExpr::Signal),
        (0i64..9).prop_map(FuzzExpr::Echo),
        (0i64..9).prop_map(FuzzExpr::Order),
    ];
    leaf.prop_recursive(4, 24, 3, |inner| {
        prop_oneof![
            (inner.clone(), inner.clone())
                .prop_map(|(a, b)| FuzzExpr::Add(Box::new(a), Box::new(b))),
            (inner.clone(), inner.clone(), inner.clone()).prop_map(|(a, b, c)| FuzzExpr::Let(
                Box::new(a),
                Box::new(b),
                Box::new(c)
            )),
            (0i64..3, inner.clone()).prop_map(|(m, e)| FuzzExpr::Loop(m, Box::new(e))),
            inner.clone().prop_map(|e| FuzzExpr::Mapv(Box::new(e))),
            (inner.clone(), inner.clone())
                .prop_map(|(a, b)| FuzzExpr::Try(Box::new(a), Box::new(b))),
            (inner.clone(), inner.clone(), inner.clone()).prop_map(|(c, a, b)| FuzzExpr::If(
                Box::new(c),
                Box::new(a),
                Box::new(b)
            )),
            inner.prop_map(|e| FuzzExpr::FailBig(Box::new(e))),
            (branch(), branch()).prop_map(|(a, b)| FuzzExpr::FuturePair(Box::new(a), Box::new(b))),
            branch().prop_map(|b| FuzzExpr::Pmap(None, Box::new(b))),
            branch().prop_map(|b| FuzzExpr::Pmap(Some(2), Box::new(b))),
            (1i64..3, branch(), branch(), branch()).prop_map(|(m, a, b, c)| {
                FuzzExpr::NestedFutureLoop(m, Box::new(a), Box::new(b), Box::new(c))
            }),
            (branch(), branch(), branch()).prop_map(|(f_val, b1, b2)| {
                FuzzExpr::CrossBranchTry(Box::new(f_val), Box::new(b1), Box::new(b2))
            }),
        ]
    })
    .prop_map(|expr| {
        let mut step_seq = 0;
        let mut fut_seq = 0;
        expr.render(&mut step_seq, &mut fut_seq)
    })
}

fn branch() -> impl Strategy<Value = FuzzBranch> {
    let leaf = prop_oneof![
        (0i64..9).prop_map(FuzzBranch::Int),
        (0i64..9).prop_map(FuzzBranch::Mail),
    ];
    leaf.prop_recursive(2, 8, 2, |inner| {
        prop_oneof![
            (inner.clone(), inner.clone())
                .prop_map(|(a, b)| FuzzBranch::Let(Box::new(a), Box::new(b))),
            (0i64..3, inner.clone()).prop_map(|(m, e)| FuzzBranch::Loop(m, Box::new(e))),
            (inner.clone(), inner.clone())
                .prop_map(|(a, b)| FuzzBranch::Try(Box::new(a), Box::new(b))),
            inner
                .clone()
                .prop_map(|e| FuzzBranch::Pmap(None, Box::new(e))),
            inner
                .clone()
                .prop_map(|e| FuzzBranch::Pmap(Some(2), Box::new(e))),
            (inner.clone(), inner.clone())
                .prop_map(|(a, b)| FuzzBranch::FuturePair(Box::new(a), Box::new(b))),
            (1i64..3, inner.clone(), inner.clone(), inner.clone()).prop_map(|(m, a, b, c)| {
                FuzzBranch::NestedFutureLoop(m, Box::new(a), Box::new(b), Box::new(c))
            }),
            (inner.clone(), inner.clone(), inner).prop_map(|(f_val, b1, b2)| {
                FuzzBranch::CrossBranchTry(Box::new(f_val), Box::new(b1), Box::new(b2))
            }),
        ]
    })
}

/// What the effects answer, in the order they are called: a signal or an order may come
/// after a "not yet", and an order may fail.
fn script() -> impl Strategy<Value = Vec<(&'static str, Answer)>> {
    let signal = (any::<bool>(), 0i64..5).prop_map(|(wait, k)| {
        let mut answers = Vec::new();
        if wait {
            answers.push((
                "runtara.core/wait-for-signal",
                Answer::NotYet(json!("later")),
            ));
        }
        answers.push((
            "runtara.core/wait-for-signal",
            Answer::Value(json!({"k": k})),
        ));
        answers
    });
    let order = (0u8..4, 0i64..5).prop_map(|(how, total)| {
        let mut answers = Vec::new();
        if how == 0 {
            answers.push(("store/get-order", Answer::NotYet(json!("later"))));
        }
        answers.push((
            "store/get-order",
            if how == 3 {
                Answer::Error(json!({"code": "GONE"}))
            } else {
                Answer::Value(json!({"total": total}))
            },
        ));
        answers
    });
    let mail = any::<bool>().prop_map(|wait| {
        let mut answers = Vec::new();
        if wait {
            answers.push(("mail/send", Answer::NotYet(json!("later"))));
        }
        answers.push(("mail/send", Answer::Value(json!({"id": 3}))));
        answers
    });
    (
        prop::collection::vec(signal, 40),
        prop::collection::vec(order, 40),
        prop::collection::vec(mail, 120),
    )
        .prop_map(|(signals, orders, mails)| {
            signals
                .into_iter()
                .chain(orders)
                .chain(mails)
                .flatten()
                .collect()
        })
}

#[test]
fn discarded_sequential_each_restores_and_unwinds_like_replay() {
    let program = "(defn run [data]
      (let [caught (try
                     (fn []
                       (let [_ (mapv (fn [id] (store/get-order {:id id})) (:ids data))]
                         :ok))
                     (fn [e]
                       (let [_ (wf/wait-for-signal)]
                         (:code e))))]
        caught))";
    let compiled = ready(program);
    for (label, ids, script, expected) in [
        ("empty collection", json!([]), vec![], json!("ok")),
        (
            "suspend mid-way and succeed",
            json!([1, 2, 3]),
            vec![
                ("store/get-order", Answer::Value(json!({"ok": 1}))),
                ("store/get-order", Answer::NotYet(json!("later"))),
                ("store/get-order", Answer::Value(json!({"ok": 2}))),
                ("store/get-order", Answer::NotYet(json!("later2"))),
                ("store/get-order", Answer::Value(json!({"ok": 3}))),
            ],
            json!("ok"),
        ),
        (
            "suspend then fail inside try and suspend in handler",
            json!([1, 2, 3]),
            vec![
                ("store/get-order", Answer::Value(json!({"ok": 1}))),
                ("store/get-order", Answer::NotYet(json!("later"))),
                ("store/get-order", Answer::Error(json!({"code": "BOOM"}))),
                ("runtara.core/wait-for-signal", Answer::NotYet(json!("sig"))),
                ("runtara.core/wait-for-signal", Answer::Value(json!({}))),
            ],
            json!("BOOM"),
        ),
    ] {
        let data = json!({"ids": ids});
        let replayed = drive(&compiled, &data, &script, Keeps::None, Crash::Never);
        assert_eq!(replayed.ended, Ended::Value(expected), "{label}");
        for (keeps, crash) in [
            (Keeps::Every, Crash::Never),
            (Keeps::OneIn(2), Crash::Never),
            (Keeps::Every, Crash::EveryRun(1)),
        ] {
            let driven = drive(&compiled, &data, &script, keeps, crash);
            assert_eq!(driven.ended, replayed.ended, "{label} {keeps:?} {crash:?}");
            assert_eq!(driven.calls, replayed.calls, "{label} {keeps:?} {crash:?}");
        }
    }
}

#[test]
fn auto_narrowed_effect_fields_restore_identically_to_replay() {
    let program = "(defn run [data]
      (let [order (store/get-order {:id 1})
            _     (wf/wait-for-signal)
            res   (try
                    (fn []
                      (let [m ^{:id \"sig2\"} (wf/wait-for-signal)]
                        {:id (:id order) :total (:total order) :sig (:ok m)}))
                    (fn [e]
                      {:err (:code e) :id (:id order)}))]
        res))";
    let compiled = ready(program);
    for (label, order_val, sig2_ans, expected) in [
        (
            "map with unused huge fields",
            json!({"id": "ord-1", "total": 42, "huge": "z".repeat(2048)}),
            Answer::Value(json!({"ok": true})),
            json!({"id": "ord-1", "total": 42, "sig": true}),
        ),
        (
            "map with missing key and nil value",
            json!({"id": null}),
            Answer::Value(json!({"ok": false})),
            json!({"id": null, "total": null, "sig": false}),
        ),
        (
            "non-map return value (total get yields nil)",
            json!(12345),
            Answer::Value(json!({"ok": true})),
            json!({"id": null, "total": null, "sig": true}),
        ),
        (
            "error unwind reads auto-narrowed slot inside try handler",
            json!({"id": "ord-err", "total": 10, "huge": "ignored"}),
            Answer::Error(json!({"code": "FAIL"})),
            json!({"err": "FAIL", "id": "ord-err"}),
        ),
    ] {
        let script = vec![
            ("store/get-order", Answer::NotYet(json!("w0"))),
            ("store/get-order", Answer::Value(order_val)),
            ("runtara.core/wait-for-signal", Answer::NotYet(json!("w1"))),
            ("runtara.core/wait-for-signal", Answer::Value(json!({}))),
            ("runtara.core/wait-for-signal", Answer::NotYet(json!("w2"))),
            ("runtara.core/wait-for-signal", sig2_ans),
        ];
        let replayed = drive(&compiled, &json!({}), &script, Keeps::None, Crash::Never);
        assert_eq!(replayed.ended, Ended::Value(expected), "{label}");
        for (keeps, crash) in [
            (Keeps::Every, Crash::Never),
            (Keeps::OneIn(2), Crash::Never),
            (Keeps::Every, Crash::EveryRun(1)),
        ] {
            let driven = drive(&compiled, &json!({}), &script, keeps, crash);
            assert_eq!(driven.ended, replayed.ended, "{label} {keeps:?} {crash:?}");
            assert_eq!(driven.calls, replayed.calls, "{label} {keeps:?} {crash:?}");
        }
    }
}

#[test]
fn auto_narrowed_pure_bindings_and_nested_paths_restore_identically_to_replay() {
    let program = "(defn run [data]
      (let [order (store/get-order {:id 1})
            meta  (assoc (:raw data) :tag \"ok\")
            _     (wf/wait-for-signal)
            res   (try
                    (fn []
                      (let [m ^{:id \"sig2\"} (wf/wait-for-signal)]
                        {:cid (:id (:customer order))
                         :zip (get-in order [:customer :address :zip])
                         :tag (:tag meta)
                         :mid (get-in meta [:nested :id])
                         :sig (:ok m)}))
                    (fn [e]
                      {:err (:code e)
                       :cid (:id (:customer order))
                       :mid (get-in meta [:nested :id])}))]
        res))";
    let compiled = ready(program);
    for (label, raw_data, order_val, sig2_ans, expected) in [
        (
            "nested maps with unused blobs",
            json!({"nested": {"id": "m-1", "huge": "a".repeat(1024)}, "drop": "b".repeat(1024)}),
            json!({"customer": {"id": "c-1", "address": {"zip": "12345", "drop": "c".repeat(1024)}}}),
            Answer::Value(json!({"ok": true})),
            json!({"cid": "c-1", "zip": "12345", "tag": "ok", "mid": "m-1", "sig": true}),
        ),
        (
            "missing intermediate map yields nil at every depth",
            json!({}),
            json!({"customer": null}),
            Answer::Value(json!({"ok": false})),
            json!({"cid": null, "zip": null, "tag": "ok", "mid": null, "sig": false}),
        ),
        (
            "non-map intermediate yields nil",
            json!({"nested": 42}),
            json!({"customer": "not-a-map"}),
            Answer::Value(json!({"ok": true})),
            json!({"cid": null, "zip": null, "tag": "ok", "mid": null, "sig": true}),
        ),
        (
            "error unwind reads nested narrowed slots inside try handler",
            json!({"nested": {"id": "m-err"}}),
            json!({"customer": {"id": "c-err"}}),
            Answer::Error(json!({"code": "BOOM"})),
            json!({"err": "BOOM", "cid": "c-err", "mid": "m-err"}),
        ),
    ] {
        let data = json!({"raw": raw_data});
        let script = vec![
            ("store/get-order", Answer::NotYet(json!("w0"))),
            ("store/get-order", Answer::Value(order_val)),
            ("runtara.core/wait-for-signal", Answer::NotYet(json!("w1"))),
            ("runtara.core/wait-for-signal", Answer::Value(json!({}))),
            ("runtara.core/wait-for-signal", Answer::NotYet(json!("w2"))),
            ("runtara.core/wait-for-signal", sig2_ans),
        ];
        let replayed = drive(&compiled, &data, &script, Keeps::None, Crash::Never);
        assert_eq!(replayed.ended, Ended::Value(expected), "{label}");
        for (keeps, crash) in [
            (Keeps::Every, Crash::Never),
            (Keeps::OneIn(2), Crash::Never),
            (Keeps::Every, Crash::EveryRun(1)),
        ] {
            let driven = drive(&compiled, &data, &script, keeps, crash);
            assert_eq!(driven.ended, replayed.ended, "{label} {keeps:?} {crash:?}");
            assert_eq!(driven.calls, replayed.calls, "{label} {keeps:?} {crash:?}");
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 96, failure_persistence: None, ..ProptestConfig::default() })]

    /// Restored from every capture, from one in three, and crashing as it goes, a program
    /// ends as its replay does and calls the same effects in the same order: in any order
    /// where it has parallel forms, whose branches a crash can reorder. With `waves`, its
    /// effects can be started, and parallel branches run in waves.
    #[test]
    fn a_restored_run_ends_as_its_replay_does(
        body in program(),
        script in script(),
        waves in any::<bool>(),
    ) {
        let program = format!("(defn run [data] {body})");
        let compiled = match waves {
            true => ready_in_waves(&program),
            false => ready(&program),
        };
        let parallel = program.contains("(future") || program.contains("(pmap");
        let calls = |driven: &Driven| {
            let mut calls: Vec<String> = driven
                .calls
                .iter()
                .map(|call| format!("{} {}", call.effect, call.arguments))
                .collect();
            if parallel {
                calls.sort();
            }
            calls
        };
        let data = json!({});
        let replayed = drive(&compiled, &data, &script, Keeps::None, Crash::Never);
        prop_assert!(!matches!(replayed.ended, Ended::Aborted(_)), "{:?}", replayed.ended);
        for (keeps, crash_after) in [
            (Keeps::Every, Crash::Never),
            (Keeps::OneIn(3), Crash::Never),
            (Keeps::Every, Crash::EveryRun(1)),
        ] {
            let driven = drive(&compiled, &data, &script, keeps, crash_after);
            prop_assert_eq!(&driven.ended, &replayed.ended, "{:?} {:?}: {}", keeps, crash_after, program);
            prop_assert_eq!(calls(&driven), calls(&replayed), "{:?} {:?}: {}", keeps, crash_after, program);
        }
    }
}

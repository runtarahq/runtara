// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Gate 2 Challenger Probes for `sm.rs` / `emit_sm.rs` & Cross-Branch Edge Cases.

mod common;

use std::collections::BTreeMap;

use common::drive::{Crash, Driven, Keeps, Ready, drive, ready, ready_starting};
use common::durable_runtime_bytes;
use runtara_compiler::workflow::compile_kernel;
use runtara_lisp::EffectName;
use runtara_lisp_forms::{
    EffectCall, FailPlace, GBinding, GExpr, GPattern, IdFrom, ParallelBody, Step,
};
use runtara_test_host::{Answer, Ended, declarations_that_start};
use serde_json::{Value, json};
use wasmtime::{Engine, Module};

const HEADER: &str = "(ns probe (:require [runtara.core :as wf] [store :as store] \
                      [echo :as echo] [mail :as mail]))\n(def config {:name \"Probe\"})\n";

fn p_ready(program: &str) -> Ready {
    ready(&format!("{HEADER}{program}"))
}

fn p_ready_waves(program: &str) -> Ready {
    ready_starting(&format!("{HEADER}{program}"), true)
}

fn ready_kernel(body: &GExpr, start: bool) -> Ready {
    let declared = declarations_that_start(&["store/get-order", "mail/send", "echo/e"], &[], start);
    let compiled = compile_kernel(body, "kernel-probe", &declared, durable_runtime_bytes())
        .unwrap_or_else(|e| panic!("compile_kernel failed: {e}"));
    let engine = Engine::default();
    let module = Module::new(&engine, &compiled.module).unwrap();
    Ready {
        compiled,
        engine,
        module,
    }
}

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

fn check_ready_all_ways(
    name: &str,
    make_ready: impl Fn(bool) -> Ready,
    data: Value,
    script: &[(&str, Answer)],
    parallel: bool,
    expected: Option<Ended>,
) {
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
        if waves && !parallel {
            continue;
        }
        let compiled = make_ready(waves);
        let replayed = drive(&compiled, &data, script, Keeps::None, Crash::Never);
        assert!(
            !matches!(replayed.ended, Ended::Aborted(_)),
            "{name} (waves={waves}): aborted: {:?}",
            replayed.ended
        );
        if let Some(ref exp) = expected {
            match (exp, &replayed.ended) {
                (Ended::Error(want), Ended::Error(got)) if want.get("code").is_some() => {
                    assert_eq!(got["code"], want["code"], "{name} (waves={waves})");
                }
                _ => {
                    assert_eq!(&replayed.ended, exp, "{name} (waves={waves})");
                }
            }
        }
        let mut configs = vec![
            ("every", Keeps::Every, Crash::Never),
            ("one-in-2", Keeps::OneIn(2), Crash::Never),
            ("one-in-3", Keeps::OneIn(3), Crash::Never),
            ("every+crash1", Keeps::Every, Crash::EveryRun(1)),
            ("one-in-2+crash1", Keeps::OneIn(2), Crash::EveryRun(1)),
        ];
        if !waves {
            configs.push(("every+after-put", Keeps::Every, Crash::AfterPut));
            configs.push(("one-in-2+after-put", Keeps::OneIn(2), Crash::AfterPut));
        }
        for (way, keeps, crash) in configs {
            let driven = drive(&compiled, &data, script, keeps, crash);
            assert_eq!(
                driven.ended, replayed.ended,
                "{name} (waves={waves}, {way}): ended mismatch"
            );
            if parallel {
                assert_eq!(
                    sorted(&driven),
                    sorted(&replayed),
                    "{name} (waves={waves}, {way}): calls mismatch"
                );
            } else {
                assert_eq!(
                    driven.calls, replayed.calls,
                    "{name} (waves={waves}, {way}): calls mismatch"
                );
            }
        }
    }
}

fn check_all_ways(
    name: &str,
    program: &str,
    data: Value,
    script: &[(&str, Answer)],
    parallel: bool,
    expected: Option<Ended>,
) {
    check_ready_all_ways(
        name,
        |waves| {
            if waves {
                p_ready_waves(program)
            } else {
                p_ready(program)
            }
        },
        data,
        script,
        parallel,
        expected,
    );
}

fn step(id: &str) -> Step {
    Step {
        id: id.to_string(),
        kind: "Call".to_string(),
        effect: Some("store/get-order".to_string()),
        name: None,
        id_from: IdFrom::Name,
        span: None,
    }
}

fn eff_order(id_expr: GExpr) -> GExpr {
    GExpr::Effect(EffectCall {
        effect: EffectName::parse("store/get-order").unwrap(),
        input: Box::new(GExpr::map([("id", id_expr)])),
        options: None,
        span: None,
    })
}

#[test]
fn probe_1_empty_pmap_and_bounded_pmap_1() {
    // 1a. Empty pmap at root, in loop, in future, in try
    check_all_ways(
        "empty_pmap",
        "(defn run [data]
           (let [a ^{:id \"pm-a\"} (pmap (fn [x] ^{:id \"s-a\"} (store/get-order {:id x})) [])
                 b (loop [n 0 acc []]
                     (if (< n 2)
                       (recur (inc n) (conj acc ^{:id \"pm-b\"} (pmap (fn [x] ^{:id \"s-b\"} (store/get-order {:id x})) [])))
                       acc))
                 c (future ^{:id \"pm-c\"} (pmap (fn [x] ^{:id \"s-c\"} (store/get-order {:id x})) []))
                 d (wf/wait-for-signal)]
             [a b @c (:k d)]))",
        json!({}),
        &suspending("runtara.core/wait-for-signal", [json!({"k": 9})]),
        true,
        Some(Ended::Value(json!([[], [[], []], [], 9]))),
    );

    // 1b. Bounded pmap :parallelism 1 where every item suspends
    let script_1b = suspending(
        "store/get-order",
        [
            json!({"total": 10}),
            json!({"total": 20}),
            json!({"total": 30}),
        ],
    );
    check_all_ways(
        "pmap_parallelism_1_all_suspend",
        "(defn run [data]
           ^{:id \"pm1\" :parallelism 1}
           (pmap (fn [x] (+ x (:total (store/get-order {:id x})))) [1 2 3]))",
        json!({}),
        &script_1b,
        true,
        Some(Ended::Value(json!([11, 22, 33]))),
    );

    // 1c. Bounded pmap :parallelism 1 where item 0 succeeds, item 1 suspends twice, item 2 suspends
    let script_1c = vec![
        ("store/get-order", Answer::Value(json!({"total": 10}))),
        ("store/get-order", Answer::NotYet(json!("w1"))),
        ("store/get-order", Answer::NotYet(json!("w2"))),
        ("store/get-order", Answer::Value(json!({"total": 20}))),
        ("store/get-order", Answer::NotYet(json!("w3"))),
        ("store/get-order", Answer::Value(json!({"total": 30}))),
    ];
    check_all_ways(
        "pmap_parallelism_1_mixed_suspend",
        "(defn run [data]
           ^{:id \"pm1m\" :parallelism 1}
           (pmap (fn [x] (:total (store/get-order {:id x}))) [1 2 3]))",
        json!({}),
        &script_1c,
        true,
        Some(Ended::Value(json!([10, 20, 30]))),
    );

    // 1d. Nested pmap :parallelism 1 inside pmap :parallelism 1
    let script_1d = suspending("mail/send", (0..4).map(|i| json!({"id": i + 1})));
    check_all_ways(
        "nested_pmap_parallelism_1",
        "(defn run [data]
           ^{:id \"outer-pm\" :parallelism 1}
           (pmap (fn [x]
                   ^{:id \"inner-pm\" :parallelism 1}
                   (pmap (fn [y] (:id (mail/send {:x x :y y}))) [1 2]))
                 [10 20]))",
        json!({}),
        &script_1d,
        true,
        Some(Ended::Value(json!([[1, 2], [3, 4]]))),
    );
}

#[test]
fn probe_2_effectful_keys_default_in_future_and_loop() {
    // 2a. Effectful :keys default inside a future suspending mid-default (2 effects in default)
    let default_b = GExpr::Let {
        bindings: vec![
            GBinding {
                pattern: GPattern::Ident {
                    name: "x".to_string(),
                },
                value: GExpr::Group {
                    step: Some(step("def-s1")),
                    handler: None,
                    body: Box::new(eff_order(GExpr::Lit { value: json!(1) })),
                },
            },
            GBinding {
                pattern: GPattern::Ident {
                    name: "y".to_string(),
                },
                value: GExpr::Group {
                    step: Some(step("def-s2")),
                    handler: None,
                    body: Box::new(eff_order(GExpr::Lit { value: json!(2) })),
                },
            },
        ],
        body: Box::new(GExpr::Call {
            op: runtara_lisp::pure_expr::PureExprOp::Add,
            args: vec![
                GExpr::Call {
                    op: runtara_lisp::pure_expr::PureExprOp::Get,
                    args: vec![
                        GExpr::Local {
                            name: "x".to_string(),
                        },
                        GExpr::string("total"),
                    ],
                },
                GExpr::Call {
                    op: runtara_lisp::pure_expr::PureExprOp::Get,
                    args: vec![
                        GExpr::Local {
                            name: "y".to_string(),
                        },
                        GExpr::string("total"),
                    ],
                },
            ],
        }),
    };
    let mut defaults_2a = BTreeMap::new();
    defaults_2a.insert("b".to_string(), default_b);

    let fut_body_2a = GExpr::Group {
        step: Some(step("fut-f")),
        handler: None,
        body: Box::new(GExpr::Let {
            bindings: vec![GBinding {
                pattern: GPattern::Keys {
                    keys: vec!["a".to_string(), "b".to_string()],
                    defaults: defaults_2a,
                    as_name: None,
                },
                value: GExpr::Ref {
                    path: "data.m".to_string(),
                },
            }],
            body: Box::new(GExpr::Vector {
                items: vec![
                    GExpr::Local {
                        name: "a".to_string(),
                    },
                    GExpr::Local {
                        name: "b".to_string(),
                    },
                ],
            }),
        }),
    };
    let sib_body_2a = GExpr::Group {
        step: Some(step("fut-g")),
        handler: None,
        body: Box::new(GExpr::Effect(EffectCall {
            effect: EffectName::parse("mail/send").unwrap(),
            input: Box::new(GExpr::map([("n", GExpr::Lit { value: json!(1) })])),
            options: None,
            span: None,
        })),
    };
    let gexpr_2a = GExpr::Parallel {
        bodies: vec![
            ParallelBody {
                name: "f".to_string(),
                body: fut_body_2a,
                defer_error: true,
            },
            ParallelBody {
                name: "g".to_string(),
                body: sib_body_2a,
                defer_error: true,
            },
        ],
    };

    let mut script_2a = suspending(
        "store/get-order",
        [json!({"total": 5}), json!({"total": 7})],
    );
    script_2a.extend(suspending("mail/send", [json!({"id": 99})]));
    check_ready_all_ways(
        "keys_default_in_future_mid_suspend",
        |waves| ready_kernel(&gexpr_2a, waves),
        json!({"m": {"a": 3}}),
        &script_2a,
        true,
        Some(Ended::Value(json!({"f": [3, 12], "g": {"id": 99}}))),
    );

    // 2b. Effectful :keys default inside a tracked loop suspending mid-default on passes 0 and 2
    let mut defaults_2b = BTreeMap::new();
    defaults_2b.insert(
        "x".to_string(),
        GExpr::Call {
            op: runtara_lisp::pure_expr::PureExprOp::Get,
            args: vec![
                GExpr::Group {
                    step: Some(step("loop-def-call")),
                    handler: None,
                    body: Box::new(eff_order(GExpr::Local {
                        name: "n".to_string(),
                    })),
                },
                GExpr::string("total"),
            ],
        },
    );
    let gexpr_2b = GExpr::Group {
        step: Some(step("lp")),
        handler: None,
        body: Box::new(GExpr::Loop {
            bindings: vec![
                GBinding {
                    pattern: GPattern::Ident {
                        name: "n".to_string(),
                    },
                    value: GExpr::Lit { value: json!(0) },
                },
                GBinding {
                    pattern: GPattern::Ident {
                        name: "acc".to_string(),
                    },
                    value: GExpr::Lit { value: json!(0) },
                },
            ],
            track_path: true,
            body: Box::new(GExpr::If {
                cond: Box::new(GExpr::Call {
                    op: runtara_lisp::pure_expr::PureExprOp::Lt,
                    args: vec![
                        GExpr::Local {
                            name: "n".to_string(),
                        },
                        GExpr::Lit { value: json!(3) },
                    ],
                }),
                then_branch: Box::new(GExpr::Let {
                    bindings: vec![GBinding {
                        pattern: GPattern::Keys {
                            keys: vec!["x".to_string()],
                            defaults: defaults_2b,
                            as_name: None,
                        },
                        value: GExpr::If {
                            cond: Box::new(GExpr::Call {
                                op: runtara_lisp::pure_expr::PureExprOp::Eq,
                                args: vec![
                                    GExpr::Local {
                                        name: "n".to_string(),
                                    },
                                    GExpr::Lit { value: json!(1) },
                                ],
                            }),
                            then_branch: Box::new(GExpr::map([(
                                "x",
                                GExpr::Lit { value: json!(100) },
                            )])),
                            else_branch: Some(Box::new(GExpr::map([]))),
                        },
                    }],
                    body: Box::new(GExpr::Recur {
                        args: vec![
                            GExpr::Call {
                                op: runtara_lisp::pure_expr::PureExprOp::Inc,
                                args: vec![GExpr::Local {
                                    name: "n".to_string(),
                                }],
                            },
                            GExpr::Call {
                                op: runtara_lisp::pure_expr::PureExprOp::Add,
                                args: vec![
                                    GExpr::Local {
                                        name: "acc".to_string(),
                                    },
                                    GExpr::Local {
                                        name: "x".to_string(),
                                    },
                                ],
                            },
                        ],
                    }),
                }),
                else_branch: Some(Box::new(GExpr::Local {
                    name: "acc".to_string(),
                })),
            }),
        }),
    };

    let script_2b = suspending(
        "store/get-order",
        [json!({"total": 10}), json!({"total": 30})],
    );
    check_ready_all_ways(
        "keys_default_in_loop",
        |waves| ready_kernel(&gexpr_2b, waves),
        json!({}),
        &script_2b,
        false,
        Some(Ended::Value(json!(140))),
    );
}

#[test]
fn probe_3_deadline_and_try_unwind_across_suspensions() {
    // 3a. Deadline directly around ForkPar (via loop with timeout-ms + nested deadline in future)
    let mut script_3a = vec![
        ("runtara.core/now", Answer::Value(json!(1000))),
        ("runtara.core/now", Answer::Value(json!(1050))),
    ];
    script_3a.extend(suspending("store/get-order", [json!({"total": 1})]));
    script_3a.extend(suspending("mail/send", [json!({"id": 2})]));
    check_all_ways(
        "deadline_around_fork_par",
        "(defn run [data]
           ^{:id \"dl-loop\" :timeout-ms 1000}
           (loop [i 0 acc []]
             (if (< i 1)
               (let [f ^{:timeout-ms 200} (future ^{:id \"f1\"} (store/get-order {:x 1}))
                     g (future ^{:id \"f2\"} (mail/send {:x 2}))]
                 (recur (inc i) [(:total @f) (:id @g)]))
               acc)))",
        json!({}),
        &script_3a,
        true,
        Some(Ended::Value(json!([1, 2]))),
    );

    // 3b. Deadline around ForkEach (pmap)
    let mut script_3b = vec![("runtara.core/now", Answer::Value(json!(1000)))];
    script_3b.extend(suspending(
        "mail/send",
        [json!({"id": 7}), json!({"id": 7}), json!({"id": 7})],
    ));
    check_all_ways(
        "deadline_around_fork_each",
        "(defn run [data]
           ^{:id \"dl-pm\" :timeout-ms 1000}
           (pmap (fn [x] (:id (mail/send {:x x}))) [1 2 3]))",
        json!({}),
        &script_3b,
        true,
        Some(Ended::Value(json!([7, 7, 7]))),
    );

    // 3c. Try/Catch around Each(mapv) around Loop around Deadline
    // Suspends inside Loop, fails on pass 1 of Loop, unwinds LeaveDeadlineErr -> LoopExitErr
    // -> EachExitErr -> Catch, then handler suspends twice!
    let mut script_3c = vec![
        ("runtara.core/now", Answer::Value(json!(1000))),
        ("store/get-order", Answer::NotYet(json!("w0"))),
        ("store/get-order", Answer::Value(json!({"total": 10}))),
        ("store/get-order", Answer::NotYet(json!("w1"))),
        ("store/get-order", Answer::Error(json!({"code": "FAIL_1"}))),
    ];
    script_3c.extend(suspending(
        "runtara.core/wait-for-signal",
        [json!({"k": "h1"}), json!({"k": "h2"})],
    ));
    check_all_ways(
        "try_each_loop_deadline_unwind_across_suspensions",
        "(defn run [data]
           (try
             (fn []
               ^{:id \"outer-each\"}
               (mapv (fn [x]
                       ^{:id \"inner-lp\" :timeout-ms 500}
                       (loop [i 0 acc 0]
                         (if (< i 2)
                           (recur (inc i) (+ acc (:total (store/get-order {:x x :i i}))))
                           acc)))
                     [1 2]))
             (fn [e]
               (let [a (:k ^{:id \"sig1\"} (wf/wait-for-signal))
                     b (:k ^{:id \"sig2\"} (wf/wait-for-signal))]
                 [(:code e) a b]))))",
        json!({}),
        &script_3c,
        false,
        Some(Ended::Value(json!(["FAIL_1", "h1", "h2"]))),
    );

    // 3d. Try/Catch around ForkEach (pmap) where item 0 suspends then succeeds, item 1 suspends then fails,
    // and handler suspends! (Note: item 0 and 1 run concurrently in ordered mode, so item 0 gets w0, item 1 gets Value(1)
    // unless both suspend first and then item 0 gets Value, item 1 gets Error!)
    let mut script_3d = vec![
        ("mail/send", Answer::NotYet(json!("w0"))),
        ("mail/send", Answer::NotYet(json!("w1"))),
        ("mail/send", Answer::Value(json!({"id": 1}))),
        ("mail/send", Answer::Error(json!({"code": "PMAP_ERR"}))),
    ];
    script_3d.extend(suspending(
        "runtara.core/wait-for-signal",
        [json!({"k": 42})],
    ));
    check_all_ways(
        "try_around_pmap_fail_and_handler_suspend",
        "(defn run [data]
           (try
             (fn [] ^{:id \"pm-try\"} (pmap (fn [x] (mail/send {:x x})) [1 2]))
             (fn [e] [(:code e) (:k (wf/wait-for-signal))])))",
        json!({}),
        &script_3d,
        true,
        Some(Ended::Value(json!(["PMAP_ERR", 42]))),
    );
}

#[test]
fn probe_4_eval_pure_fail_with_fail_place_in_nested_future_loop() {
    // 4a. Fail inside EvalPure inside nested future + loop, after suspending
    let script_4a = suspending("mail/send", [json!({"id": 1}), json!({"id": 2})]);
    check_all_ways(
        "fail_in_eval_pure_nested_future_loop",
        "(defn run [data]
           (let [f (future
                     (loop [i 0 acc 0]
                       (if (< i 3)
                         (let [v (:id (mail/send {:i i}))]
                           (if (= i 1)
                             (fail {:code \"BOOM_AT_1\" :acc acc})
                             (recur (inc i) (+ acc v))))
                         acc)))]
             (try (fn [] @f) (fn [e] [(:code e) (:acc e)]))))",
        json!({}),
        &script_4a,
        true,
        Some(Ended::Value(json!(["BOOM_AT_1", 1]))),
    );

    // 4b. Check `fail_ids` order in `GPattern::Keys` vs `PureEmit::bind`!
    let mut defaults = BTreeMap::new();
    defaults.insert(
        "z".to_string(),
        GExpr::Fail {
            place: FailPlace {
                id: "fail-z".to_string(),
                id_from: IdFrom::Name,
                span: None,
            },
            args: vec![GExpr::map([("code", GExpr::string("Z"))])],
        },
    );
    defaults.insert(
        "a".to_string(),
        GExpr::Fail {
            place: FailPlace {
                id: "fail-a".to_string(),
                id_from: IdFrom::Name,
                span: None,
            },
            args: vec![GExpr::map([("code", GExpr::string("A"))])],
        },
    );
    let gexpr = GExpr::Let {
        bindings: vec![GBinding {
            pattern: GPattern::Keys {
                keys: vec!["z".to_string(), "a".to_string()],
                defaults,
                as_name: None,
            },
            value: GExpr::Ref {
                path: "data.m".to_string(),
            },
        }],
        body: Box::new(GExpr::Vector {
            items: vec![
                GExpr::Local {
                    name: "z".to_string(),
                },
                GExpr::Local {
                    name: "a".to_string(),
                },
            ],
        }),
    };
    let declared = declarations_that_start(&[], &[], false);
    let compiled = compile_kernel(&gexpr, "keys-fail", &declared, durable_runtime_bytes()).unwrap();
    let fail_names: Vec<&str> = compiled
        .description
        .fails
        .iter()
        .map(|f| f.id.as_str())
        .collect();
    // Inspect `compiled` via `sm::lower_to_branches` and `PureEmit` output!
    // Run `compiled` with `:a` present and `:z` missing, AND inspect the exact Wasm `fail_id`
    // emitted by `PureEmit` for `z`'s default vs `a`'s default!
    let prog = runtara_compiler::sm::lower_to_branches(&gexpr, Some(&declared), true).unwrap();
    let eval_fail_ids: Vec<u32> = prog.branches[0]
        .blocks
        .iter()
        .flat_map(|b| &b.ops)
        .filter_map(|op| match op {
            runtara_compiler::sm::PureOp::EvalPure { fail_ids, .. } => Some(fail_ids.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    eprintln!("probe_4b fail_names={fail_names:?}, eval_fail_ids={eval_fail_ids:?}");
    // In `compiled.module`, find the `run` or branch_0 function by counting `i32.const` before `rt_fail_report`.
    // Wait: we can ALSO check by running `PureEmit` or checking which `call` index is `rt_fail_report`
    // via `runtara-compiler::link` or by compiling `gexpr` with `compile_kernel_keeping(..., &["rt_fail_report"])`!
    let compiled_kept = runtara_compiler::workflow::compile_kernel_keeping(
        &gexpr,
        "keys-fail",
        &declared,
        durable_runtime_bytes(),
        &["rt_fail_report"],
    )
    .unwrap();
    use wasmparser::{Operator, Parser, Payload};
    let mut rt_fail_report_fn = None;
    let mut import_count = 0u32;
    let mut func_bodies = Vec::new();
    for payload in Parser::new(0).parse_all(&compiled_kept.module) {
        match payload.unwrap() {
            Payload::ImportSection(s) => {
                for _ in s {
                    import_count += 1;
                }
            }
            Payload::ExportSection(s) => {
                for exp in s {
                    let exp = exp.unwrap();
                    if exp.name == "rt_fail_report" {
                        rt_fail_report_fn = Some(exp.index);
                    }
                }
            }
            Payload::CodeSectionEntry(body) => {
                func_bodies.push(body);
            }
            _ => {}
        }
    }
    let _ = import_count;
    let rt_fail_report_idx = rt_fail_report_fn.expect("rt_fail_report exported");
    let mut emitted_fail_ids = Vec::new();
    for body in func_bodies {
        let ops: Vec<_> = body
            .get_operators_reader()
            .unwrap()
            .into_iter()
            .map(Result::unwrap)
            .collect();
        for i in 0..ops.len() {
            if let Operator::Call { function_index } = ops[i]
                && function_index == rt_fail_report_idx
            {
                // Scan backwards up to 8 instructions for the `I32Const` pushed after `Call(rt_op_fail)`.
                for j in (i.saturating_sub(8)..i).rev() {
                    if let Operator::Call { .. } = ops[j]
                        && let Some(Operator::I32Const { value: fail_id }) = ops.get(j + 1)
                    {
                        emitted_fail_ids.push(*fail_id as usize);
                        break;
                    }
                }
            }
        }
    }
    eprintln!("probe_4b emitted_fail_ids={emitted_fail_ids:?}");
    assert_eq!(emitted_fail_ids.len(), 2);
    // PureEmit emits `z`'s default first, then `a`'s default!
    // So the FIRST `rt_fail_report` call MUST pass the fail_id of `fail-z`, and the SECOND must pass `fail-a`!
    let first_reported = fail_names[emitted_fail_ids[0]];
    let second_reported = fail_names[emitted_fail_ids[1]];
    assert_eq!(
        (first_reported, second_reported),
        ("fail-z", "fail-a"),
        "fail_ids order mismatch in GPattern::Keys EvalPure! fails={fail_names:?}, emitted_ids={emitted_fail_ids:?}"
    );
}

#[test]
fn probe_4c_surface_syntax_keys_default_fail_order() {
    // Same bug via surface Runtara Lisp syntax inside a nested `future` + `loop`:
    // `lower_workflow` assigns `fail-1` to `z`'s default and `fail-2` to `a`'s default in source order,
    // `GExpr::walk` visits `defaults` in BTreeMap order (`a`, `z`) -> `tables.fails = ["fail-2", "fail-1"]`,
    // while `PureEmit::bind` emits `z` then `a` -> `rt_fail_report` emits `fail_id=0` (`fail-2`) for `z`!
    let src = format!(
        "{HEADER}(defn run [data]
           (let [f (future
                     (loop [i 0 acc []]
                       (if (< i 1)
                         (let [_ (mail/send {{:i i}})
                               {{:keys [z a] :or {{z (fail {{:code \"Z\"}})
                                                 a (fail {{:code \"A\"}})}}}} (:m data)]
                           (recur (inc i) (conj acc [z a])))
                         acc)))]
             @f))"
    );
    let declared = declarations_that_start(&["mail/send"], &[], false);
    let wf = runtara_lisp::parse_workflow(&src).unwrap();
    let gexpr = runtara_lisp_forms::lower_workflow(&wf, &declared).unwrap();
    let compiled = runtara_compiler::workflow::compile_kernel_keeping(
        &gexpr,
        &src,
        &declared,
        durable_runtime_bytes(),
        &["rt_fail_report"],
    )
    .unwrap();
    let fail_names: Vec<&str> = compiled
        .description
        .fails
        .iter()
        .map(|f| f.id.as_str())
        .collect();
    use wasmparser::{Operator, Parser, Payload};
    let mut rt_fail_report_fn = None;
    let mut func_bodies = Vec::new();
    for payload in Parser::new(0).parse_all(&compiled.module) {
        match payload.unwrap() {
            Payload::ExportSection(s) => {
                for exp in s {
                    let exp = exp.unwrap();
                    if exp.name == "rt_fail_report" {
                        rt_fail_report_fn = Some(exp.index);
                    }
                }
            }
            Payload::CodeSectionEntry(body) => func_bodies.push(body),
            _ => {}
        }
    }
    let rt_fail_report_idx = rt_fail_report_fn.expect("rt_fail_report exported");
    let mut emitted_fail_ids = Vec::new();
    for body in func_bodies {
        let ops: Vec<_> = body
            .get_operators_reader()
            .unwrap()
            .into_iter()
            .map(Result::unwrap)
            .collect();
        for i in 0..ops.len() {
            if let Operator::Call { function_index } = ops[i]
                && function_index == rt_fail_report_idx
            {
                // Scan backwards up to 8 instructions for the `I32Const` pushed after `Call(rt_op_fail)`.
                for j in (i.saturating_sub(8)..i).rev() {
                    if let Operator::Call { .. } = ops[j]
                        && let Some(Operator::I32Const { value: fail_id }) = ops.get(j + 1)
                    {
                        emitted_fail_ids.push(*fail_id as usize);
                        break;
                    }
                }
            }
        }
    }
    assert_eq!(emitted_fail_ids.len(), 2);
    // `lower_workflow` assigns `"fail-1"` to `a` and `"fail-2"` to `z` (BTreeMap order),
    // while `emit_pure` emits `z` first (`0` -> `"fail-2"`) and `a` second (`1` -> `"fail-1"`).
    assert_eq!(
        (
            fail_names[emitted_fail_ids[0]],
            fail_names[emitted_fail_ids[1]]
        ),
        ("fail-2", "fail-1"),
        "surface-syntax GPattern::Keys fail_ids order mismatch: fails={fail_names:?}, emitted={emitted_fail_ids:?}"
    );
}

#[test]
fn probe_5_deep_cross_branch_deferred_error_and_raise_unread() {
    // 5a. Child raises ancestor deferred error in `try`, THEN suspends inside `try` handler,
    // AND sibling also suspends; 2-level nested.
    let mut script_5a = vec![
        ("store/get-order", Answer::NotYet(json!("w_f"))),
        (
            "store/get-order",
            Answer::Error(json!({"code": "ROOT_ERR"})),
        ),
    ];
    script_5a.extend(suspending("mail/send", [json!({"id": 10})]));
    script_5a.extend(suspending("echo/e", [json!({"n": 20}), json!({"n": 30})]));
    script_5a.extend(suspending(
        "runtara.core/wait-for-signal",
        [json!({"k": 40})],
    ));
    check_all_ways(
        "deep_cross_branch_raise_then_suspend_in_handler",
        "(defn run [data]
           (let [f (future (store/get-order {:id 0}))]
             (let [outer (future
                           (let [inner (future
                                         (try
                                           (fn [] @f)
                                           (fn [e]
                                             (let [s (:id ^{:id \"sig-h\"} (mail/send {:n 1}))]
                                               [(:code e) s]))))
                                 sib   (future
                                         (let [a (:n ^{:id \"sig-a\"} (echo/e {:n 20}))
                                               b (:n ^{:id \"sig-b\"} (echo/e {:n 30}))]
                                           (+ a b)))]
                             [@inner @sib]))
                   peer  (future (:k ^{:id \"sig-p\"} (wf/wait-for-signal)))]
               [@outer @peer])))",
        json!({}),
        &script_5a,
        true,
        Some(Ended::Value(json!([[["ROOT_ERR", 10], 50], 40]))),
    );

    // 5b. Nested `g = (future @f)` skipped inside `inner` while `inner` suspends (`raise-unread` on `g`
    // propagates `ROOT_ERR`, and `f` itself was raised by `g`!).
    let mut script_5b = vec![
        ("store/get-order", Answer::NotYet(json!("w_f"))),
        (
            "store/get-order",
            Answer::Error(json!({"code": "ROOT_ERR"})),
        ),
    ];
    script_5b.extend(suspending(
        "runtara.core/wait-for-signal",
        [json!({"k": 1}), json!({"k": 2}), json!({"k": 3})],
    ));
    check_all_ways(
        "deep_cross_branch_nested_deferred_raise_unread",
        "(defn run [data]
           (let [f (future (store/get-order {:id 0}))]
             (let [outer (future
                           (let [inner (future
                                         (let [g (future @f)
                                               m ^{:id \"sig-in\"} (wf/wait-for-signal)]
                                           (if false @g (:k m))))
                                 sib   (future (:k ^{:id \"sig-sib\"} (wf/wait-for-signal)))]
                             [@inner @sib]))
                   peer  (future (:k ^{:id \"sig-peer\"} (wf/wait-for-signal)))]
               [@outer @peer])))",
        json!({}),
        &script_5b,
        true,
        Some(Ended::Error(json!({"code": "ROOT_ERR"}))),
    );

    // 5c. 3-level nested future where `inner` catches `@f` inside a step WITHOUT suspending,
    // `sib` suspends, `mid` has another sibling suspending, and root has `raise-unread` on `f`
    // (must NOT raise `f` because `inner` caught/raised it, even under `Crash::AfterPut`!).
    let mut script_5c = vec![
        ("store/get-order", Answer::NotYet(json!("w_f"))),
        (
            "store/get-order",
            Answer::Error(json!({"code": "ROOT_ERR"})),
        ),
    ];
    script_5c.extend(suspending("mail/send", [json!({"id": 11})]));
    script_5c.extend(suspending("echo/e", [json!({"n": 22})]));
    script_5c.extend(suspending(
        "runtara.core/wait-for-signal",
        [json!({"k": 33})],
    ));
    check_all_ways(
        "three_level_cross_branch_inner_catches_no_suspend_siblings_suspend_raise_unread",
        "(defn run [data]
           (let [f (future (store/get-order {:id 0}))]
             (let [outer (future
                           (let [mid (future
                                       (let [inner (future (try (fn [] @f) (fn [e] (:code e))))
                                             sib   (future (:id ^{:id \"sig-sib\"} (mail/send {:n 1})))]
                                         [@inner @sib]))
                                 sib2 (future (:n ^{:id \"sig-sib2\"} (echo/e {:n 22})))]
                             [@mid @sib2]))
                   peer  (future (:k ^{:id \"sig-peer\"} (wf/wait-for-signal)))]
               (if false @f [@outer @peer]))))",
        json!({}),
        &script_5c,
        true,
        Some(Ended::Value(json!([[["ROOT_ERR", 11], 22], 33]))),
    );
}

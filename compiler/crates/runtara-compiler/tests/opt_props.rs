// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Differential property tests for `opt::optimize`: optimized and unoptimized compilations of
//! randomized `GExpr` trees (pure & effectful) must produce identical results, errors, effect
//! calls, durable store keys, and durable step/site tables.

mod common;

use std::collections::BTreeMap;
use std::sync::OnceLock;

use common::durable_runtime_bytes;
use proptest::prelude::*;
use runtara_compiler::link::Runtime;
use runtara_compiler::workflow::{
    compile_kernel_carrying_with_runtime, compile_kernel_unoptimized_with_runtime,
};
use runtara_lisp::pure_expr::PureExprOp;
use runtara_lisp::{EffectDeclarations, EffectName};
use runtara_lisp_forms::{EffectCall, GBinding, GExpr, GPattern, Handler, IdFrom, Step};
use runtara_test_host::{Host, declarations, run};
use serde_json::{Value, json};
use wasmtime::{Engine, Module};

fn engine_and_rt() -> (&'static Engine, &'static Runtime<'static>) {
    static CELL: OnceLock<(Engine, Runtime<'static>)> = OnceLock::new();
    let (e, r) = CELL.get_or_init(|| {
        (
            Engine::default(),
            Runtime::parse(durable_runtime_bytes()).expect("parse durable runtime"),
        )
    });
    (e, r)
}

fn effects() -> &'static EffectDeclarations {
    static DECLS: OnceLock<EffectDeclarations> = OnceLock::new();
    DECLS.get_or_init(|| declarations(&["echo/a", "echo/b"], &[]))
}

fn lit_i64(n: i64) -> GExpr {
    GExpr::Lit {
        value: Value::Number(n.into()),
    }
}

fn lit_bool(b: bool) -> GExpr {
    GExpr::Lit {
        value: Value::Bool(b),
    }
}

fn echo_step(step_id: &str, effect: &str, arg: GExpr) -> GExpr {
    GExpr::Group {
        step: Some(Step {
            id: step_id.to_string(),
            kind: effect.to_string(),
            effect: Some(effect.to_string()),
            name: None,
            id_from: IdFrom::Name,
            span: None,
        }),
        handler: None,
        body: Box::new(GExpr::Effect(EffectCall {
            effect: EffectName::parse(effect).expect("valid effect"),
            input: Box::new(GExpr::map([("v", arg)])),
            options: None,
            span: None,
        })),
    }
}

/// Generate a random pure expression that may reference `vars`, fold scalars (including
/// near-overflow edges), or divide by zero (fallible).
fn arb_pure(vars: Vec<&'static str>) -> impl Strategy<Value = GExpr> {
    let vars_leaf = vars.clone();
    let leaf = prop_oneof![
        (-20i64..=20).prop_map(lit_i64),
        Just(lit_i64(i64::MAX)),
        Just(lit_i64(i64::MIN)),
        any::<bool>().prop_map(lit_bool),
        Just(GExpr::Lit { value: Value::Null }),
        Just(GExpr::Kw {
            name: "ok".to_string()
        }),
        Just(GExpr::Ref {
            path: "data.x".to_string()
        }),
        prop::sample::select(vars_leaf).prop_map(|v| GExpr::Local {
            name: v.to_string()
        }),
    ];

    leaf.prop_recursive(2, 16, 3, |inner| {
        prop_oneof![
            (
                prop::sample::select(vec![
                    PureExprOp::Add,
                    PureExprOp::Sub,
                    PureExprOp::Mul,
                    PureExprOp::Eq,
                    PureExprOp::Ne,
                    PureExprOp::Lt,
                    PureExprOp::Gt,
                ]),
                inner.clone(),
                inner.clone()
            )
                .prop_map(|(op, a, b)| GExpr::Call {
                    op,
                    args: vec![a, b],
                }),
            (
                prop::sample::select(vec![
                    PureExprOp::Not,
                    PureExprOp::Boolean,
                    PureExprOp::NilPred,
                    PureExprOp::Some,
                    PureExprOp::Inc,
                    PureExprOp::Dec,
                    PureExprOp::Abs,
                ]),
                inner.clone()
            )
                .prop_map(|(op, a)| GExpr::Call { op, args: vec![a] }),
            (
                inner.clone(),
                inner.clone(),
                prop::option::of(inner.clone())
            )
                .prop_map(|(c, t, e)| GExpr::If {
                    cond: Box::new(c),
                    then_branch: Box::new(t),
                    else_branch: e.map(Box::new),
                }),
            // Occasionally fallible division to verify dead-binding elimination preserves errors.
            (inner.clone(), prop::sample::select(vec![0i64, 1, 2])).prop_map(|(a, d)| {
                GExpr::Call {
                    op: PureExprOp::Div,
                    args: vec![a, lit_i64(d)],
                }
            }),
        ]
    })
}

/// Generate a rich `GExpr` program exercising constant folding, constant-condition `If` with
/// durable dead branches, shadowing, unused total/fallible `let` bindings, `:keys` and nested
/// vector destructuring (`[a {:keys [b] :or {b a}}]`), `try`, and `parallel`.
fn arb_program() -> impl Strategy<Value = GExpr> {
    (
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        arb_pure(vec!["a", "b"]),
        arb_pure(vec!["a", "b", "s1"]),
        arb_pure(vec!["a", "b", "c", "s1", "s2"]),
    )
        .prop_map(
            |(
                outer_const_cond,
                use_inner_b,
                include_dead_fallible,
                include_map_key_default,
                wrap_in_try,
                use_parallel,
                p1,
                p2,
                p3,
            )| {
                let dead_binding = if include_dead_fallible {
                    // Fallible binding whose result is unused: optimizer MUST NOT drop it.
                    GBinding {
                        pattern: GPattern::Ident {
                            name: "dead_err".to_string(),
                        },
                        value: GExpr::Call {
                            op: PureExprOp::Div,
                            args: vec![lit_i64(1), lit_i64(0)],
                        },
                    }
                } else {
                    // Pure total binding whose result is unused: optimizer may drop it.
                    GBinding {
                        pattern: GPattern::Ident {
                            name: "dead_ok".to_string(),
                        },
                        value: GExpr::Call {
                            op: PureExprOp::Get,
                            args: vec![
                                GExpr::Ref {
                                    path: "data".to_string(),
                                },
                                GExpr::Kw {
                                    name: "missing".to_string(),
                                },
                                lit_i64(7),
                            ],
                        },
                    }
                };

                // Nested vector destructuring where item 1's `:or` default reads item 0 (`a`),
                // shadowing the outer `a` binding.
                let vec_default = if include_map_key_default {
                    GExpr::Local {
                        name: "a".to_string(),
                    }
                } else {
                    p1
                };
                let nested_vec_binding = GBinding {
                    pattern: GPattern::Vector {
                        items: vec![
                            GPattern::Ident {
                                name: "a".to_string(),
                            },
                            GPattern::Keys {
                                keys: vec!["b".to_string(), "unused_k".to_string()],
                                defaults: BTreeMap::from([
                                    ("b".to_string(), vec_default),
                                    ("unused_k".to_string(), lit_i64(99)),
                                ]),
                                as_name: None,
                            },
                        ],
                        rest: Some(Box::new(GPattern::Ident {
                            name: "rest_v".to_string(),
                        })),
                        as_name: None,
                    },
                    value: GExpr::Vector {
                        items: vec![
                            GExpr::Ref {
                                path: "data.y".to_string(),
                            },
                            GExpr::Entries { entries: vec![] },
                            lit_i64(3),
                        ],
                    },
                };

                // Constant-condition `If` whose dead branch contains a durable step:
                // optimizer must keep the durable step in `Description.steps`/`sites`!
                let const_if_step = GExpr::If {
                    cond: Box::new(lit_bool(outer_const_cond)),
                    then_branch: Box::new(echo_step("s1", "echo/a", lit_i64(1))),
                    else_branch: Some(Box::new(echo_step("s1-alt", "echo/b", lit_i64(2)))),
                };

                let step2 = if use_parallel {
                    GExpr::Parallel {
                        bodies: vec![
                            runtara_lisp_forms::ParallelBody {
                                name: "p1".to_string(),
                                body: echo_step("p1", "echo/a", p2),
                                defer_error: false,
                            },
                            runtara_lisp_forms::ParallelBody {
                                name: "p2".to_string(),
                                body: echo_step(
                                    "p2",
                                    "echo/b",
                                    GExpr::Local {
                                        name: if use_inner_b { "b" } else { "a" }.to_string(),
                                    },
                                ),
                                defer_error: false,
                            },
                        ],
                    }
                } else {
                    echo_step("s2", "echo/b", p2)
                };

                let core = GExpr::Let {
                    bindings: vec![
                        GBinding {
                            pattern: GPattern::Ident {
                                name: "a".to_string(),
                            },
                            value: lit_i64(100),
                        },
                        GBinding {
                            pattern: GPattern::Ident {
                                name: "c".to_string(),
                            },
                            value: lit_i64(5),
                        },
                        nested_vec_binding,
                        dead_binding,
                        GBinding {
                            pattern: GPattern::Ident {
                                name: "s1".to_string(),
                            },
                            value: const_if_step,
                        },
                        GBinding {
                            pattern: GPattern::Ident {
                                name: "s2".to_string(),
                            },
                            value: step2,
                        },
                    ],
                    body: Box::new(GExpr::Vector {
                        items: vec![
                            GExpr::Local {
                                name: if use_inner_b { "b" } else { "c" }.to_string(),
                            },
                            GExpr::Local {
                                name: "s1".to_string(),
                            },
                            GExpr::Local {
                                name: "s2".to_string(),
                            },
                            p3,
                        ],
                    }),
                };

                if wrap_in_try {
                    GExpr::Group {
                        step: None,
                        handler: Some(Handler {
                            error: "err".to_string(),
                            body: Box::new(GExpr::Call {
                                op: PureExprOp::Get,
                                args: vec![
                                    GExpr::Local {
                                        name: "err".to_string(),
                                    },
                                    GExpr::Kw {
                                        name: "message".to_string(),
                                    },
                                ],
                            }),
                        }),
                        body: Box::new(core),
                    }
                } else {
                    core
                }
            },
        )
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 48,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// `opt::optimize(expr)` must preserve exact runtime semantics (values, errors, calls,
    /// store keys) and preserve durable step/site structure and keys.
    #[test]
    fn optimized_and_unoptimized_kernels_agree_on_execution_and_tables(
        expr in arb_program(),
        x in -5i64..=5,
        y in -5i64..=5,
    ) {
        let (engine, rt) = engine_and_rt();
        let decls = effects();

        let opt = compile_kernel_carrying_with_runtime(&expr, "opt", decls, rt, &[], None)
            .expect("optimized compiles");
        let unopt = compile_kernel_unoptimized_with_runtime(&expr, "opt", decls, rt)
            .expect("unoptimized compiles");

        wasmparser::Validator::new()
            .validate_all(&opt.module)
            .expect("optimized wasm valid");
        wasmparser::Validator::new()
            .validate_all(&unopt.module)
            .expect("unoptimized wasm valid");

        // Durable metadata must match identically (except `result_used`, where optimizing away a
        // provably dead pure binding may tighten `true` -> `false`, never the reverse).
        prop_assert_eq!(opt.description.steps.len(), unopt.description.steps.len());
        for (o, u) in opt.description.steps.iter().zip(&unopt.description.steps) {
            prop_assert_eq!(&o.step_id, &u.step_id);
            prop_assert_eq!(&o.kind, &u.kind);
            prop_assert_eq!(&o.effect, &u.effect);
            prop_assert_eq!(&o.path, &u.path);
            prop_assert_eq!(o.parent, u.parent);
            prop_assert_eq!(o.id_from, u.id_from);
            prop_assert_eq!(o.caught, u.caught);
            prop_assert!(!o.result_used || u.result_used);
        }
        prop_assert_eq!(&opt.description.sites, &unopt.description.sites);

        let input = json!({"data": {"x": x, "y": y}, "variables": {}, "run": {}});
        let opt_mod = Module::new(engine, &opt.module).expect("opt module");
        let unopt_mod = Module::new(engine, &unopt.module).expect("unopt module");

        let (opt_ended, opt_host) = run(engine, &opt_mod, &opt.description, Host::default(), &input);
        let (unopt_ended, unopt_host) =
            run(engine, &unopt_mod, &unopt.description, Host::default(), &input);

        prop_assert_eq!(
            &opt_ended,
            &unopt_ended,
            "optimized vs unoptimized outcome mismatch for {:?}",
            expr
        );
        prop_assert_eq!(&opt_host.calls, &unopt_host.calls);
        let opt_keys: Vec<&Vec<u8>> = opt_host.store.keys().collect();
        let unopt_keys: Vec<&Vec<u8>> = unopt_host.store.keys().collect();
        prop_assert_eq!(opt_keys, unopt_keys);

        // And replaying the optimized module over the unoptimized module's store agrees identically.
        let replay_host = Host {
            store: unopt_host.store,
            ..Host::default()
        };
        let (replayed, replay_host) = run(engine, &opt_mod, &opt.description, replay_host, &input);
        prop_assert_eq!(replayed, opt_ended);
        prop_assert!(replay_host.calls.is_empty());
    }
}

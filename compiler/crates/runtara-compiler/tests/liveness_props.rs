// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Property tests for conservative step liveness (`result_used` and `caught`):
//!
//! - Whenever the compiler marks a step `result_used == false`, replacing that step's recorded
//!   value with a `Skipped` sentinel (yielding `nil`) must never alter the workflow's final
//!   result or any downstream effect's arguments.
//! - Whenever the compiler marks a step `caught == false` and that step fails (and is reached),
//!   the workflow must terminate with `Ended::Error` (never silently catching it).

mod common;

use std::sync::OnceLock;

use common::durable_runtime_bytes;
use proptest::prelude::*;
use runtara_compiler::link::Runtime;
use runtara_compiler::workflow::compile_with_runtime;
use runtara_lisp::EffectDeclarations;
use runtara_lisp_forms::NoForms;
use runtara_plug_durable::{encode_skipped, encode_value, group_meta};
use runtara_test_host::{Answer, Ended, Host, declarations, run};
use serde_json::json;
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
    DECLS.get_or_init(|| declarations(&["store/fetch", "mail/notify", "audit/log"], &[]))
}

#[derive(Debug, Clone, Copy)]
enum BindingShape {
    Wildcard,
    UnusedIdent,
    UsedIdent,
    ShadowedIdent,
    UsedInPureDeadTotal,
    UsedInPureDeadFallible,
    DestructuredKeys,
    DestructuredVecWithSelfDefault,
}

#[derive(Debug, Clone)]
struct WorkflowShape {
    s1: BindingShape,
    s2: BindingShape,
    s2_in_try: bool,
    s3_in_branch: bool,
    branch_flag: bool,
    use_mapv_result: bool,
    use_future_result: bool,
}

fn arb_binding_shape() -> impl Strategy<Value = BindingShape> {
    prop::sample::select(vec![
        BindingShape::Wildcard,
        BindingShape::UnusedIdent,
        BindingShape::UsedIdent,
        BindingShape::ShadowedIdent,
        BindingShape::UsedInPureDeadTotal,
        BindingShape::UsedInPureDeadFallible,
        BindingShape::DestructuredKeys,
        BindingShape::DestructuredVecWithSelfDefault,
    ])
}

fn arb_workflow_shape() -> impl Strategy<Value = WorkflowShape> {
    (
        arb_binding_shape(),
        arb_binding_shape(),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(
            |(s1, s2, s2_in_try, s3_in_branch, branch_flag, use_mapv_result, use_future_result)| {
                WorkflowShape {
                    s1,
                    s2,
                    s2_in_try,
                    s3_in_branch,
                    branch_flag,
                    use_mapv_result,
                    use_future_result,
                }
            },
        )
}

fn emit_binding(var: &str, call: &str, shape: BindingShape) -> (String, Option<String>) {
    match shape {
        BindingShape::Wildcard => (format!("_ {call}"), None),
        BindingShape::UnusedIdent => (format!("{var} {call}"), None),
        BindingShape::UsedIdent => (format!("{var} {call}"), Some(var.to_string())),
        BindingShape::ShadowedIdent => (
            format!("{var} {call}\n        {var} 999"),
            Some(var.to_string()),
        ),
        BindingShape::UsedInPureDeadTotal => {
            (format!("{var} {call}\n        _tot (:n {var})"), None)
        }
        BindingShape::UsedInPureDeadFallible => (
            format!("{var} {call}\n        _fal (+ 1 (or (:n {var}) 0))"),
            None,
        ),
        BindingShape::DestructuredKeys => (
            format!("{{:keys [n] :or {{n 0}}}} {call}"),
            Some("n".to_string()),
        ),
        BindingShape::DestructuredVecWithSelfDefault => (
            format!("[v1 {{:keys [v2] :or {{v2 v1}}}}] [(:n {call}) {{}}]"),
            Some("v2".to_string()),
        ),
    }
}

fn render_workflow(shape: &WorkflowShape) -> String {
    let (b1, r1) = emit_binding("s1", "^{:id \"s1\"} (store/fetch {:k 1})", shape.s1);
    let call2 = if shape.s2_in_try {
        "(try (fn [] ^{:id \"s2\"} (mail/notify {:k 2})) (fn [e] {:caught true}))"
    } else {
        "^{:id \"s2\"} (mail/notify {:k 2})"
    };
    let (b2, r2) = emit_binding("s2", call2, shape.s2);

    let b3 = if shape.s3_in_branch {
        format!(
            "_ (if {} ^{{:id \"s3\"}} (audit/log {{:k 3}}) nil)",
            shape.branch_flag
        )
    } else {
        "_ ^{:id \"s3\"} (audit/log {:k 3})".to_string()
    };

    let mapv_binding = if shape.use_mapv_result {
        "rows (mapv (fn [x] ^{:id \"item\"} (store/fetch {:k x})) [10])"
    } else {
        "_ ^{:id \"rows\"} (mapv (fn [x] ^{:id \"item\"} (store/fetch {:k x})) [10])"
    };

    let fut_binding = if shape.use_future_result {
        "pf (let [fa (future ^{:id \"fa\"} (mail/notify {:k 4}))]\n             @fa)"
    } else {
        "_ (let [fa (future ^{:id \"fa\"} (mail/notify {:k 4}))]\n            @fa)"
    };

    let mut out_items: Vec<String> = Vec::new();
    if let Some(r) = r1 {
        out_items.push(r);
    }
    if let Some(r) = r2 {
        out_items.push(r);
    }
    if shape.use_mapv_result {
        out_items.push("rows".to_string());
    }
    if shape.use_future_result {
        out_items.push("pf".to_string());
    }
    out_items.push("^{:id \"fin\"} (audit/log {:final true})".to_string());

    format!(
        "(ns liveness.props\n\
           (:require [store :as store] [mail :as mail] [audit :as audit]))\n\
         (defn run [data]\n\
           (let [{b1}\n\
                 {b2}\n\
                 {b3}\n\
                 {mapv_binding}\n\
                 {fut_binding}]\n\
             [{}]))\n",
        out_items.join(" ")
    )
}

fn script_all_ok() -> Host {
    let mut host = Host::default();
    for _ in 0..8 {
        host.script(
            "store/fetch",
            Answer::Value(json!({"n": 77, "from": "store"})),
        );
        host.script(
            "mail/notify",
            Answer::Value(json!({"n": 88, "from": "mail"})),
        );
        host.script(
            "audit/log",
            Answer::Value(json!({"n": 99, "from": "audit"})),
        );
    }
    host
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 40,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// Every step marked `result_used == false` can have its recorded outcome replaced with
    /// `Skipped` (`nil`) without changing the workflow's final output or any other step's inputs.
    /// Every step marked `caught == false` that fails propagates `Ended::Error` uncaught.
    #[test]
    fn result_used_false_is_skip_sound_and_caught_false_propagates_errors(
        shape in arb_workflow_shape(),
    ) {
        let (engine, rt) = engine_and_rt();
        let src = render_workflow(&shape);
        let compiled = compile_with_runtime(&src, effects(), &NoForms, rt, &[])
            .unwrap_or_else(|e| panic!("failed to compile:\n{src}\nerr: {e}"));
        let module = Module::new(engine, &compiled.module).expect("wasmtime module");
        let input = json!({"data": {}, "variables": {}, "run": {}});

        // Baseline run: every step succeeds with rich non-nil values.
        let (base_ended, base_host) =
            run(engine, &module, &compiled.description, script_all_ok(), &input);
        prop_assert!(
            matches!(base_ended, Ended::Value(_)),
            "baseline failed: {:?}\n{}",
            base_ended,
            src
        );

        // For every top-level step marked `result_used == false` that actually ran:
        // substituting `Skipped` (nil) must yield the exact same final output and calls.
        for step in &compiled.description.steps {
            if step.result_used || !step.path.is_empty() || step.parent.is_some() {
                continue;
            }
            let key = step.step_id.as_bytes().to_vec();
            if !base_host.store.contains_key(&key) {
                continue;
            }
            let meta = group_meta(&step.kind, step.effect.as_deref());
            let mut skip_host = script_all_ok();
            // Pre-populate ONLY this step as `Skipped`, leaving all downstream steps to execute
            // live and verify their inputs + final result match baseline.
            skip_host.store.insert(key.clone(), encode_skipped(&meta));
            let (skip_ended, skip_host) =
                run(engine, &module, &compiled.description, skip_host, &input);
            prop_assert_eq!(
                &skip_ended,
                &base_ended,
                "skipping `result_used=false` step `{}` changed workflow output!\n{}",
                step.step_id,
                src
            );

            // Also compare against pre-populating the same step with a completely different
            // rich non-nil value (in the runtime's exact encoding for group records).
            let mut alt_host = script_all_ok();
            let alt_rval = runtara_lisp_rt::value::decode_owned(
                json!({"n": 12345, "extra": [1, 2]}),
            )
            .expect("decodes");
            let alt_bytes = runtara_lisp_rt::value::encode_exact_to_string(&alt_rval).expect("a value with an exact form");
            let alt_val = encode_value(&meta, alt_bytes.as_bytes());
            alt_host.store.insert(key, alt_val);
            let (alt_ended, alt_host) =
                run(engine, &module, &compiled.description, alt_host, &input);
            prop_assert_eq!(&alt_ended, &skip_ended);
            prop_assert_eq!(
                &alt_host.calls,
                &skip_host.calls,
                "skipping `result_used=false` step `{}` changed downstream calls!\n{}",
                step.step_id,
                src
            );
        }

        // Check `caught == false` soundness on `s2`: when `s2` is NOT inside `try`, `s2` MUST
        // report `caught == false` and failing `s2` must produce `Ended::Error`.
        let s2 = compiled
            .description
            .steps
            .iter()
            .find(|s| s.step_id == "s2")
            .expect("s2 exists");
        prop_assert_eq!(s2.caught, shape.s2_in_try);
        if !s2.caught {
            let mut err_host = script_all_ok();
            let meta = group_meta(&s2.kind, s2.effect.as_deref());
            let err_rval =
                runtara_lisp_rt::value::decode_owned(json!({"code": "FAIL_S2"})).expect("decodes");
            let err_bytes = runtara_lisp_rt::value::encode_exact_to_string(&err_rval).expect("an error with an exact form");
            err_host.store.insert(
                b"s2".to_vec(),
                runtara_plug_durable::encode_error(&meta, err_bytes.as_bytes()),
            );
            let (err_ended, _) = run(engine, &module, &compiled.description, err_host, &input);
            let is_expected_err = matches!(&err_ended, Ended::Error(v) if v["code"] == "FAIL_S2");
            prop_assert!(
                is_expected_err,
                "uncaught step `s2` failure was not propagated: {:?}\n{}",
                err_ended,
                src
            );
        }
    }
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Property tests for multi-branch parallel execution (`waves_ahead`), randomized
//! suspension/error/skip schedules across `start = false` and `start = true`, and
//! fail-closed abort probing across arbitrary sibling branches and waves.

mod common;

use std::sync::OnceLock;

use common::{durable_runtime_bytes, runtime_bytes};
use proptest::prelude::*;
use runtara_compiler::link::Runtime;
use runtara_compiler::workflow::compile_with_runtime;
use runtara_lisp::EffectDeclarations;
use runtara_lisp_forms::NoForms;
use runtara_plug_durable::{encode_error, encode_skipped, encode_value};
use runtara_test_host::forms::TestForms;
use runtara_test_host::{Answer, Ended, Host, declarations_that_start, run};
use serde_json::{Value, json};
use wasmtime::{Engine, Module};

struct Runtimes {
    engine: Engine,
    plain: Runtime<'static>,
    durable: Runtime<'static>,
}

fn runtimes() -> &'static Runtimes {
    static CELL: OnceLock<Runtimes> = OnceLock::new();
    CELL.get_or_init(|| Runtimes {
        engine: Engine::default(),
        plain: Runtime::parse(runtime_bytes()).expect("parse plain runtime"),
        durable: Runtime::parse(durable_runtime_bytes()).expect("parse durable runtime"),
    })
}

fn decls_for(start: bool) -> EffectDeclarations {
    declarations_that_start(
        &[
            "svc/a1", "svc/a2", "svc/b1", "svc/b2", "svc/c1", "svc/d1", "svc/d2",
        ],
        &[],
        start,
    )
}

#[derive(Debug, Clone, Copy)]
enum StepSchedule {
    Ok(i64),
    SuspendOnce(i64),
    SuspendTwice(i64),
    Fail(u8),
}

fn arb_schedule() -> impl Strategy<Value = StepSchedule> {
    prop_oneof![
        4 => (1i64..=30).prop_map(StepSchedule::Ok),
        3 => (1i64..=30).prop_map(StepSchedule::SuspendOnce),
        1 => (1i64..=30).prop_map(StepSchedule::SuspendTwice),
        1 => (1u8..=3).prop_map(StepSchedule::Fail),
    ]
}

fn script_step(host: &mut Host, effect: &str, sched: StepSchedule) {
    match sched {
        StepSchedule::Ok(v) => {
            host.script(effect, Answer::Value(json!({"v": v})));
        }
        StepSchedule::SuspendOnce(v) => {
            host.script(effect, Answer::NotYet(json!({"w": effect, "n": 1})));
            host.script(effect, Answer::Value(json!({"v": v})));
        }
        StepSchedule::SuspendTwice(v) => {
            host.script(effect, Answer::NotYet(json!({"w": effect, "n": 1})));
            host.script(effect, Answer::NotYet(json!({"w": effect, "n": 2})));
            host.script(effect, Answer::Value(json!({"v": v})));
        }
        StepSchedule::Fail(code) => {
            host.script(effect, Answer::Error(json!({"code": format!("E{code}")})));
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum FaultKind {
    LegacyV0Group,
    ProvenanceMismatchGroup,
    CorruptGroupValuePayload,
    CorruptGroupErrorPayload,
    PlainJsonGroupErrorPayload,
    CorruptSiteValuePayload,
    ProvenanceMismatchSite,
    TrailingBytesOnSkippedGroup,
}

fn arb_fault_kind() -> impl Strategy<Value = FaultKind> {
    prop::sample::select(vec![
        FaultKind::LegacyV0Group,
        FaultKind::ProvenanceMismatchGroup,
        FaultKind::CorruptGroupValuePayload,
        FaultKind::CorruptGroupErrorPayload,
        FaultKind::PlainJsonGroupErrorPayload,
        FaultKind::CorruptSiteValuePayload,
        FaultKind::ProvenanceMismatchSite,
        FaultKind::TrailingBytesOnSkippedGroup,
    ])
}

fn inject_fault(
    store: &mut std::collections::BTreeMap<Vec<u8>, Vec<u8>>,
    group_key: &str,
    effect: &str,
    kind: FaultKind,
) -> &'static str {
    let site_key = format!("{group_key}_e0");
    match kind {
        FaultKind::LegacyV0Group => {
            store.insert(group_key.as_bytes().to_vec(), b"v{\"v\":1}".to_vec());
            "RECORD_FORMAT_INCOMPATIBLE"
        }
        FaultKind::ProvenanceMismatchGroup => {
            store.insert(
                group_key.as_bytes().to_vec(),
                encode_value("other/effect", br#"{"v":1}"#),
            );
            "RECORD_PROVENANCE_MISMATCH"
        }
        FaultKind::CorruptGroupValuePayload => {
            store.insert(
                group_key.as_bytes().to_vec(),
                encode_value(effect, b"{corrupt"),
            );
            "RECORD_FORMAT_INCOMPATIBLE"
        }
        FaultKind::CorruptGroupErrorPayload => {
            store.insert(
                group_key.as_bytes().to_vec(),
                encode_error(effect, b"{corrupt"),
            );
            "RECORD_FORMAT_INCOMPATIBLE"
        }
        FaultKind::PlainJsonGroupErrorPayload => {
            store.insert(
                group_key.as_bytes().to_vec(),
                encode_error(effect, br#"{"code":"NOT_EXACT"}"#),
            );
            "RECORD_FORMAT_INCOMPATIBLE"
        }
        FaultKind::CorruptSiteValuePayload => {
            store.insert(
                site_key.as_bytes().to_vec(),
                encode_value(effect, b"{corrupt"),
            );
            "RECORD_FORMAT_INCOMPATIBLE"
        }
        FaultKind::ProvenanceMismatchSite => {
            store.insert(
                site_key.as_bytes().to_vec(),
                encode_value("other/effect", br#"{"v":1}"#),
            );
            "RECORD_PROVENANCE_MISMATCH"
        }
        FaultKind::TrailingBytesOnSkippedGroup => {
            let mut bad = encode_skipped(effect);
            bad.extend_from_slice(b"junk");
            store.insert(group_key.as_bytes().to_vec(), bad);
            "RECORD_FORMAT_INCOMPATIBLE"
        }
    }
}

fn run_durable_to_end(
    engine: &Engine,
    module: &Module,
    desc: &runtara_compiler::workflow::Description,
    mut host: Host,
    input: &Value,
) -> Result<(Ended, Host), String> {
    // A record is put once. Pair captures (`*_c`) may be put again at each suspension.
    let records = |host: &Host| host.store.keys().filter(|k| !k.ends_with(b"_c")).count();
    let mut prev_keys = records(&host);
    for step in 1..=20 {
        host.put_keys.clear();
        let (ended, next) = run(engine, module, desc, host, input);
        host = next;
        let new_keys = records(&host).saturating_sub(prev_keys);
        let puts = host.put_keys.iter().filter(|k| !k.ends_with(b"_c")).count();
        if puts != new_keys {
            return Err(format!(
                "duplicate store put on run {step}: puts={puts}, new_keys={new_keys}"
            ));
        }
        prev_keys = records(&host);
        match ended {
            Ended::Suspended(wakes) => {
                if !wakes.as_array().is_some_and(|a| !a.is_empty()) {
                    return Err("empty wake array on suspension".to_string());
                }
            }
            other => return Ok((other, host)),
        }
    }
    Err("did not converge in 20 resumes".to_string())
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 24,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// Complex nested parallel topologies (multi-step futures + nested futures + bounded pmap,
    /// with optional `try`) must agree across plain, durable (`start=false`), durable
    /// (`start=true`), and final replay with zero duplicate store puts.
    #[test]
    fn nested_parallel_schedules_agree_across_plain_durable_start_and_replay(
        s_a1 in arb_schedule(),
        s_a2 in arb_schedule(),
        s_b1 in arb_schedule(),
        s_b2 in arb_schedule(),
        s_c1 in arb_schedule(),
        s_c2 in arb_schedule(),
        nested_b in any::<bool>(),
        wrap_try in any::<bool>(),
    ) {
        let rt = runtimes();
        let branch_b = if nested_b {
            "(let [fb1 (future (:v (svc/b1 {:n 1})))
                  fb2 (future (:v (svc/b2 {:n 2})))]
              (+ @fb1 @fb2))"
        } else {
            "(let [x (:v (svc/b1 {:n 1}))]
              (+ x (:v (svc/b2 {:n x}))))"
        };
        let core = format!(
            "(let [a (future (let [x (:v (svc/a1 {{:n 1}}))]
                               (+ x (:v (svc/a2 {{:n x}})))))
                   b (future {branch_b})
                   c (future (reduce + 0 ^{{:parallelism 2}} (pmap (fn [i] (:v (svc/c1 {{:n i}}))) [1 2])))]
               (+ @a @b @c))"
        );
        let body = if wrap_try {
            format!("(try (fn [] {core}) (fn [e] (:code e)))")
        } else {
            core
        };
        let src = format!(
            "(ns waves.props (:require [svc :as svc]))\n(defn run [data]\n  {body})\n"
        );
        let input = json!({"data": {}, "variables": {}, "run": {}});

        let build_host = |waits: bool| {
            let mut host = Host {
                waits,
                ..Host::default()
            };
            script_step(&mut host, "svc/a1", s_a1);
            script_step(&mut host, "svc/a2", s_a2);
            script_step(&mut host, "svc/b1", s_b1);
            script_step(&mut host, "svc/b2", s_b2);
            script_step(&mut host, "svc/c1", s_c1);
            script_step(&mut host, "svc/c1", s_c2);
            host
        };

        // 1. Plain execution (no plug, waits=true).
        let plain_decls = decls_for(false);
        let plain_compiled =
            compile_with_runtime(&src, &plain_decls, &NoForms, &rt.plain, &[]).unwrap();
        let plain_mod = Module::new(&rt.engine, &plain_compiled.module).unwrap();
        let (plain_ended, _) = run(
            &rt.engine,
            &plain_mod,
            &plain_compiled.description,
            build_host(true),
            &input,
        );

        // 2 & 3. Durable execution with `start = false` and `start = true`.
        for use_start in [false, true] {
            let decls = decls_for(use_start);
            let forms = TestForms::new(&decls);
            let compiled =
                compile_with_runtime(&src, &decls, &forms, &rt.durable, &[]).unwrap();
            let module = Module::new(&rt.engine, &compiled.module).unwrap();
            let (ended, host) = run_durable_to_end(
                &rt.engine,
                &module,
                &compiled.description,
                build_host(false),
                &input,
            )
            .unwrap_or_else(|e| panic!("use_start={use_start}: {e}\n{src}"));
            prop_assert_eq!(
                &ended,
                &plain_ended,
                "durable mismatch (use_start={})\n{}",
                use_start,
                src
            );

            // 4. Final replay makes zero calls and zero puts.
            let replay_host = Host {
                store: host.store,
                ..Host::default()
            };
            let (replayed, replay_host) = run(
                &rt.engine,
                &module,
                &compiled.description,
                replay_host,
                &input,
            );
            prop_assert_eq!(replayed, ended);
            prop_assert_eq!(replay_host.calls.len(), 0);
            prop_assert_eq!(replay_host.puts, 0);
        }
    }

    /// A corrupt or provenance-mismatched record on ANY branch (including branch `k > 0`) and
    /// on wave 1 or wave 2 must abort fail-closed past `try` without starting ANY sibling
    /// effect in that wave.
    #[test]
    fn fault_on_any_parallel_branch_aborts_before_starting_wave_siblings(
        n_branches in 2usize..=4,
        fault_branch_raw in 0usize..4,
        fault_wave in 0usize..2,
        fault_kind in arb_fault_kind(),
        wrap_try in any::<bool>(),
    ) {
        let rt = runtimes();
        let fault_branch = fault_branch_raw % n_branches;

        let wave1_effects = ["svc/a1", "svc/b1", "svc/c1", "svc/d1"];
        let wave2_effects = ["svc/a2", "svc/b2", "svc/d2", "svc/a2"];
        let branch_names = ["br-a", "br-b", "br-c", "br-d"];

        let mut bindings = Vec::new();
        let mut derefs = Vec::new();
        for i in 0..n_branches {
            let bname = branch_names[i];
            let e1 = wave1_effects[i];
            let e2 = wave2_effects[i];
            if fault_wave == 0 {
                // Single-step branches: wave 1 probes every branch before starting any.
                bindings.push(format!("{bname} (future ({e1} {{:i {i}}}))"));
            } else {
                // Two-step branches: wave 1 finishes step 1; wave 2 probes step 2 before starting any.
                bindings.push(format!(
                    "{bname} (future (let [s1 ^{{:id \"s1-{i}\"}} ({e1} {{:i {i}}})] ^{{:id \"s2-{i}\"}} ({e2} {{:v (:v s1)}})))"
                ));
            }
            derefs.push(format!("@{bname}"));
        }
        let par_expr = format!("(let [{}] [{}])", bindings.join("\n        "), derefs.join(" "));
        let body = if wrap_try {
            format!("(try (fn [] {par_expr}) (fn [e] \"swallowed\"))")
        } else {
            par_expr
        };
        let src = format!(
            "(ns waves.abort (:require [svc :as svc]))\n(defn run [data]\n  {body})\n"
        );
        let input = json!({"data": {}, "variables": {}, "run": {}});

        let (fault_key, fault_effect) = if fault_wave == 0 {
            (
                branch_names[fault_branch].to_string(),
                wave1_effects[fault_branch],
            )
        } else {
            (
                format!("{}.s2-{fault_branch}", branch_names[fault_branch]),
                wave2_effects[fault_branch],
            )
        };

        for use_start in [false, true] {
            let decls = decls_for(use_start);
            let compiled =
                compile_with_runtime(&src, &decls, &NoForms, &rt.durable, &[]).unwrap();
            let module = Module::new(&rt.engine, &compiled.module).unwrap();

            let mut host = Host::default();
            for &eff in &wave1_effects[..n_branches] {
                host.script(eff, Answer::Value(json!({"v": 1})));
            }
            for &eff in &wave2_effects[..n_branches] {
                host.script(eff, Answer::Value(json!({"v": 2})));
            }
            let expected_code = inject_fault(&mut host.store, &fault_key, fault_effect, fault_kind);

            let (ended, host) = run(&rt.engine, &module, &compiled.description, host, &input);
            match ended {
                Ended::Aborted(val) => {
                    prop_assert_eq!(
                        val["code"].as_str(),
                        Some(expected_code),
                        "wrong abort code (use_start={}, branch={}, wave={}): {}",
                        use_start,
                        fault_branch,
                        fault_wave,
                        val
                    );
                }
                other => prop_assert!(
                    false,
                    "expected Aborted (use_start={}, branch={}, wave={}), got {:?}",
                    use_start,
                    fault_branch,
                    fault_wave,
                    other
                ),
            }

            if use_start {
                let starts: Vec<&str> = host
                    .events
                    .iter()
                    .filter(|e| e.starts_with("start "))
                    .map(String::as_str)
                    .collect();
                if fault_wave == 0 {
                    // Wave 1 probe must abort before starting ANY sibling branch!
                    prop_assert!(
                        starts.is_empty(),
                        "wave-1 sibling started despite fault on branch {}: {:?}",
                        fault_branch,
                        starts
                    );
                } else {
                    // Wave 2 probe must abort before starting ANY wave-2 sibling!
                    prop_assert_eq!(
                        starts.len(),
                        n_branches,
                        "wave-2 sibling started despite fault on branch {}: {:?}",
                        fault_branch,
                        starts
                    );
                }
            }
        }
    }
}

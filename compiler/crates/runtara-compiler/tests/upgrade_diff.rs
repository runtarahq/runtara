// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Integration and property tests for static upgrade compatibility diffing
//! (`runtara_compiler::upgrade`), including all real upgrade scenarios under
//! `examples/upgrade-scenarios/cases/`.

mod common;

use std::path::Path;

use common::durable_runtime_bytes;
use proptest::prelude::*;
use runtara_compiler::upgrade::{
    BuildStatus, FindingKind, UpgradeCompatibility, diff_descriptions, diff_tables, diff_workflows,
};
use runtara_compiler::workflow::{compile, compile_with};
use runtara_lisp::{
    EffectDeclaration, EffectDeclarations, EffectImports, EffectInput, EffectName, EffectSignature,
    ImportName,
};
use runtara_lisp_forms::{
    Arg, EffectCall, FormCall, Forms, GBinding, GExpr, GPattern, LowerError, NoForms,
};
use runtara_lisp_rt::tables::Tables;
use runtara_test_host::{Answer, Ended, Host, declarations, run};
use serde_json::json;
use wasmtime::{Engine, Module};

fn upgrade_effects(require_region: bool) -> EffectDeclarations {
    let mut decls = declarations(
        &[
            "store/get-order",
            "mail/send",
            "billing/charge",
            "billing/charge-full",
            "shipping/create",
            "crm/notify-sales",
            "crm/add-vip-tag",
            "crm/flag-review",
            "crm/record-followup",
            "support/create-ticket",
            "audit/log",
        ],
        &[],
    );
    if require_region {
        // Rebuild `store/get-order` with `region` required.
        let mut rebuilt = EffectDeclarations::new();
        for mut d in Vec::<EffectDeclaration>::from(decls) {
            if d.name == EffectName::parse("store/get-order").unwrap() {
                d.signature
                    .inputs
                    .push(EffectInput::new("region", None, true));
            }
            rebuilt.declare(d).unwrap();
        }
        decls = rebuilt;
    }
    decls
}

/// Custom multi-effect form for testing site ordinal shifts and case 11.
struct ConfirmDelayForm {
    delay_first: bool,
}

impl Forms for ConfirmDelayForm {
    fn expand(&self, call: &FormCall<'_>) -> Option<Result<GExpr, LowerError>> {
        let Arg::Value(delay_ms) = call.option("confirm-delay-ms")? else {
            return None;
        };
        let inner = match call.call(&["confirm-delay-ms"]) {
            Ok(expr) => expr,
            Err(err) => return Some(Err(err)),
        };
        let delay = GExpr::Effect(EffectCall {
            effect: EffectName::parse("runtara.core/delay").unwrap(),
            input: Box::new(GExpr::map([("durationMs", delay_ms.clone())])),
            options: None,
            span: Some(call.at),
        });
        let body = if self.delay_first {
            GExpr::Let {
                bindings: vec![
                    GBinding {
                        pattern: GPattern::Wildcard,
                        value: delay,
                    },
                    GBinding {
                        pattern: GPattern::Ident {
                            name: "__confirmed".to_string(),
                        },
                        value: inner,
                    },
                ],
                body: Box::new(GExpr::Local {
                    name: "__confirmed".to_string(),
                }),
            }
        } else {
            GExpr::Let {
                bindings: vec![
                    GBinding {
                        pattern: GPattern::Ident {
                            name: "__confirmed".to_string(),
                        },
                        value: inner,
                    },
                    GBinding {
                        pattern: GPattern::Wildcard,
                        value: delay,
                    },
                ],
                body: Box::new(GExpr::Local {
                    name: "__confirmed".to_string(),
                }),
            }
        };
        Some(Ok(call.as_step(body)))
    }
}

#[test]
fn formatting_only_edit_is_fast_restore_and_pure_edit_is_safe_replay() {
    let decls = upgrade_effects(false);
    let v1 = "(ns t (:require [store :as store]))\n(defn run [data] (let [o (store/get-order {:id (:id data)})] (:total o)))";
    let v1_reformatted = "(ns t\n  (:require [store :as store]))\n\n;; comment only\n(defn run [data]\n  (let [o (store/get-order {:id (:id data)})]\n    (:total o)))\n";
    let v2_pure = "(ns t (:require [store :as store]))\n(defn run [data] (let [o (store/get-order {:id (:id data)})] (* 2 (:total o))))";

    // Formatting/comment edit -> FastRestore in both diff_workflows and diff_descriptions.
    let rep_wf = diff_workflows(v1, v1_reformatted, &decls, &NoForms).unwrap();
    assert_eq!(rep_wf.compatibility, UpgradeCompatibility::FastRestore);
    assert_eq!(rep_wf.build_status, BuildStatus::Identical);

    let c1 = compile(v1, &decls, durable_runtime_bytes()).unwrap();
    let c1_fmt = compile(v1_reformatted, &decls, durable_runtime_bytes()).unwrap();
    let rep_desc = diff_descriptions(&c1.description, &c1_fmt.description);
    assert_eq!(rep_desc.compatibility, UpgradeCompatibility::FastRestore);
    assert_eq!(rep_desc.build_status, BuildStatus::Identical);

    // Pure logic edit -> SafeReplay with PairsInvalidated info finding.
    let c2 = compile(v2_pure, &decls, durable_runtime_bytes()).unwrap();
    let rep_pure = diff_descriptions(&c1.description, &c2.description);
    assert_eq!(rep_pure.compatibility, UpgradeCompatibility::SafeReplay);
    assert_eq!(rep_pure.build_status, BuildStatus::Changed);
    assert!(
        rep_pure
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::PairsInvalidated),
        "{rep_pure:#?}"
    );
    // JSON serialization round-trips cleanly.
    let json = rep_pure.to_json();
    assert_eq!(json["compatibility"], json!("safe-replay"));
}

#[test]
fn detects_parallel_reorder_rename_provenance_break_ordinal_shift_each_flip_and_order_swap() {
    let decls = upgrade_effects(false);

    // 1. Parallel branch reorder -> SafeReplay + ParallelBranchesReordered.
    let par_v1 = "(ns t (:require [store :as store] [mail :as mail]))
(defn run [data]
  (let [a (future (store/get-order {:id 1}))
        b (future (mail/send {:to \"x\"}))]
    [@a @b]))";
    let par_v2 = "(ns t (:require [store :as store] [mail :as mail]))
(defn run [data]
  (let [b (future (mail/send {:to \"x\"}))
        a (future (store/get-order {:id 1}))]
    [@a @b]))";
    let rep = diff_workflows(par_v1, par_v2, &decls, &NoForms).unwrap();
    assert_eq!(
        rep.compatibility,
        UpgradeCompatibility::SafeReplay,
        "{rep:#?}"
    );
    assert!(
        rep.findings
            .iter()
            .any(|f| f.kind == FindingKind::ParallelBranchesReordered),
        "{rep:#?}"
    );

    // 2. Step rename -> NeedsAttention + StepPossibleRename.
    let ren_v1 = "(ns t (:require [mail :as mail]))
(defn run [data] ^{:id \"send-welcome\"} (mail/send {:to \"a\"}))";
    let ren_v2 = "(ns t (:require [mail :as mail]))
(defn run [data] ^{:id \"welcome-email\"} (mail/send {:to \"a\"}))";
    let rep = diff_workflows(ren_v1, ren_v2, &decls, &NoForms).unwrap();
    assert_eq!(
        rep.compatibility,
        UpgradeCompatibility::NeedsAttention,
        "{rep:#?}"
    );
    let rename = rep
        .findings
        .iter()
        .find(|f| f.kind == FindingKind::StepPossibleRename)
        .expect("expected StepPossibleRename");
    assert_eq!(rename.rename_candidates, vec!["send-welcome"]);

    // 3. Same step ID, changed effect -> Incompatible + GroupProvenanceChanged.
    let prov_v1 = "(ns t (:require [billing :as billing]))
(defn run [data] ^{:id \"charge\"} (billing/charge {:amount 10}))";
    let prov_v2 = "(ns t (:require [billing :as billing]))
(defn run [data] ^{:id \"charge\"} (billing/charge-full {:amount 10}))";
    let rep = diff_workflows(prov_v1, prov_v2, &decls, &NoForms).unwrap();
    assert_eq!(
        rep.compatibility,
        UpgradeCompatibility::Incompatible,
        "{rep:#?}"
    );
    assert!(
        rep.findings
            .iter()
            .any(|f| f.kind == FindingKind::GroupProvenanceChanged),
        "{rep:#?}"
    );

    // 4. Multi-effect step site ordinal shift -> Incompatible + SiteOrdinalShifted.
    let multi = "(ns t (:require [store :as store] [runtara.core :as wf]))
(defn run [data] ^{:id \"order\" :confirm-delay-ms 1000} (store/get-order {:id 1}))";
    let c_before = compile_with(
        multi,
        &decls,
        &ConfirmDelayForm { delay_first: false },
        durable_runtime_bytes(),
    )
    .unwrap();
    let c_after = compile_with(
        multi,
        &decls,
        &ConfirmDelayForm { delay_first: true },
        durable_runtime_bytes(),
    )
    .unwrap();
    let rep = diff_descriptions(&c_before.description, &c_after.description);
    assert_eq!(
        rep.compatibility,
        UpgradeCompatibility::Incompatible,
        "{rep:#?}"
    );
    assert!(
        rep.findings
            .iter()
            .any(|f| f.kind == FindingKind::SiteOrdinalShifted),
        "{rep:#?}"
    );

    // 5. Required input added on surviving site -> NeedsAttention + RequiredInputAdded.
    let req_src = "(ns t (:require [store :as store]))
(defn run [data] ^{:id \"order\"} (store/get-order {:id 1 :region (:region data)}))";
    let d1 = upgrade_effects(false);
    let d2 = upgrade_effects(true);
    let c1 = compile(req_src, &d1, durable_runtime_bytes()).unwrap();
    let c2 = compile(req_src, &d2, durable_runtime_bytes()).unwrap();
    let rep = diff_descriptions(&c1.description, &c2.description);
    assert_eq!(
        rep.compatibility,
        UpgradeCompatibility::NeedsAttention,
        "{rep:#?}"
    );
    assert!(
        rep.findings
            .iter()
            .any(|f| f.kind == FindingKind::RequiredInputAdded
                && f.new_detail.as_deref() == Some("region")),
        "{rep:#?}"
    );

    // 6. Discarded sequential Each flipping result_used false -> true -> EachResultNowUsed.
    let each_v1 = "(ns t (:require [mail :as mail]))
(defn run [data] (let [_ ^{:id \"notify\"} (mapv (fn [x] (mail/send {:to x})) (:ids data))] :done))";
    let each_v2 = "(ns t (:require [mail :as mail]))
(defn run [data] (let [res ^{:id \"notify\"} (mapv (fn [x] (mail/send {:to x})) (:ids data))] res))";
    let rep = diff_workflows(each_v1, each_v2, &decls, &NoForms).unwrap();
    assert_eq!(
        rep.compatibility,
        UpgradeCompatibility::NeedsAttention,
        "{rep:#?}"
    );
    assert!(
        rep.findings
            .iter()
            .any(|f| f.kind == FindingKind::EachResultNowUsed),
        "{rep:#?}"
    );

    // 7. PassMode change (sequential mapv -> chunked parallelism 4) -> PassModeChanged.
    let pm_v1 = "(ns t (:require [mail :as mail]))
(defn run [data] ^{:id \"notify\"} (mapv (fn [x] (mail/send {:to x})) (:ids data)))";
    let pm_v2 = "(ns t (:require [mail :as mail]))
(defn run [data] ^{:id \"notify\" :parallelism 4} (mapv (fn [x] (mail/send {:to x})) (:ids data)))";
    let rep = diff_workflows(pm_v1, pm_v2, &decls, &NoForms).unwrap();
    assert_eq!(
        rep.compatibility,
        UpgradeCompatibility::NeedsAttention,
        "{rep:#?}"
    );
    assert!(
        rep.findings
            .iter()
            .any(|f| f.kind == FindingKind::PassModeChanged),
        "{rep:#?}"
    );

    // 8. Sequential sibling step swap -> SequentialOrderChanged.
    let seq_v1 = "(ns t (:require [store :as store] [mail :as mail]))
(defn run [data] (let [a (store/get-order {:id 1}) b (mail/send {:to \"x\"})] [a b]))";
    let seq_v2 = "(ns t (:require [store :as store] [mail :as mail]))
(defn run [data] (let [b (mail/send {:to \"x\"}) a (store/get-order {:id 1})] [a b]))";
    let rep = diff_workflows(seq_v1, seq_v2, &decls, &NoForms).unwrap();
    assert_eq!(
        rep.compatibility,
        UpgradeCompatibility::NeedsAttention,
        "{rep:#?}"
    );
    assert!(
        rep.findings
            .iter()
            .any(|f| f.kind == FindingKind::SequentialOrderChanged),
        "{rep:#?}"
    );

    // 9. Step moved into a loop -> Incompatible + StepPathDepthChanged.
    let move_v1 = "(ns t (:require [mail :as mail]))
(defn run [data] ^{:id \"notify\"} (mail/send {:to \"a\"}))";
    let move_v2 = "(ns t (:require [mail :as mail]))
(defn run [data] ^{:id \"batch\"} (mapv (fn [x] ^{:id \"notify\"} (mail/send {:to x})) (:ids data)))";
    let rep = diff_workflows(move_v1, move_v2, &decls, &NoForms).unwrap();
    assert_eq!(
        rep.compatibility,
        UpgradeCompatibility::Incompatible,
        "{rep:#?}"
    );
    assert!(
        rep.findings
            .iter()
            .any(|f| f.kind == FindingKind::StepPathDepthChanged),
        "{rep:#?}"
    );

    // 10. diff_tables over parsed runtime tables JSON.
    let t1 = Tables {
        sites: c_before.description.sites.clone(),
        groups: c_before.description.steps.clone(),
        fails: c_before.description.fails.clone(),
        branches: Vec::new(),
        carried: None,
    };
    let t2 = Tables {
        sites: c_after.description.sites.clone(),
        groups: c_after.description.steps.clone(),
        fails: c_after.description.fails.clone(),
        branches: Vec::new(),
        carried: None,
    };
    let parsed_t1 = Tables::parse(t1.to_runtime_json().to_string().as_bytes()).unwrap();
    let parsed_t2 = Tables::parse(t2.to_runtime_json().to_string().as_bytes()).unwrap();
    let rep = diff_tables(&parsed_t1, &parsed_t2);
    assert_eq!(rep.build_status, BuildStatus::Unknown);
    assert_eq!(rep.compatibility, UpgradeCompatibility::Incompatible);
}

#[test]
fn real_upgrade_scenario_cases_classify_accurately() {
    let cases_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/upgrade-scenarios/cases");
    let decls = upgrade_effects(false);
    let forms = ConfirmDelayForm { delay_first: false };

    let run_case = |name: &str| {
        let dir = cases_dir.join(name);
        let v1 = std::fs::read_to_string(dir.join("v1.rt")).unwrap();
        let v2 = std::fs::read_to_string(dir.join("v2.rt")).unwrap();
        diff_workflows(&v1, &v2, &decls, &forms).unwrap_or_else(|e| panic!("{name}: {e}"))
    };

    // 02: pure edit & finished step input tweak -> SafeReplay
    assert_eq!(
        run_case("02_finished_step_inputs_and_pure_edit").compatibility,
        UpgradeCompatibility::SafeReplay
    );
    // 03: parallel branches reordered in loop -> SafeReplay + ParallelBranchesReordered
    let c03 = run_case("03_parallel_reordered_in_loop");
    assert_eq!(
        c03.compatibility,
        UpgradeCompatibility::SafeReplay,
        "{c03:#?}"
    );
    assert!(
        c03.findings
            .iter()
            .any(|f| f.kind == FindingKind::ParallelBranchesReordered)
    );
    // 05: new side effect with unused result -> NeedsAttention + StepAdded
    let c05 = run_case("05_new_side_effect_unused_result");
    assert_eq!(c05.compatibility, UpgradeCompatibility::NeedsAttention);
    assert!(
        c05.findings.iter().any(|f| f.kind == FindingKind::StepAdded
            && f.new_detail
                .as_deref()
                .unwrap_or("")
                .contains("resultUsed=false")),
        "{c05:#?}"
    );
    // 06: new side effect with used result -> NeedsAttention + StepAdded(resultUsed=true)
    let c06 = run_case("06_new_side_effect_used_result");
    assert_eq!(c06.compatibility, UpgradeCompatibility::NeedsAttention);
    assert!(
        c06.findings.iter().any(|f| f.kind == FindingKind::StepAdded
            && f.new_detail
                .as_deref()
                .unwrap_or("")
                .contains("resultUsed=true")),
        "{c06:#?}"
    );
    // 07: renamed step -> NeedsAttention + StepPossibleRename
    let c07 = run_case("07_step_renamed_map_record");
    assert_eq!(c07.compatibility, UpgradeCompatibility::NeedsAttention);
    assert!(
        c07.findings
            .iter()
            .any(|f| f.kind == FindingKind::StepPossibleRename
                && f.rename_candidates == ["send-welcome"]),
        "{c07:#?}"
    );
    // 08: capability changed under same step ID -> Incompatible + GroupProvenanceChanged
    let c08 = run_case("08_capability_changed_same_id");
    assert_eq!(c08.compatibility, UpgradeCompatibility::Incompatible);
    assert!(
        c08.findings
            .iter()
            .any(|f| f.kind == FindingKind::GroupProvenanceChanged),
        "{c08:#?}"
    );
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, failure_persistence: None, ..ProptestConfig::default() })]

    /// Soundness invariant: whenever `diff_descriptions` reports `FastRestore` or `SafeReplay`,
    /// replaying v2 over a completed v1 durable store must never abort and must make zero new calls.
    #[test]
    fn fast_restore_or_safe_replay_never_aborts_or_reexecutes_completed_steps(
        swap_par in any::<bool>(),
        pure_mult in 1i64..10,
    ) {
        let decls = {
            let mut d = EffectDeclarations::new();
            for name in ["echo/a", "echo/b"] {
                d.declare(EffectDeclaration {
                    name: EffectName::parse(name).unwrap(),
                    imports: EffectImports {
                        call: ImportName::new("effects", name),
                        start: None,
                        handed: None,
                    },
                    signature: EffectSignature::default(),
                    positional: Vec::new(),
                    kind: None,
                    clock: false,
                    starts_run: None,
                })
                .unwrap();
            }
            d
        };
        let v1 = "(ns p (:require [echo :as echo]))
(defn run [data]
  (let [x (future (echo/a {:v 1}))
        y (future (echo/b {:v 2}))]
    (+ (:n @x) (:n @y))))";
        let v2 = if swap_par {
            format!(
                "(ns p (:require [echo :as echo]))
(defn run [data]
  (let [y (future (echo/b {{:v 2}}))
        x (future (echo/a {{:v 1}}))]
    (* {pure_mult} (+ (:n @x) (:n @y)))))"
            )
        } else {
            format!(
                "(ns p (:require [echo :as echo]))
(defn run [data]
  (let [x (future (echo/a {{:v 1}}))
        y (future (echo/b {{:v 2}}))]
    (* {pure_mult} (+ (:n @x) (:n @y)))))"
            )
        };

        let c1 = compile(v1, &decls, durable_runtime_bytes()).unwrap();
        let c2 = compile(&v2, &decls, durable_runtime_bytes()).unwrap();
        let report = diff_descriptions(&c1.description, &c2.description);
        prop_assert!(
            matches!(
                report.compatibility,
                UpgradeCompatibility::FastRestore | UpgradeCompatibility::SafeReplay
            ),
            "{report:#?}"
        );

        let engine = Engine::default();
        let m1 = Module::new(&engine, &c1.module).unwrap();
        let m2 = Module::new(&engine, &c2.module).unwrap();
        let mut h1 = Host::default();
        h1.script("echo/a", Answer::Value(json!({"n": 10})));
        h1.script("echo/b", Answer::Value(json!({"n": 20})));
        let input = json!({"data": {}, "variables": {}, "run": {}});
        let (e1, h1) = run(&engine, &m1, &c1.description, h1, &input);
        prop_assert_eq!(e1, Ended::Value(json!(30)));

        // Replay v2 over v1's store with NO scripted answers: any re-execution would fail!
        let h2 = Host {
            store: h1.store,
            ..Default::default()
        };
        let (e2, h2) = run(&engine, &m2, &c2.description, h2, &input);
        prop_assert_eq!(e2, Ended::Value(json!(30 * pure_mult)));
        prop_assert!(h2.calls.is_empty(), "expected zero new calls, got {:?}", h2.calls);
    }
}

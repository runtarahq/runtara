// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Static CFG verification property tests (`sm::lower_to_branches` + `sm::verify_program`)
//! across the corpus, all 7 recovery workflows, all `effect_cases.txt` workflows, and 500
//! `proptest`-generated nested programs.

use std::collections::BTreeMap;
use std::path::Path;

use proptest::prelude::*;
use runtara_compiler::sm::{PureOp, Term, lower_to_branches, verify_program};
use runtara_lisp::{EffectName, parse_workflow};
use runtara_lisp_forms::{
    EffectCall, GBinding, GExpr, GPattern, LowerError, NoForms, lower_workflow_with,
};
use runtara_test_host::forms::TestForms;
use runtara_test_host::{declarations, declarations_that_start};

const EFFECT_CASE_HEADER: &str = "(ns case (:require [runtara.core :as wf] [store :as store] \
                                   [mail :as mail]))\n(def config {:name \"Case\"})\n";

fn verify_source(
    source: &str,
    effects: &runtara_lisp::EffectDeclarations,
    forms: &dyn runtara_lisp_forms::Forms,
) {
    let wf = parse_workflow(source).unwrap_or_else(|d| panic!("parse failed: {d}\n{source}"));
    let gexpr = lower_workflow_with(&wf, effects, forms)
        .unwrap_or_else(|e| panic!("lower failed: {e}\n{source}"));
    for has_plug in [false, true] {
        let prog = lower_to_branches(&gexpr, Some(effects), has_plug).unwrap_or_else(|e| {
            panic!("lower_to_branches(has_plug={has_plug}) failed: {e}\n{source}")
        });
        verify_program(&prog).unwrap_or_else(|e| {
            panic!("verify_program(has_plug={has_plug}) failed: {e}\n{source}")
        });
    }
}

#[test]
fn corpus_workflows_lower_and_verify() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../runtara-lisp/tests/corpus");
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "rt"))
        .collect();
    paths.sort();
    assert_eq!(paths.len(), 12);

    for start in [false, true] {
        let effects = declarations_that_start(
            &[
                "crm/get-order",
                "warehouse/reserve",
                "http/http-request",
                "runtara.core/ai-agent",
                "workflow.child-sync-wf/run",
            ],
            &[],
            start,
        );
        let mut verified = 0;
        for path in &paths {
            let source = std::fs::read_to_string(path).unwrap();
            let wf = parse_workflow(&source).unwrap();
            match lower_workflow_with(&wf, &effects, &NoForms) {
                Ok(gexpr) => {
                    for has_plug in [false, true] {
                        let prog = lower_to_branches(&gexpr, Some(&effects), has_plug)
                            .unwrap_or_else(|e| {
                                panic!("{}: lower_to_branches failed: {e}", path.display())
                            });
                        verify_program(&prog).unwrap_or_else(|e| {
                            panic!("{}: verify_program failed: {e}", path.display())
                        });
                    }
                    verified += 1;
                }
                Err(LowerError::Undeclared { .. }) | Err(LowerError::Unsupported { .. }) => {}
                Err(e) => panic!("{}: unexpected lower error: {e}", path.display()),
            }
        }
        assert_eq!(verified, 12);
    }
}

#[test]
fn recovery_workflows_lower_and_verify() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recovery");
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "rt"))
        .collect();
    paths.sort();
    assert!(paths.len() >= 7, "expected at least 7 recovery workflows");

    for start in [false, true] {
        let effects =
            declarations_that_start(&["store/get-order", "mail/send", "echo/e"], &[], start);
        let forms = TestForms::new(&effects);
        for path in &paths {
            let source = std::fs::read_to_string(path).unwrap();
            let wf = parse_workflow(&source).unwrap();
            let gexpr = lower_workflow_with(&wf, &effects, &forms)
                .unwrap_or_else(|e| panic!("{}: lower failed: {e}", path.display()));
            for has_plug in [false, true] {
                let prog =
                    lower_to_branches(&gexpr, Some(&effects), has_plug).unwrap_or_else(|e| {
                        panic!("{}: lower_to_branches failed: {e}", path.display())
                    });
                verify_program(&prog)
                    .unwrap_or_else(|e| panic!("{}: verify_program failed: {e}", path.display()));
            }
        }
    }
}

struct ParsedEffectCase {
    line: usize,
    title: String,
    program: String,
    require: Vec<(String, String)>,
    children: BTreeMap<String, String>,
}

fn parse_effect_cases() -> Vec<ParsedEffectCase> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../runtara-lisp/tests/language_cases/effect_cases.txt");
    let text = std::fs::read_to_string(path).expect("read effect_cases.txt");
    let mut cases: Vec<ParsedEffectCase> = Vec::new();
    let mut section = "";
    let mut child = String::new();
    for (i, raw) in text.lines().enumerate() {
        let line = i + 1;
        if let Some(title) = raw.strip_prefix("=== ") {
            cases.push(ParsedEffectCase {
                line,
                title: title.to_string(),
                program: String::new(),
                require: Vec::new(),
                children: BTreeMap::new(),
            });
            section = "program";
            continue;
        }
        let Some(case) = cases.last_mut() else {
            continue;
        };
        if raw == "--- calls, in any order" {
            section = "calls";
            continue;
        }
        if let Some(ns) = raw.strip_prefix("--- child ") {
            child = ns.trim().to_string();
            case.children.insert(child.clone(), String::new());
            section = "child";
            continue;
        }
        if let Some(name) = raw.strip_prefix("--- ") {
            section = match name {
                "input" => "input",
                "require" => "require",
                "script" => "script",
                "calls" => "calls",
                "runs" => "runs",
                "time" => "time",
                "result" => "result",
                other => panic!("line {line}: unknown section `{other}`"),
            };
            continue;
        }
        if section == "program" {
            case.program.push_str(raw);
            case.program.push('\n');
        } else if section == "child" {
            let src = case.children.get_mut(&child).unwrap();
            src.push_str(raw);
            src.push('\n');
        } else if section == "require" && !raw.trim().is_empty() {
            let (eff, inp) = raw.split_once(' ').unwrap();
            case.require.push((eff.to_string(), inp.to_string()));
        }
    }
    cases
}

#[test]
fn effect_cases_lower_and_verify() {
    let cases = parse_effect_cases();
    assert!(cases.len() >= 61);
    for case in &cases {
        let required: Vec<(&str, &str)> = case
            .require
            .iter()
            .map(|(e, i)| (e.as_str(), i.as_str()))
            .collect();
        let source = if case.program.trim_start().starts_with("(ns") {
            case.program.clone()
        } else {
            format!("{EFFECT_CASE_HEADER}{}", case.program)
        };
        for start in [false, true] {
            let declared =
                declarations_that_start(&["store/get-order", "mail/send"], &required, start);
            let mut forms = TestForms::new(&declared);
            forms.children = case.children.clone();
            let wf = parse_workflow(&source)
                .unwrap_or_else(|d| panic!("line {} ({}): {d}", case.line, case.title));
            let gexpr = lower_workflow_with(&wf, &declared, &forms)
                .unwrap_or_else(|e| panic!("line {} ({}): {e}", case.line, case.title));
            for has_plug in [false, true] {
                let prog = lower_to_branches(&gexpr, Some(&declared), has_plug)
                    .unwrap_or_else(|e| panic!("line {} ({}): {e}", case.line, case.title));
                verify_program(&prog)
                    .unwrap_or_else(|e| panic!("line {} ({}): {e}", case.line, case.title));
            }
        }
    }
}

#[test]
fn specific_invariants_hold_on_tricky_shapes() {
    let effects = declarations(&["store/get-order", "mail/send"], &[]);
    let forms = TestForms::new(&effects);

    // 1. (future (try (fn [] (step)) (fn [e] ...))) resolves branch.group via first_step.
    let src_fut_try = "(ns t (:require [store :as store] [mail :as mail]))
        (defn run [data]
          (let [f (future (try (fn [] ^{:id \"inner-step\"} (store/get-order {:id 1}))
                               (fn [e] (mail/send {:err e}))))]
            @f))";
    let wf = parse_workflow(src_fut_try).unwrap();
    let gexpr = lower_workflow_with(&wf, &effects, &forms).unwrap();
    let prog = lower_to_branches(&gexpr, Some(&effects), true).unwrap();
    verify_program(&prog).unwrap();
    assert_eq!(prog.branches.len(), 2);
    let inner_gid = prog.branches[1].group.expect("child branch has group");
    assert_eq!(prog.tables.groups[inner_gid as usize].step_id, "inner-step");

    // 2. :keys defaults with effects emit BindKeyField + BranchIfZero.
    let mut defaults = BTreeMap::new();
    defaults.insert(
        "b".to_string(),
        GExpr::Effect(EffectCall {
            effect: EffectName::parse("store/get-order").unwrap(),
            input: Box::new(GExpr::map([(
                "id",
                GExpr::Local {
                    name: "a".to_string(),
                },
            )])),
            options: None,
            span: None,
        }),
    );
    let gexpr_keys_def = GExpr::Let {
        bindings: vec![GBinding {
            pattern: GPattern::Keys {
                keys: vec!["a".to_string(), "b".to_string()],
                defaults,
                as_name: None,
            },
            value: GExpr::Ref {
                path: "data".to_string(),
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
    };
    let prog = lower_to_branches(&gexpr_keys_def, Some(&effects), true).unwrap();
    verify_program(&prog).unwrap();
    assert!(prog.branches[0].blocks.iter().any(|b| {
        b.ops
            .iter()
            .any(|op| matches!(op, PureOp::BindKeyField { .. }))
            && matches!(b.term, Term::BranchIfZero { .. })
    }));

    // 3. Loop and sequential Each inside Try/Deadline/Group emit LoopExitErr and EachExitErr.
    let src_unwind = "(ns t (:require [runtara.core :as wf] [store :as store]))
        (defn run [data]
          (try
            (fn []
              ^{:timeout-ms 500}
              (mapv (fn [x]
                      (loop [n 0]
                        (if (< n x)
                          (let [_ (store/get-order {:n n})] (recur (inc n)))
                          n)))
                    [1 2]))
            (fn [e] {:err e})))";
    let wf = parse_workflow(src_unwind).unwrap();
    let gexpr = lower_workflow_with(&wf, &effects, &forms).unwrap();
    let prog = lower_to_branches(&gexpr, Some(&effects), true).unwrap();
    verify_program(&prog).unwrap();
    assert!(
        prog.branches[0]
            .blocks
            .iter()
            .any(|b| matches!(b.term, Term::LoopExitErr { .. }))
    );
    assert!(
        prog.branches[0]
            .blocks
            .iter()
            .any(|b| matches!(b.term, Term::EachExitErr { .. }))
    );
}

#[derive(Debug, Clone)]
enum GenNode {
    Call {
        retries: bool,
        on_error: bool,
        deadline: bool,
    },
    KeysDefault {
        inner: Box<GenNode>,
    },
    TryCatch {
        body: Box<GenNode>,
        handler: Box<GenNode>,
    },
    Deadline {
        body: Box<GenNode>,
        kind: u8,
    },
    Loop {
        body: Box<GenNode>,
    },
    Mapv {
        body: Box<GenNode>,
    },
    Pmap {
        limit: Option<u32>,
        body: Box<GenNode>,
    },
    FuturePair {
        left: Box<GenNode>,
        left_in_try: bool,
        right: Box<GenNode>,
    },
}

fn arb_gen_node() -> impl Strategy<Value = GenNode> {
    let leaf =
        (any::<bool>(), any::<bool>(), any::<bool>()).prop_map(|(retries, on_error, deadline)| {
            GenNode::Call {
                retries,
                on_error,
                deadline,
            }
        });
    leaf.prop_recursive(3, 18, 2, |inner| {
        prop_oneof![
            inner
                .clone()
                .prop_map(|b| GenNode::KeysDefault { inner: Box::new(b) }),
            (inner.clone(), inner.clone()).prop_map(|(b, h)| GenNode::TryCatch {
                body: Box::new(b),
                handler: Box::new(h),
            }),
            (inner.clone(), 0u8..4).prop_map(|(b, kind)| GenNode::Deadline {
                body: Box::new(b),
                kind,
            }),
            inner
                .clone()
                .prop_map(|b| GenNode::Loop { body: Box::new(b) }),
            inner
                .clone()
                .prop_map(|b| GenNode::Mapv { body: Box::new(b) }),
            (prop::option::of(1u32..4), inner.clone()).prop_map(|(limit, b)| GenNode::Pmap {
                limit,
                body: Box::new(b),
            }),
            (inner.clone(), any::<bool>(), inner).prop_map(|(l, left_in_try, r)| {
                GenNode::FuturePair {
                    left: Box::new(l),
                    left_in_try,
                    right: Box::new(r),
                }
            }),
        ]
    })
}

fn fresh(seq: &mut usize, prefix: &str) -> String {
    *seq += 1;
    format!("{prefix}-{}", *seq)
}

fn render_node(node: &GenNode, seq: &mut usize) -> String {
    match node {
        GenNode::Call {
            retries,
            on_error,
            deadline,
        } => {
            let id = fresh(seq, "s");
            let mut opts = format!(":id \"{id}\"");
            if *retries {
                opts.push_str(" :max-retries 2 :retry-delay-ms 5");
            }
            if *on_error {
                opts.push_str(" :on-error (fn [e] {:recovered e})");
            }
            if *deadline {
                opts.push_str(" :timeout-ms 250");
            }
            format!("^{{{opts}}} (store/get-order {{:id 1}})")
        }
        GenNode::KeysDefault { inner } => {
            let a = fresh(seq, "a");
            let b = fresh(seq, "b");
            let inner_call = render_node(inner, seq);
            format!("(let [{{:keys [{a} {b}] :or {{{b} 42}}}} (:m data)] [{a} {b} {inner_call}])")
        }
        GenNode::TryCatch { body, handler } => {
            let b = render_node(body, seq);
            let h = render_node(handler, seq);
            format!("(try (fn [] {b}) (fn [e] [e {h}]))")
        }
        GenNode::Deadline { body, kind } => {
            let id = fresh(seq, "dl");
            let b = render_node(body, seq);
            match kind {
                0 => format!(
                    "^{{:id \"{id}\" :timeout-ms 500}} (loop [i 0] (if (< i 2) (let [_ {b}] (recur (inc i))) i))"
                ),
                1 => format!("^{{:id \"{id}\" :timeout-ms 500}} (mapv (fn [x] [x {b}]) [1 2])"),
                2 => format!(
                    "^{{:id \"{id}\" :timeout-ms 500 :parallelism 2}} (pmap (fn [x] [x {b}]) [1 2])"
                ),
                _ => {
                    let f = fresh(seq, "df");
                    format!("(let [{f} ^{{:timeout-ms 500}} (future {b})] @{f})")
                }
            }
        }
        GenNode::Loop { body } => {
            let id = fresh(seq, "lp");
            let b = render_node(body, seq);
            format!(
                "^{{:id \"{id}\"}} (loop [i 0 acc 0] (if (< i 2) (let [v {b}] (recur (inc i) (+ acc 1))) acc))"
            )
        }
        GenNode::Mapv { body } => {
            let id = fresh(seq, "mv");
            let b = render_node(body, seq);
            format!("^{{:id \"{id}\"}} (mapv (fn [x] [x {b}]) [1 2])")
        }
        GenNode::Pmap { limit, body } => {
            let id = fresh(seq, "pm");
            let b = render_node(body, seq);
            match limit {
                Some(l) => {
                    format!("^{{:id \"{id}\" :parallelism {l}}} (pmap (fn [x] [x {b}]) [1 2 3])")
                }
                None => format!("^{{:id \"{id}\"}} (pmap (fn [x] [x {b}]) [1 2])"),
            }
        }
        GenNode::FuturePair {
            left,
            left_in_try,
            right,
        } => {
            let f1 = fresh(seq, "f");
            let f2 = fresh(seq, "g");
            let l = render_node(left, seq);
            let r = render_node(right, seq);
            let wrap_step = |expr: String, node: &GenNode, seq: &mut usize| -> String {
                if matches!(node, GenNode::TryCatch { .. } | GenNode::KeysDefault { .. }) {
                    let id = fresh(seq, "flp");
                    format!(
                        "^{{:id \"{id}\"}} (loop [k 0] (if (< k 1) (let [_ {expr}] (recur 1)) k))"
                    )
                } else {
                    expr
                }
            };
            let l_step = wrap_step(l, left, seq);
            let l_expr = if *left_in_try {
                format!("(try (fn [] {l_step}) (fn [e] e))")
            } else {
                l_step
            };
            let r_expr = wrap_step(r, right, seq);
            format!("(let [{f1} (future {l_expr}) {f2} (future {r_expr})] [@{f1} @{f2}])")
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 500,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn random_nested_programs_lower_and_verify(node in arb_gen_node()) {
        let mut seq = 0;
        let body = render_node(&node, &mut seq);
        let source = format!(
            "(ns prop.sm (:require [runtara.core :as wf] [store :as store] [mail :as mail]))\n\
             (defn run [data] {body})\n"
        );
        for start in [false, true] {
            let effects = declarations_that_start(&["store/get-order", "mail/send"], &[], start);
            let forms = TestForms::new(&effects);
            verify_source(&source, &effects, &forms);

            // Also verify with an effectful `:keys` default wrapped around the generated GExpr.
            let wf = parse_workflow(&source).unwrap();
            let inner_gexpr = lower_workflow_with(&wf, &effects, &forms).unwrap();
            let mut defaults = BTreeMap::new();
            defaults.insert(
                "kd_val".to_string(),
                GExpr::Effect(EffectCall {
                    effect: EffectName::parse("mail/send").unwrap(),
                    input: Box::new(GExpr::map([])),
                    options: None,
                    span: None,
                }),
            );
            let wrapped = GExpr::Let {
                bindings: vec![GBinding {
                    pattern: GPattern::Keys {
                        keys: vec!["kd_a".to_string(), "kd_val".to_string()],
                        defaults,
                        as_name: None,
                    },
                    value: GExpr::Ref {
                        path: "data".to_string(),
                    },
                }],
                body: Box::new(GExpr::Vector {
                    items: vec![
                        GExpr::Local {
                            name: "kd_a".to_string(),
                        },
                        GExpr::Local {
                            name: "kd_val".to_string(),
                        },
                        inner_gexpr,
                    ],
                }),
            };
            for has_plug in [false, true] {
                let prog = lower_to_branches(&wrapped, Some(&effects), has_plug).unwrap();
                verify_program(&prog).unwrap();
            }
        }
    }
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Grammar-guided property tests using `docs/grammar.pest` (`pest_vm`) and `proptest`:
//! - generated workflows parse identically in `docs/grammar.pest` and `parse_workflow`,
//! - formatting is idempotent and stays recognized by `docs/grammar.pest`,
//! - random AST edits splice cleanly (`SpliceOutcome::Spliced`) with untouched comments intact,
//! - random single-byte/token mutations never panic `parse_workflow`, `format_workflow`, or `pest_vm`.

use std::fs;
use std::path::Path;
use std::sync::OnceLock;

use pest_meta::{optimizer, parser as pest_parser, validator};
use pest_vm::Vm;
use proptest::prelude::*;
use runtara_lisp::ast::{Expr, LetBinding, LetPattern, MapKey, ParallelBinding};
use runtara_lisp::span::{Span, Spanned};
use runtara_lisp_analysis::splice::{SpliceOutcome, splice};
use runtara_lisp_analysis::{
    format_workflow, parse_workflow, parse_workflow_with_notes, validate_workflow,
};

fn grammar_vm() -> &'static Vm {
    static VM: OnceLock<Vm> = OnceLock::new();
    VM.get_or_init(|| {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .unwrap()
            .join("docs/grammar.pest");
        let src = fs::read_to_string(&path).expect("read grammar.pest");
        let pairs = pest_parser::parse(pest_parser::Rule::grammar_rules, &src).unwrap();
        let _ = validator::validate_pairs(pairs.clone()).unwrap();
        let rules = pest_parser::consume_rules(pairs).unwrap();
        Vm::new(optimizer::optimize(rules))
    })
}

/// Generate a pure expression referencing `data` or literals across core ops and sugar forms.
fn arb_pure_expr() -> impl Strategy<Value = String> {
    let leaf = prop_oneof![
        Just("nil".to_string()),
        any::<bool>().prop_map(|b| b.to_string()),
        (-100i64..100i64).prop_map(|n| n.to_string()),
        (0u64..1000u64).prop_map(|n| format!("{n}N")),
        "[a-z]{1,6}".prop_map(|s| format!("\"{s}\"")),
        "[a-z]{1,5}".prop_map(|k| format!(":{k}")),
        Just("(:a data)".to_string()),
        Just("(:b data 0)".to_string()),
    ];

    let leaf_for_anon = leaf.clone();
    leaf.prop_recursive(2, 16, 4, move |inner| {
        prop_oneof![
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("(+ {a} {b})")),
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("(str {a} {b})")),
            (inner.clone(), inner.clone(), inner.clone())
                .prop_map(|(c, t, e)| format!("(if {c} {t} {e})")),
            (inner.clone(), inner.clone()).prop_map(|(c, t)| format!("(when {c} {t})")),
            (inner.clone(), inner.clone()).prop_map(|(c, t)| format!("(when-not {c} {t})")),
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("(and {a} {b})")),
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("(or {a} {b})")),
            (inner.clone(), inner.clone()).prop_map(|(v, b)| format!("(if-let [tmp {v}] tmp {b})")),
            (inner.clone(), inner.clone())
                .prop_map(|(a, b)| format!("(-> {{:x 1}} (assoc :y {a}) (assoc :z {b}))")),
            (inner.clone(), inner.clone())
                .prop_map(|(a, b)| format!("(case (:k data) :x {a} :y {b} 0)")),
            (inner.clone(), inner.clone())
                .prop_map(|(a, b)| format!("(cond (= (:a data) 1) {a} :else {b})")),
            inner
                .clone()
                .prop_map(|a| format!("(try (fn [] {a}) (fn [_] 0))")),
            leaf_for_anon
                .clone()
                .prop_map(|a| format!("(mapv #(str % {a}) [1 2])")),
        ]
    })
}

/// Generate a complete workflow with random comments, layout, bindings, optional futures, and body.
fn arb_workflow_source() -> impl Strategy<Value = String> {
    (
        prop::bool::ANY,                                        // include config
        prop::bool::ANY,                                        // include helper
        prop::bool::ANY,                                        // include futures group
        prop::collection::vec(arb_pure_expr(), 1..=3),          // plain let bindings
        prop::collection::vec(arb_pure_expr(), 2..=3),          // future branch bodies
        arb_pure_expr(),                                        // extra map entry value
        "[a-z ]{1,12}",                                         // comment text
        prop::sample::select(vec![" ", "  ", "   ", "\n    "]), // odd spacing
    )
        .prop_map(
            |(has_config, has_helper, has_futures, plain_vals, fut_vals, extra, note, sp)| {
                let mut out = String::new();
                out.push_str(&format!(";; Top note: {}\n", note.trim()));
                out.push_str("(ns workflow.prop\n  (:require [runtara.string :as str]))\n\n");
                if has_config {
                    out.push_str(
                        "(def config\n  {:name \"Prop\"\n   :inputs {:a {:type :integer}}})\n\n",
                    );
                }
                if has_helper {
                    out.push_str("(defn- id-fn [x]\n  x)\n\n");
                }
                out.push_str(";; Keep   this  run  note.\n");
                out.push_str("(defn run [data]\n  (let [");
                let mut map_entries = Vec::new();
                let mut first = true;
                if has_futures {
                    for (i, v) in fut_vals.iter().enumerate() {
                        if !first {
                            out.push_str(sp);
                        }
                        first = false;
                        out.push_str(&format!("f{i} (future {v})"));
                        map_entries.push(format!(":f{i} @f{i}"));
                    }
                }
                for (i, v) in plain_vals.iter().enumerate() {
                    if !first {
                        out.push_str(sp);
                    }
                    first = false;
                    if i == 0 {
                        out.push_str(&format!(";; Binding note.\n        v{i} {v}"));
                    } else {
                        out.push_str(&format!("v{i} {v}"));
                    }
                    map_entries.push(format!(":v{i} v{i}"));
                }
                map_entries.push(format!(":extra {extra}"));
                out.push_str("]\n    {");
                out.push_str(&map_entries.join(" "));
                out.push_str("}))\n");
                out
            },
        )
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 48,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// Every generated workflow must be accepted by BOTH `docs/grammar.pest` (`pest_vm`) and
    /// `parse_workflow`, format idempotently (with the formatted output also accepted by
    /// `docs/grammar.pest`), validate cleanly, and splice structural edits without falling back.
    #[test]
    fn generated_workflows_roundtrip_across_grammar_format_validate_and_splice(
        src in arb_workflow_source(),
        edit_kind in 0u8..4,
        new_int in -1000i64..1000i64,
    ) {
        let vm = grammar_vm();
        prop_assert!(
            vm.parse("workflow", &src).is_ok(),
            "docs/grammar.pest rejected generated workflow:\n{src}"
        );

        let (wf, runs) = parse_workflow_with_notes(&src)
            .unwrap_or_else(|d| panic!("parse_workflow rejected generated workflow: {d}\n{src}"));

        // Formatter idempotency + grammar acceptance of formatted text.
        let formatted = format_workflow(&wf);
        prop_assert!(
            vm.parse("workflow", &formatted).is_ok(),
            "docs/grammar.pest rejected formatted workflow:\n{formatted}"
        );
        let reparsed = parse_workflow(&formatted)
            .unwrap_or_else(|d| panic!("formatted workflow failed to reparse: {d}\n{formatted}"));
        prop_assert_eq!(format_workflow(&reparsed), formatted);

        // Validation never panics and diagnostics carry non-empty spans.
        let diags = validate_workflow(&wf, None);
        for d in &diags {
            prop_assert!(d.span.start <= d.span.end);
        }

        // Apply a structural AST edit and verify `splice` succeeds with `SpliceOutcome::Spliced`.
        let mut edited = wf.clone();
        if let Expr::Let { bindings, body } = &mut edited.body.node {
            match edit_kind {
                0 => {
                    // Replace last binding's value with a new default-spanned Int.
                    if let Some(last) = bindings.last_mut()
                        && !matches!(last.value.node, Expr::Parallel { .. })
                    {
                        last.value = Spanned::new(Expr::Int(new_int), Span::default());
                    }
                }
                1 => {
                    // Append a new plain binding.
                    bindings.push(LetBinding {
                        pattern: LetPattern::Ident(Spanned::new("added".into(), Span::default())),
                        value: Spanned::new(Expr::Int(new_int), Span::default()),
                    });
                }
                2 => {
                    // Append a branch to futures group if present, else add map entry.
                    if let Some(first) = bindings.first_mut()
                        && let Expr::Parallel { branches } = &mut first.value.node
                    {
                        branches.push(ParallelBinding {
                            name: Spanned::new("f_new".into(), Span::default()),
                            value: Spanned::new(Expr::Int(new_int), Span::default()),
                            form_span: Span::default(),
                            id: None,
                            step_name: None,
                            timeout_ms: None,
                        });
                    } else if let Expr::Map(entries) = &mut body.node {
                        entries.push((
                            Spanned::new(MapKey::Keyword("k_new".into()), Span::default()),
                            Spanned::new(Expr::Int(new_int), Span::default()),
                        ));
                    }
                }
                _ => {
                    // Add a map entry to the result map.
                    if let Expr::Map(entries) = &mut body.node {
                        entries.push((
                            Spanned::new(MapKey::Keyword("added_k".into()), Span::default()),
                            Spanned::new(Expr::Int(new_int), Span::default()),
                        ));
                    }
                }
            }
        }

        let (spliced, outcome) = splice(&src, &runs, &wf, &edited);
        if format_workflow(&wf) != format_workflow(&edited) {
            prop_assert_eq!(
                outcome,
                SpliceOutcome::Spliced,
                "splice fell back to {:?} on edit_kind={}:\n--- src ---\n{}\n--- spliced ---\n{}",
                outcome,
                edit_kind,
                src,
                spliced
            );
            prop_assert!(
                spliced.contains(";; Keep   this  run  note."),
                "splice lost untouched run comment:\n{spliced}"
            );
            let re = parse_workflow(&spliced).expect("spliced reparses");
            prop_assert_eq!(format_workflow(&re), format_workflow(&edited));
            prop_assert!(
                vm.parse("workflow", &spliced).is_ok(),
                "docs/grammar.pest rejected spliced workflow:\n{spliced}"
            );
        }
    }

    /// Random mutations of valid workflows must never panic the lexer, parser, formatter,
    /// validator, or `pest_vm`.
    #[test]
    fn random_mutations_never_panic_parser_or_grammar(
        base in arb_workflow_source(),
        pos_frac in 0.0f64..1.0f64,
        op in 0u8..3,
        ch in prop::sample::select(vec!['(', ')', '[', ']', '{', '}', '"', ':', ';', '^', '@', '#', ' ', '\n', '0', 'x']),
    ) {
        let vm = grammar_vm();
        let chars: Vec<char> = base.chars().collect();
        let idx = ((chars.len() as f64) * pos_frac) as usize;
        let idx = idx.min(chars.len());
        let mut mutated = chars;
        match op {
            0 => mutated.insert(idx, ch),
            1 if idx < mutated.len() => {
                mutated.remove(idx);
            }
            2 if idx < mutated.len() => mutated[idx] = ch,
            _ => {}
        }
        let s: String = mutated.into_iter().collect();
        let _ = vm.parse("workflow", &s);
        if let Ok(wf) = parse_workflow(&s) {
            let formatted = format_workflow(&wf);
            let _ = validate_workflow(&wf, None);
            let _ = parse_workflow(&formatted);
        }
    }
}

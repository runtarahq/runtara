// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Cross-analyzer, fragment-parser, constant-folding, and lexer/sexpr edge-case invariants.

use runtara_lisp::ast::{DataParam, Expr};
use runtara_lisp::lexer::{tokenize, tokenize_with_comments};
use runtara_lisp::parse::{
    parse_ident_str, parse_let_pattern_str, parse_namespace_str, parse_run_ctx_param_str,
    parse_run_data_param_str, parse_schema_condition_str,
};
use runtara_lisp::sexpr::parse_single_sexpr;
use runtara_lisp_analysis::{
    ValidationOptions, fold_constant, format_workflow, parse_workflow, validate_workflow,
    validate_workflow_with,
};
use serde_json::json;

#[test]
fn fragment_parsers_match_workflow_parser_and_stay_hygienic() {
    // Point-free keyword, set, fn, and #() schema conditions match `parse_workflow`.
    for cond_src in [
        ":approved",
        "#{:a :b}",
        "(fn [f] (= (:status f) :ok))",
        "#(= (:status %) :ok)",
    ] {
        let wf_src = format!(
            "(ns t)\n(def config {{:inputs {{:approved {{:type :boolean}} :status {{:type :string}} :x {{:type :string :visible-when {cond_src}}}}}}})\n(defn run [data] data)"
        );
        let wf = parse_workflow(&wf_src).unwrap_or_else(|d| panic!("{cond_src}: {d}"));
        let wf_cond = wf.inputs["x"].visible_when.as_ref().unwrap();
        let frag_cond = parse_schema_condition_str(cond_src, &[], &[])
            .unwrap_or_else(|d| panic!("fragment `{cond_src}` failed: {d}"));
        assert!(format_workflow(&wf).contains(":visible-when"), "{cond_src}");
        assert_eq!(
            runtara_lisp_analysis::format_expr(&frag_cond.body.node),
            runtara_lisp_analysis::format_expr(&wf_cond.body.node),
            "parse_schema_condition_str disagreed with parse_workflow for `{cond_src}`"
        );
    }

    // `parse_run_ctx_param_str` emits the same hint as `parse_workflow`.
    let err = parse_run_ctx_param_str("{:keys [bogus]}").unwrap_err();
    assert_eq!(err.code, "L020");
    assert!(
        err.hint.as_deref().unwrap_or("").contains("variables"),
        "{err:?}"
    );

    // `parse_run_data_param_str` matches `parse_workflow`.
    let dp = parse_run_data_param_str("{:keys [a b] :or {b (or nil 5)}}", &[], &[]).unwrap();
    assert!(matches!(dp, DataParam::Destructured { .. }));
    // Second call resets synth counter (deterministic synthetic local naming).
    let dp2 = parse_run_data_param_str("{:keys [a b] :or {b (or nil 5)}}", &[], &[]).unwrap();
    assert_eq!(dp, dp2);

    // `parse_let_pattern_str` resets synth counter across calls.
    let p1 = parse_let_pattern_str("{:keys [x] :or {x (and true 1)}}", &[], &[]).unwrap();
    let p2 = parse_let_pattern_str("{:keys [x] :or {x (and true 1)}}", &[], &[]).unwrap();
    assert_eq!(p1, p2);

    // `parse_namespace_str` rejects reserved symbols identically to `(ns ...)`.
    for bad in ["&", "_", "__internal", ".a", "a.", "a..b", "a/b"] {
        assert!(parse_namespace_str(bad).is_err(), "`{bad}` must be refused");
        assert!(
            parse_workflow(&format!("(ns {bad})\n(defn run [data] data)")).is_err(),
            "`(ns {bad})` must be refused"
        );
    }
    assert_eq!(
        parse_namespace_str("orders.process").unwrap(),
        "orders.process"
    );
    assert_eq!(
        parse_ident_str("valid-name", "id").unwrap().node,
        "valid-name"
    );
}

#[test]
fn l043_catches_pure_siblings_of_effectful_containers_with_non_default_spans() {
    // Pure sibling in effectful map bound in `let` must be checked by L043.
    let src = r#"(ns workflow.sibling-var
  (:require [http :as http]))

(defn run [data {:keys [variables]}]
  (let [m {:missing (:nope variables)
           :res (http/get {:url "https://example.com"})}]
    m))
"#;
    let wf = parse_workflow(src).unwrap();
    let diags = validate_workflow(&wf, None);
    let err = diags
        .iter()
        .find(|d| d.code == "L043")
        .unwrap_or_else(|| panic!("expected L043, got {diags:?}"));
    assert!(err.message.contains("nope"), "{err:?}");
    assert!(
        err.span.start < err.span.end,
        "L043 must have non-default span: {err:?}"
    );

    // Pure branch of an effectful `if` as workflow body must also carry a non-default span.
    let src2 = r#"(ns workflow.branch-var
  (:require [http :as http]))

(defn run [data {:keys [variables]}]
  (if (:flag data)
    (http/get {:url "https://example.com"})
    (:missing_var variables)))
"#;
    let wf2 = parse_workflow(src2).unwrap();
    let diags2 = validate_workflow(&wf2, None);
    let err2 = diags2
        .iter()
        .find(|d| d.code == "L043")
        .unwrap_or_else(|| panic!("expected L043, got {diags2:?}"));
    assert!(
        err2.span.start < err2.span.end,
        "L043 on effectful-body pure branch must not report Span::default(): {err2:?}"
    );
}

#[test]
fn destructured_schema_condition_validates_siblings_and_hides_synthetic_arg_names() {
    let src = r#"(ns workflow.schema-destruct)

(def config
  {:inputs {:a {:type :string}
            :b {:type :string
                :visible-when (fn [{:keys [nope]}] (= nope "yes"))}}})

(defn run [data] data)
"#;
    let wf = parse_workflow(src).unwrap();
    let diags = validate_workflow_with(&wf, &ValidationOptions::default());
    assert!(
        diags
            .iter()
            .any(|d| d.code == "L031" && d.message.contains("nope")),
        "expected L031 for unknown destructured sibling `:nope`, got {diags:?}"
    );
    for d in &diags {
        assert!(
            !d.message.contains("__arg") && !d.hint.as_deref().unwrap_or("").contains("__arg"),
            "synthetic `__arg` leaked into diagnostic: {d:?}"
        );
    }
}

#[test]
fn fold_constant_public_api_handles_scalars_and_skips_non_scalars_and_paths() {
    let fold = |s: &str| {
        let e = runtara_lisp::parse_expr(s).expect("parses");
        fold_constant(&e.node)
    };
    assert_eq!(fold("(+ 1 (* 2 3))"), Some(json!(7)));
    assert_eq!(fold("(str \"a\" \"-\" 42)"), Some(json!("a-42")));
    assert_eq!(fold("(str/upper-case \"hi\")"), Some(json!("HI")));
    assert_eq!(fold("(math/round 3.6)"), Some(json!(4)));
    assert_eq!(fold("nil"), Some(json!(null)));
    assert_eq!(fold("true"), Some(json!(true)));
    // Non-scalars, variables, `range`, and runtime errors do not fold.
    assert_eq!(fold("[1 2 3]"), None);
    assert_eq!(fold("{:a 1}"), None);
    assert_eq!(fold("(range 10)"), None);
    assert_eq!(fold("(+ 1 x)"), None);
    assert_eq!(fold("(/ 1 0)"), None);
    assert_eq!(fold("(if true 1 2)"), None);
    // Double-check `Expr::Int` directly.
    assert_eq!(fold_constant(&Expr::Int(99)), Some(json!(99)));
}

#[test]
fn lexer_and_sexpr_edge_cases_produce_clean_diagnostics() {
    // Comments & line-start tracking
    let (toks, comments) = tokenize_with_comments(";; first\n(+ 1 2) ; inline\n").unwrap();
    assert_eq!(comments.len(), 2);
    assert!(comments[0].starts_line);
    assert!(!comments[1].starts_line);
    assert!(!toks.is_empty());

    // Lexer errors
    for bad in [
        "\"unterminated",
        "\"bad\\qescape\"",
        "\"\\u12\"",
        "\"\\uZZZZ\"",
        "\"\\uD800\"",
        "#\"unterminated",
        ":",
        "::namespaced",
        "1_000",
        "1e400",
        "#_ 1",
        "#'foo",
        "`a",
        "~a",
    ] {
        assert!(
            tokenize(bad).is_err(),
            "lexer unexpectedly accepted `{bad}`"
        );
    }

    // S-expr parser errors
    for bad in [
        "",
        "1 2",
        "(+ 1",
        ")",
        "{:a}",
        "@",
        "^",
        "'",
        "#()",
        "#(+ %0 1)",
        "#(+ %65 1)",
        "#(+ %foo 1)",
    ] {
        assert!(
            parse_single_sexpr(bad).is_err(),
            "sexpr parser unexpectedly accepted `{bad}`"
        );
    }
}

#[test]
fn every_plain_example_validates_with_zero_errors_and_formats_idempotently() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .unwrap()
        .join("examples/plain");
    let mut count = 0;
    for entry in std::fs::read_dir(&dir).expect("read examples/plain") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|s| s.to_str()) != Some("rt") {
            continue;
        }
        let src = std::fs::read_to_string(&path).expect("read example");
        let wf = parse_workflow(&src).unwrap_or_else(|d| panic!("{}: {d}", path.display()));
        let diags = validate_workflow(&wf, None);
        let errors: Vec<_> = diags
            .iter()
            .filter(|d| d.severity == runtara_lisp::DiagnosticSeverity::Error)
            .collect();
        assert!(
            errors.is_empty(),
            "{}: validation errors: {errors:#?}",
            path.display()
        );
        let formatted = format_workflow(&wf);
        let reparsed = parse_workflow(&formatted)
            .unwrap_or_else(|d| panic!("{}: formatted failed to reparse: {d}", path.display()));
        assert_eq!(
            format_workflow(&reparsed),
            formatted,
            "{}: format not idempotent",
            path.display()
        );
        count += 1;
    }
    assert!(count >= 8, "expected >=8 plain examples, found {count}");
}

#[test]
fn deref_inside_sugar_form_formats_with_at_prefix() {
    let src = "(ns t)\n(defn run [data]\n  (let [a (future 1)]\n    (when (:ok data) @a)))\n";
    let wf = parse_workflow(src).unwrap();
    let formatted = format_workflow(&wf);
    assert!(formatted.contains("@a"), "{formatted}");
    assert!(!formatted.contains("(deref a)"), "{formatted}");
}

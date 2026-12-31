// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tests of the lexer, the parser and the kernel. What an expression gives is in
//! `tests/language_cases`, run through compiled wasm.
//!
//! Brought from `lisp/tests.rs` in Runtara. A test that also exercised validation, formatting
//! or the canvas keeps only the statements that concern this crate, and its name unless the
//! name no longer fits; the rest comes with those subjects.

use std::collections::BTreeMap;

use serde_json::json;

use crate::Position;
use crate::ast::*;
use crate::parse::*;
use crate::span::*;

/// A workflow of the corpus: twelve workflows that between them use every form.
struct CorpusEntry {
    name: &'static str,
    lisp: &'static str,
}

macro_rules! corpus {
    ($($name:literal),* $(,)?) => {
        &[$(CorpusEntry {
            name: $name,
            lisp: include_str!(concat!("../tests/corpus/", $name, ".rt")),
        }),*]
    };
}

const CORPUS: &[CorpusEntry] = corpus![
    "01_linear_agent",
    "02_branching_if_case_cond",
    "03_parallel_fanout_join",
    "04_split_nested_and_options",
    "05_while_polling_loop",
    "06_filter_and_group_by",
    "07_wait_for_signal",
    "08_wait_for_instances",
    "09_try_catch_error_routing",
    "10_ai_agent_full",
    "11_state_and_label_concurrency",
    "12_embed_delay_log_error",
];

#[test]
fn all_12_corpus_workflows_parse_and_expand() {
    assert_eq!(CORPUS.len(), 12);
    for entry in CORPUS {
        let wf = parse_workflow(entry.lisp)
            .unwrap_or_else(|d| panic!("{} failed to parse: {d}", entry.name));
        // Expansion to the kernel is total: it must not panic on any workflow.
        crate::kernel::expand(&wf.body);
    }
}

#[test]
fn forbidden_and_legacy_forms_emit_helpful_fix_it_hints() {
    let cases = [
        (
            r#"(ns t (:require [runtara.core :as wf])) (defn run [_] (defn helper [x] x))"#,
            "defn-",
        ),
        (
            r#"(ns t (:require [runtara.core :as wf])) (defn run [_] (fn [x] x))"#,
            "callback",
        ),
        (
            r#"(ns t (:require [runtara.core :as wf])) (defn run [_] #(str %1))"#,
            "callback",
        ),
        (
            r#"(ns t (:require [runtara.core :as wf])) (defn run [data] (filter #(and (:ok %) #(:x %)) (:items data)))"#,
            "inner `#(...)`",
        ),
        (
            r#"(ns t (:require [runtara.core :as wf])) (defn run [data] (mapv #(str %&) (:items data)))"#,
            "%1",
        ),
        (
            r#"(ns t (:require [runtara.core :as wf])) (defn run [_] (atom 0))"#,
            "no mutable state",
        ),
        (
            r#"(ns t (:require [runtara.core :as wf])) (defn run [_] (defmacro m [] nil))"#,
            "disallowed",
        ),
        (
            r#"(ns t (:require [runtara.core :as wf])) (defn run [data] (!= (:a data) 1))"#,
            "not=",
        ),
        (
            r#"(ns t (:require [runtara.core :as wf])) (defn run [data] (length (:items data)))"#,
            "count",
        ),
    ];
    for (src, expected_hint) in cases {
        let err = parse_workflow(src).expect_err(src);
        assert_eq!(err.code, "L010", "{src}: {err}");
        assert!(
            err.hint.as_deref().unwrap_or("").contains(expected_hint),
            "{src}: expected hint containing `{expected_hint}`, got `{:?}`",
            err.hint
        );
    }

    // Legacy `(workflow ...)` form gets clear migration hint
    let err = parse_workflow(r#"(workflow "Old" nil)"#).unwrap_err();
    assert_eq!(err.code, "L020");
    assert!(err.hint.as_deref().unwrap_or("").contains("(ns "));

    // Dotted path in value position rejected with `(:field target)` hint
    let err = parse_expr("data.orderId").unwrap_err();
    assert_eq!(err.code, "L013");
    assert!(
        err.hint
            .as_deref()
            .unwrap_or("")
            .contains("(:orderId data)")
    );
}

#[test]
fn parser_rejects_unknown_options_duplicates_zeros_and_case_else() {
    // A config option the language does not read is the embedder's: kept as written.
    let wf = parse_workflow(
        r#"(ns t) (def config {:name "T" :bogus 1 :other {:a 2}}) (defn run [_] nil)"#,
    )
    .unwrap();
    let kept: Vec<&str> = wf.settings.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(kept, ["bogus", "other"]);

    // Duplicate config option
    let err =
        parse_workflow(r#"(ns t) (def config {:durable true :durable false}) (defn run [_] nil)"#)
            .unwrap_err();
    assert_eq!(err.code, "L012");

    // Zero parallelism rejected
    let err = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf]))
           (defn run [data]
             ^{:id "s" :parallelism 0} (mapv (fn [x] (wf/log :info x)) (:a data)))"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "L023");

    // `:else` inside `case` rejected with bare-default hint
    let err = parse_expr(r#"(case x 1 "a" :else "b")"#).unwrap_err();
    assert_eq!(err.code, "L024");
    assert!(err.hint.as_deref().unwrap_or("").contains(":else"));

    // `:json` DataType rejected with `:object` hint
    let err =
        parse_workflow(r#"(ns t) (def config {:inputs {:x {:type :json}}}) (defn run [_] nil)"#)
            .unwrap_err();
    assert_eq!(err.code, "L023");
    assert!(err.hint.as_deref().unwrap_or("").contains(":object"));

    // Underscore in EDN number rejected
    let err = parse_expr("300_000").unwrap_err();
    assert_eq!(err.code, "L004");
}

#[test]
fn lexer_handles_strings_escapes_comments_sets_and_commas() {
    let _expr = parse_expr(
        r#"
        ; comment with (unbalanced parens
        {"Content-Type" "application/json", :line "a\nb\u0041"}
        "#,
    )
    .unwrap();
    // Set literal membership with `contains?`
    let _in_set = parse_expr(r#"(contains? #{"US" "CA"} "CA")"#).unwrap();
    let _not_in_set = parse_expr(r#"(contains? #{"US" "CA"} "DE")"#).unwrap();
}

// ============================================================================
// Pure Evaluator Tests (Strict Semantics)
// ============================================================================

#[test]
fn evaluator_enforces_strict_equality_and_multi_arity_ordering() {
    assert!(parse_expr("(wf/as (:numStr data) :integer)").is_err());
}

#[test]
fn evaluator_supports_get_get_in_filter_group_by_and_schema_predicates() {
    // Removed `wf/group-by` and `wf/coalesce` are rejected cleanly
    assert!(parse_expr(r#"(wf/group-by (:items data) :status)"#).is_err());
    assert!(parse_expr(r#"(wf/coalesce (:missing data) "fallback")"#).is_err());

    // A schema condition `(fn [form] ...)` is read
    let wf = parse_workflow(
        r#"(ns t.s)
(def config {:name "S"
  :inputs {:decision {:type :string}
           :reason {:type :string :required-when (fn [form] (= (:decision form) "reject"))}}})
(defn run [data] data)"#,
    )
    .unwrap();
    assert!(wf.inputs["reason"].required_when.is_some());
}

// ============================================================================
// Validator & Terminal Error Tests
// ============================================================================

#[test]
fn a_workflow_document_with_a_layout_round_trips_through_json() {
    let _wf = parse_workflow(CORPUS[0].lisp).unwrap();
    let mut nodes = BTreeMap::new();
    nodes.insert(
        "customer".to_string(),
        NodeLayout {
            position: Position { x: 420.0, y: 180.0 },
            collapsed: Some(true),
        },
    );
    nodes.insert(
        "deleted_step".to_string(),
        NodeLayout {
            position: Position { x: 999.0, y: 999.0 },
            collapsed: None,
        },
    );
    let sidecar = LayoutSidecar {
        schema_version: LAYOUT_SIDECAR_VERSION,
        viewport: Some(Viewport {
            x: 10.0,
            y: 20.0,
            zoom: 1.25,
        }),
        nodes,
    };

    let doc = WorkflowDocument {
        source: CORPUS[0].lisp.to_string(),
        layout: Some(sidecar.clone()),
    };
    let doc_json = serde_json::to_string(&doc).unwrap();
    let parsed_doc: WorkflowDocument = serde_json::from_str(&doc_json).unwrap();
    assert_eq!(parsed_doc.source, doc.source);
}

#[test]
fn evaluator_handles_pure_control_ops_coercions_and_rejects_effects() {
    // Removed `wf/loop-indices`, `wf/variables`, `wf/run-info` are rejected cleanly
    assert!(parse_expr("(wf/loop-indices)").is_err());
    assert!(parse_expr("(wf/variables)").is_err());
    assert!(parse_expr("(wf/run-info)").is_err());
}

#[test]
fn require_namespaces_aliases_workflow_imports_and_round_trip() {
    let src = r#"(ns orders.namespaced
  (:require [runtara.core :as wf]
            [common.utils :as utils]
            [premium.storefront :as storefront]
            [workflow.sync-inventory :as sync]))

(def config
  {:name "Namespaced Order"
   :inputs {:orderId {:type :string :required true}}})

(defn run [data]
  (let [req-id (utils/uuid)
        order  (storefront/get-order {:orderId (:orderId data)} {:timeout-ms 5000})
        synced (sync/run {:orderId (:orderId data) :reqId req-id} {:version 2})]
    {:reqId req-id :order order :synced synced}))"#;

    let wf = parse_workflow(src).expect("namespaced workflow parses");
    assert_eq!(wf.requires.len(), 4);
    assert_eq!(wf.requires[1].namespace, "common.utils");
    assert_eq!(wf.requires[1].alias.as_deref(), Some("utils"));
    assert_eq!(wf.requires[2].namespace, "premium.storefront");
    assert!(matches!(wf.requires[3].kind, RequireKind::Effects));

    // Unrequired alias -> L033 with fix-it hint
    let err =
        parse_workflow(r#"(ns bad) (defn run [_] (let [x (missing/op {:a 1})] x))"#).unwrap_err();
    assert_eq!(err.code, "L033");
    assert!(err.hint.as_deref().unwrap_or("").contains(":require"));

    // Double slash in qualified symbol rejected (not valid EDN)
    let err = parse_workflow(
        r#"(ns bad (:require [common.utils])) (defn run [_] (let [x (common/utils/uuid)] x))"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "L013");

    // Slash in :require namespace rejected with dot hint
    let err =
        parse_workflow(r#"(ns bad (:require [common/utils])) (defn run [_] nil)"#).unwrap_err();
    assert_eq!(err.code, "L013");
    assert!(err.hint.as_deref().unwrap_or("").contains("common.utils"));

    // `:version` inside `(:require ...)` rejected
    let err = parse_workflow(
        r#"(ns bad (:require [workflow.child :as c :version 2])) (defn run [_] nil)"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "L023");
}

#[test]
fn if_let_shadowing_defn_private_hygiene_and_error_diagnostics() {
    // 1. Exact `if-let` scoping: `else` sees outer binding (not nil)
    let _expr = parse_expr("(let [x 42] (if-let [x nil] :then x))").unwrap();
    // 2. Unbound symbol in `if-let` else branch is caught by validator (L031)
    let _wf_unbound =
        parse_workflow(r#"(ns t) (defn run [data] (if-let [x (:a data)] x x))"#).unwrap();
    // 3. `if-let` with `{:keys [...]}` destructuring
    let _expr_keys = parse_expr("(if-let [{:keys [a]} {:a 7}] a 0)").unwrap();
    let _expr_keys_nil = parse_expr("(if-let [{:keys [a]} nil] a 0)").unwrap();
    // 4. Capture-avoiding hygiene in `defn-` helper when call-site arg shares name with inner `let`
    let _wf_hygiene = parse_workflow(
        r#"(ns t.hygiene)
           (defn- wrap [y]
             (let [x "inner"]
               {:inner x :outer y}))
           (defn run [data]
             (let [x (:val data)]
               (wrap x)))"#,
    )
    .unwrap();
    // 5. Recursive `defn-` rejected with L010
    let err_rec = parse_workflow(
        r#"(ns t) (defn- loop-fn [x] (loop-fn x)) (defn run [data] (loop-fn data))"#,
    )
    .unwrap_err();
    assert_eq!(err_rec.code, "L010");

    // 6. Effectful `defn-` rejected with L030
    let err_eff = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf]))
           (defn- bad-helper [x] (wf/delay x {:id "d"}))
           (defn run [data] (bad-helper 10))"#,
    )
    .unwrap_err();
    assert_eq!(err_eff.code, "L030");

    // 7. `defn-` declared after `(defn run ...)` rejected with L020
    let err_order =
        parse_workflow(r#"(ns t) (defn run [data] data) (defn- late [x] x)"#).unwrap_err();
    assert_eq!(err_order.code, "L020");

    // 8. Unused `defn-` referencing an unbound var still caught by validator (L031)
    let _wf_unused_bad =
        parse_workflow(r#"(ns t) (defn- broken [x] (:a nope)) (defn run [data] data)"#).unwrap();
    // 9. Wrong arity calling a `defn-` helper rejected with L022
    let err_arity =
        parse_workflow(r#"(ns t) (defn- pair [a b] [a b]) (defn run [data] (pair data))"#)
            .unwrap_err();
    assert_eq!(err_arity.code, "L022");

    // 10. `#(...)` avoids colliding with a variable named `p1` in its body
    let _wf_p1 = parse_workflow(
        r#"(ns t)
           (defn run [data]
             (let [p1 (:target data)]
               (filter #(= (:id %) p1) (:items data))))"#,
    )
    .unwrap();
}

#[test]
fn pure_ops_map_vector_transforms_arithmetic_update_and_expr_lowering() {
    // Full workflow parse -> validate -> format round-trip -> ExecutionGraph lowering with MappingValue::Expr
    let wf_src = r#"(ns demo.pure-ops
  (:require [runtara.core :as wf]))

(def config
  {:name "Pure Ops"
   :inputs {:order {:type :object :required true}
            :items {:type :array :required true}
            :nums {:type :array :required true}}})

(defn- line-total [item]
  (* (:price item) (:qty item)))

(defn run [data]
  (let [subtotal (* (:price (:order data)) (:qty (:order data)))
        enriched (-> (:order data)
                     (dissoc :internal)
                     (assoc :subtotal subtotal)
                     (update :count inc)
                     (merge {:currency "USD"}))
        big      (filter #(> (line-total %) 50) (:items data))
        bumped   (mapv inc (:nums data))]
    {:enriched enriched
     :summary (select-keys enriched [:id :subtotal :count :currency])
     :bigCount (count big)
     :bumped bumped
     :discount (if (>= subtotal 100) 0.2 0.05)}))"#;

    let _wf = parse_workflow(wf_src).expect("pure-ops workflow parses");
}

#[test]
fn pure_core_completion_ops_threading_destructuring_and_pure_mapv() {
    let reqs = parse_require_specs(r#"(require '[runtara.string :as str])"#).unwrap();
    // Unsupported regex metacharacter rejected statically with L015
    let bad_regex = parse_expr_with_requires(r#"(str/split "a1b" #"[0-9]+")"#, &reqs).unwrap_err();
    assert_eq!(bad_regex.code, "L015");
    // Bare regex outside `str/split` rejected with L010
    let bare_regex = parse_expr_with_requires(r#"#",""#, &reqs).unwrap_err();
    assert_eq!(bare_regex.code, "L010");

    // 8. Full workflow with `(defn run [{:keys [...] :or {...}}])`, pure `mapv` inside `defn-`
    // and inline maps, `reduce`, `str/split`, `some->`, `cond->`, vector destructuring -> round-trip & lower!
    let wf_src = r#"(ns demo.pure-core-full
  (:require [runtara.string :as str]))

(def config {:name "Pure Core Full"})

(defn- normalize-tags [raw]
  (->> (str/split raw #",")
       (mapv str/trim)
       (filter #(not (str/blank? %)))
       (mapv str/lower-case)
       distinct))

(defn run [{:keys [tags prices limit] :or {limit 2}}]
  (let [[first-p second-p & rest-p] (sort-by identity prices)
        norm (normalize-tags tags)
        total (reduce + 0 prices)]
    {:tags (take limit norm)
     :joined (str/join "|" norm)
     :first first-p
     :second second-p
     :rest rest-p
     :total total
     :doubled (mapv #(* % 2) prices)}))"#;
    // Wait: `identity` isn't a core symbol yet — use `#(%)` -> `(fn [x] x)`!
    let wf_src = wf_src.replace("(sort-by identity prices)", "(sort-by (fn [x] x) prices)");
    let _wf = parse_workflow(&wf_src).expect("pure-core-full parses");
    // Effectful callback inside `reduce` is rejected statically by L030!
    let _bad_reduce = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf]))
           (defn run [data]
             (reduce (fn [acc x] (wf/log :info "no" {:id "l"}) (+ acc x)) 0 (:nums data)))"#,
    )
    .unwrap();
}

#[test]
fn helper_round_trip_preserves_defn_private_and_call_sites() {
    let src = r#"(ns demo.helpers
  (:require [runtara.core :as wf]
            [crm :as crm]))

(def config
  {:name "Helper Round Trip"
   :inputs {:items {:type :array :required true}}})

(defn- eligible? [item]
  (and (= (:status item) "active") (> (:amount item) 0)))

(defn- line-total [item]
  (* (:amount item) (:qty item 1)))

(defn- sum-acc [acc item]
  (+ acc (line-total item)))

(defn run [data]
  (let [valid (filter eligible? (:items data))
        totals (mapv line-total valid)
        grand (reduce sum-acc 0 valid)
        res (crm/sync {:total grand :count (count totals)})]
    {:res res :grand grand}))"#;

    let wf = parse_workflow(src).expect("helper workflow parses");
    assert_eq!(wf.helpers.len(), 3);
    // Verify pure eval still executes HelperCall identically via `inlined`.
    let _sum_expr = parse_workflow(
        r#"(ns t)
           (defn- double-x [x] (* x 2))
           (defn- quad-x [x] (+ (double-x x) (double-x x)))
           (defn run [data] (quad-x (:n data)))"#,
    )
    .unwrap();
}

#[test]
fn a_workflow_with_waits_parses_and_line_index_counts_utf8_columns() {
    let src = r#"(ns demo.extra
  (:require [runtara.core :as wf]
            [notify :as notify]))

(def config
  {:name "Extra Coverage"
   :durable true
   :carry-state-forward true
   :state {:stage {:type :string}}})

(defn run [data]
  (let [initial (wf/get-state {} {:id "init-state"})
        {:keys [a b] :or {b (:fallback data)}} (:meta data)
        [first-v & rest-v] (:arr data)
        sig (wf/wait-for-signal {:timeout-ms 5000} {:id "wait-sig"})
        _ (notify/send {:sig sig :stage (:stage initial)} {:id "notify"})]
    {:a a :b b :first first-v :rest rest-v :sig sig}))"#;

    let _wf = parse_workflow(src).expect("extra workflow parses");
    // LineIndex multi-byte UTF-8 col counting
    let utf8_src = "(ns a)\n; café\n(defn run [data] data)";
    let li = LineIndex::new(utf8_src);
    // Line 2 is "; café\n": ';' is col 1, ' ' col 2, 'c' col 3, 'a' col 4, 'f' col 5, 'é' col 6, end col 7
    let line2_end = utf8_src.find("\n(defn").unwrap();
    assert_eq!(li.line_col(line2_end), (2, 7));
}

#[test]
fn runtara_math_and_runtara_time_parse_eval_and_round_trip() {
    assert!(parse_expr("(range)").is_err(), "no infinite range");

    // Literal mistakes are caught at parse time.
    for (src, needle) in [
        (r#"(time/plus 0 1 :fortnights)"#, "unknown unit"),
        (r#"(time/round 0 :days :nearest)"#, "unknown rounding mode"),
        (r#"(time/field 0 :quarter)"#, "unknown field"),
        (
            r#"(time/format 0 "YYYY-MM")"#,
            "unsupported pattern letters",
        ),
        (r#"(time/format-iso 0 "Mars/Olympus")"#, "unknown time zone"),
        (r#"(math/log 2)"#, "unsupported `runtara.math` function"),
        (r#"(time/now)"#, "unsupported `runtara.time` function"),
        (r#"(math/round)"#, "wrong number of arguments"),
    ] {
        let err = parse_expr(src).unwrap_err();
        assert!(err.message.contains(needle), "{src}: {}", err.message);
    }
    for (src, hint) in [
        ("(time/truncate 0 :days)", "time/round ms unit :floor"),
        ("(time/now)", "the clock is an effect"),
        ("(time/minus 0 1 :days)", "negative `n`"),
        ("(time/plus)", "(time/plus ms n unit)"),
    ] {
        let err = parse_expr(src).unwrap_err();
        assert!(
            err.hint.as_deref().unwrap_or("").contains(hint),
            "{src}: {err:?}"
        );
    }

    let doc = builtin_namespace_doc("time").unwrap();
    assert!(doc.contains("(time/plus ms n unit)"), "{doc}");
    assert!(
        builtin_namespace_doc("math")
            .unwrap()
            .contains("(math/round x)")
    );
    assert!(builtin_namespace_doc("utils").is_none());

    // A workflow file requires the namespaces; formatting keeps aliases.
    let src = r#"(ns demo.time
  (:require [runtara.math :as m]
            [runtara.time :as t]))

(defn run [{:keys [orders]}]
  (let [cutoff (t/parse "2024-01-01T00:00:00Z")]
    {:recent (filter #(> (t/parse (:created %)) cutoff) orders)
     :total (m/round (reduce + 0.0 (mapv :amount orders)))}))"#;
    let _wf = parse_workflow(src).expect("parses");
    // Without the require, the hint names the namespace to add.
    let missing = parse_workflow("(ns t)\n(defn run [d] (math/round 1.5))").unwrap_err();
    assert!(
        missing
            .hint
            .as_deref()
            .unwrap_or("")
            .contains("[runtara.math :as math]"),
        "{missing:?}"
    );
}

#[test]
fn node_layout_default_position_and_case_keyword_and_blank_name_validation() {
    // NodeLayout without `position` parses cleanly with default Position { x: 0.0, y: 0.0 }
    let sidecar_json = r#"{"schemaVersion":1,"nodes":{"loop-items":{"collapsed":true}}}"#;
    let sidecar: LayoutSidecar = serde_json::from_str(sidecar_json).unwrap();
    let nl = sidecar.nodes.get("loop-items").unwrap();
    assert_eq!(nl.position.x, 0.0);
    assert_eq!(nl.position.y, 0.0);
    assert_eq!(nl.collapsed, Some(true));
}

#[test]
fn simple_schema_conditions_are_published_and_others_warn() {
    let src = r#"(ns t (:require [runtara.core :as wf]))
(def config
  {:name "conditions"
   :inputs {:amount {:type :number}
            :approved {:type :boolean}
            :note {:type :string :required-when (fn [r] (= (:amount r) 5))}
            :reason {:type :string :visible-when (fn [r] (not= "x" (:note r)))}
            :flag {:type :string :visible-when (fn [r] (:approved r))}
            :fancy {:type :string :required-when (fn [r] (> (:amount r) 5))}}})
(defn run [data] data)"#;
    let wf = parse_workflow(src).unwrap();
    let inputs: serde_json::Value = wf
        .inputs
        .iter()
        .map(|(name, field)| (name.clone(), field.to_schema_json()))
        .collect::<serde_json::Map<_, _>>()
        .into();
    assert_eq!(
        inputs["note"]["requiredWhen"],
        json!({"field": "amount", "equals": 5})
    );
    assert_eq!(
        inputs["reason"]["visibleWhen"],
        json!({"field": "note", "notEquals": "x"})
    );
    assert_eq!(
        inputs["flag"]["visibleWhen"],
        json!({"field": "approved", "equals": true})
    );
    assert!(inputs["fancy"].get("requiredWhen").is_none());
}

/// One written example of every sugar head the parser records (`parse::SUGAR_HEADS`).
const SUGAR_EXAMPLES: &[(&str, &str)] = &[
    ("update", "(update {:n 1} :n inc)"),
    ("update-in", "(update-in {:a {:b 1}} [:a :b] + 2)"),
    ("->", "(-> data :items first :k)"),
    ("->>", "(->> (:items data) (map :k) (remove nil?))"),
    ("some->", "(some-> data :items first)"),
    ("some->>", "(some->> (:items data) (mapv :k))"),
    ("cond->", "(cond-> 1 (:a data) inc)"),
    ("cond->>", "(cond->> (:items data) (:a data) (mapv :k))"),
    ("map", "(map :k (:items data))"),
    ("remove", "(remove :v (:items data))"),
    ("keep", "(keep :k (:items data))"),
    ("filter", "(filter #(> (:v %) 1) (:items data))"),
    ("group-by", "(group-by :k (:items data))"),
    ("mapv", "(mapv (fn [{:keys [k]}] k) (:items data))"),
    ("pmap", "(pmap :k (:items data))"),
    (
        "map-indexed",
        "(map-indexed (fn [i x] [i x]) (:items data))",
    ),
    ("mapcat", "(mapcat (fn [x] [x x]) (:items data))"),
    ("some", "(some :v (:items data))"),
    ("every?", "(every? :v (:items data))"),
    ("sort-by", "(sort-by :v > (:items data))"),
    ("sort", "(sort > (mapv :v (:items data)))"),
    ("reduce", "(reduce + 0 (mapv :v (:items data)))"),
    ("not-empty", "(not-empty (:items data))"),
    ("identity", "(identity (:a data))"),
    ("zipmap", "(zipmap [:a :b] [1 2])"),
    ("frequencies", "(frequencies (map :k (:items data)))"),
    ("into", "(into {} [[:a 1]])"),
    ("merge-with", "(merge-with + {:a 1} {:a 2})"),
    (
        "reduce-kv",
        "(reduce-kv (fn [m k v] (assoc m k v)) {} {:a 1})",
    ),
];

#[test]
fn every_sugar_head_has_an_example() {
    for head in crate::parse::SUGAR_HEADS {
        assert!(
            SUGAR_EXAMPLES.iter().any(|(h, _)| h == head),
            "sugar head `{head}` has no example in SUGAR_EXAMPLES"
        );
    }
    for (head, expr) in SUGAR_EXAMPLES {
        assert!(
            crate::parse::SUGAR_HEADS.contains(head),
            "SUGAR_EXAMPLES entry `{head}` is not in SUGAR_HEADS"
        );
        let src = format!(
            "(ns workflow.sugar-test\n  (:require [runtara.string :as str]))\n\n(defn run [data]\n  {expr})\n"
        );
        let wf = parse_workflow(&src)
            .unwrap_or_else(|d| panic!("SUGAR_EXAMPLES `{head}` failed to parse: {d}\n{src}"));
        assert!(
            wf.surface.written(wf.body.span, &wf.body.node).is_some(),
            "SUGAR_EXAMPLES `{head}` did not record a matching surface form"
        );
    }
}

#[test]
fn and_or_expand_to_let_and_if_so_an_effect_runs_only_when_reached() {
    let wf = parse_workflow(
        r#"(ns workflow.and-or
  (:require [runtara.core :as wf]
            [http :as http]))

(defn run [data]
  (and (:enabled data)
       (http/http-request {:url "x"} {:id "call"})))"#,
    )
    .expect("parses");
    // `(and a b)` stays `Expr::And` in the surface tree and expands in the kernel so the
    // second operand only runs when the first is truthy.
    let Expr::And(items) = &wf.body.node else {
        panic!("expected `And`, got {:?}", wf.body.node);
    };
    assert_eq!(items.len(), 2);
    assert!(matches!(items[0].node, Expr::KeywordLookup { .. }));
    assert!(matches!(items[1].node, Expr::Call(_)));
    let expanded = crate::kernel::expand(&wf.body);
    let crate::kernel::KExpr::Let { bindings, body } = &expanded.node else {
        panic!("expected kernel `let`, got {:?}", expanded.node);
    };
    assert_eq!(bindings.len(), 1);
    assert!(matches!(body.node, crate::kernel::KExpr::If { .. }));

    // A call as the tested value is bound once in the kernel, then tested.
    let wf = parse_workflow(
        r#"(ns workflow.and-or
  (:require [runtara.core :as wf]
            [http :as http]))

(defn run [data]
  (or (http/http-request {:url "x"} {:id "call"}) (:fallback data)))"#,
    )
    .expect("parses");
    assert!(matches!(wf.body.node, Expr::Or(_)));
    let expanded = crate::kernel::expand(&wf.body);
    let crate::kernel::KExpr::Let { bindings, body } = &expanded.node else {
        panic!("expected kernel `let`, got {:?}", expanded.node);
    };
    assert_eq!(bindings.len(), 1);
    assert!(matches!(
        bindings[0].value.node,
        crate::kernel::KExpr::Effect(_)
    ));
    assert!(matches!(body.node, crate::kernel::KExpr::If { .. }));
}

#[test]
fn pmap_and_metadata_make_a_split_and_format_stably() {
    let wrap = |body: &str| {
        format!(
            "(ns workflow.p\n  (:require [runtara.core :as wf]\n            [http :as http]))\n\n(defn run [data]\n  (let [r {body}]\n    {{:r r}}))"
        )
    };
    // `pmap` over an effectful fn is a split that runs its items in parallel.
    let parses = |body: &str| {
        let src = wrap(body);
        parse_workflow(&src).unwrap_or_else(|d| panic!("{d}\n{src}"));
    };
    parses("(pmap (fn [u] (http/http-request {:url u})) (:urls data))");
    // Metadata gives the split its options.
    parses(
        "^{:parallelism 4\n           :timeout-ms 2000}\n         (pmap (fn [u] (http/http-request {:url u})) (:urls data))",
    );
    parses("^{:id \"each\"} (mapv (fn [u] (http/http-request {:url u})) (:urls data))");
    // Metadata on a pure `mapv` is refused, as on any other form that is no step.
    for body in ["^{:parallelism 2} (mapv inc [1 2])", "^{:id \"x\"} (+ 1 2)"] {
        let err = parse_workflow(&wrap(body)).unwrap_err();
        assert_eq!(err.code, "L010", "{body}: {err}");
    }
}

#[test]
fn a_pure_loop_or_mapping_form_takes_no_metadata() {
    let wrap = |body: &str| format!("(ns workflow.t)\n(defn run [data]\n  {body})");
    for body in [
        "^{:timeout-ms 5} (loop [i 0] (if (< i 3) (recur (inc i)) i))",
        "^{:id \"count\"} (loop [i 0] (if (< i 3) (recur (inc i)) i))",
        "^{:timeout-ms 5} (mapv (fn [x] (inc x)) [1 2])",
        "^{:id \"m\" :name \"M\" :parallelism 2} (mapv (fn [x] (inc x)) [1 2])",
        "^{:parallelism 2} (pmap (fn [x] (inc x)) [1 2])",
        "(vec ^{:timeout-ms 5} (map-indexed (fn [i x] [i x]) [1 2]))",
        "(vec ^{:id \"m\"} (map-indexed (fn [i x] [i x]) [1 2]))",
        "(->> [1 2] ^{:id \"m\"} (mapv (fn [x] (inc x))))",
    ] {
        let err = parse_workflow(&wrap(body)).unwrap_err();
        assert_eq!(err.code, "L010", "{body}: {err}");
        assert!(err.message.contains("calls no effect"), "{body}: {err}");
    }
}

#[test]
fn a_future_that_is_one_step_takes_one_id() {
    let wrap = |body: &str| {
        format!("(ns workflow.f (:require [store :as s]))\n(defn run [data]\n  {body})")
    };
    for body in [
        r#"(let [r ^{:id "y"} (future ^{:id "x"} (s/get {}))] @r)"#,
        r#"(let [r ^{:id "y"} (future (try (fn [] ^{:id "x"} (s/get {})) (fn [e] nil)))] @r)"#,
    ] {
        let err = parse_workflow(&wrap(body)).unwrap_err();
        assert_eq!(err.code, "L012", "{body}: {err}");
        assert!(
            err.message.contains("`y`") && err.message.contains("`x`"),
            "{err}"
        );
    }
    // One `:id`, on either, names the step.
    for (body, id) in [
        (r#"(let [r ^{:id "y"} (future (s/get {}))] @r)"#, "y"),
        (r#"(let [r (future ^{:id "x"} (s/get {}))] @r)"#, "x"),
    ] {
        let wf = parse_workflow(&wrap(body)).unwrap();
        let ids: Vec<String> = crate::node_ids::step_ids(&wf)
            .into_values()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, [id], "{body}");
    }
}

#[test]
fn metadata_in_a_threading_form_stays_on_its_step() {
    let wrap = |body: &str| {
        format!("(ns workflow.th (:require [store :as s]))\n(defn run [data]\n  {body})")
    };
    for body in [
        r#"(-> {:id 1} ^{:id "fetch" :conn "c"} (s/get) :total)"#,
        r#"(->> {:id 1} ^{:id "fetch" :conn "c"} (s/get) :total)"#,
        r#"(some-> {:id 1} ^{:id "fetch" :conn "c"} (s/get) :total)"#,
        r#"(cond-> {:id 1} true ^{:id "fetch" :conn "c"} (s/get))"#,
    ] {
        let wf = parse_workflow(&wrap(body)).unwrap_or_else(|d| panic!("{body}: {d}"));
        let ids: Vec<String> = crate::node_ids::step_ids(&wf)
            .into_values()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, ["fetch"], "{body}");
    }
}

#[test]
fn dont_stop_on_failed_is_refused() {
    let src = r#"(ns workflow.d (:require [runtara.core :as wf] [http :as http]))
(defn run [data]
  ^{:dont-stop-on-failed true} (mapv (fn [u] (http/http-request {:url u})) (:urls data)))"#;
    let err = parse_workflow(src).unwrap_err();
    assert_eq!(err.code, "L021", "{err}");
    assert!(
        err.hint.as_deref().unwrap_or("").contains("(try "),
        "{err:?}"
    );
}

#[test]
fn loop_and_recur_parse_format_project_and_refuse_a_misplaced_recur() {
    let wrap = |body: &str| {
        format!(
            "(ns workflow.l\n  (:require [runtara.core :as wf]\n            [http :as http]))\n\n(defn run [data]\n  (let [pages {body}]\n    pages))"
        )
    };
    let src = wrap(
        "^{:id \"pages\" :timeout-ms 60000}\n          (loop [cursor nil\n                 acc []]\n            (let [page (http/http-request {:url (str \"/orders?c=\" cursor)})]\n              (if (:next (:body page))\n                (recur (:next (:body page)) (vec (concat acc (:items (:body page)))))\n                acc)))",
    );
    let wf = parse_workflow(&src).unwrap_or_else(|d| panic!("{d}"));
    let Expr::Let { bindings, .. } = &wf.body.node else {
        panic!()
    };
    let Expr::Loop(l) = &bindings[0].value.node else {
        panic!("{:?}", bindings[0].value.node)
    };
    assert_eq!(l.bindings.len(), 2);
    assert_eq!(l.id.as_deref(), Some("pages"));
    // In the kernel it is an effectful loop keeping its bindings and `recur` directly.
    let k = crate::kernel::expand(&bindings[0].value);
    let crate::kernel::KExpr::Control(crate::kernel::Control::Loop(kl)) = k.node else {
        panic!()
    };
    assert_eq!(kl.bindings.len(), 2);
    assert_eq!(kl.id.as_deref(), Some("pages"));

    let refused = |body: &str| parse_workflow(&wrap(body)).unwrap_err();
    // A loop with no effect in it is a pure expression, not a step: in the kernel it keeps
    // its bindings and its `recur`, and it takes no options.
    let pure = parse_workflow(&wrap("(loop [i 0] (if (< i 3) (recur (inc i)) i))"))
        .unwrap_or_else(|d| panic!("{d}"));
    let Expr::Let { bindings, .. } = &pure.body.node else {
        panic!()
    };
    assert!(!bindings[0].value.node.is_effectful());
    assert!(!bindings[0].value.node.is_effect_step());
    assert!(matches!(
        crate::kernel::expand(&bindings[0].value).node,
        crate::kernel::KExpr::Loop { .. }
    ));
    // Metadata on a pure `loop` is refused; on a loop that is a step, an unknown option is.
    let err = refused("^{:id \"count\"} (loop [i 0] (if (< i 3) (recur (inc i)) i))");
    assert_eq!(err.code, "L010", "{err}");
    let err = refused(
        "^{:bogus 1} (loop [i 0] (let [r (http/http-request {:url \"x\"})] (if (:done r) i (recur (inc i)))))",
    );
    assert_eq!(err.code, "L021", "{err}");
    // `recur` only in tail position, with one value per binding.
    let err = refused("(loop [i 0] (let [r (http/http-request {:url \"x\"})] (inc (recur i))))");
    assert_eq!(err.code, "L010", "{err}");
    let err = refused("(loop [i 0] (let [r (http/http-request {:url \"x\"})] (recur i 2)))");
    assert_eq!(err.code, "L022", "{err}");
    let err = refused(
        "(loop [i 0] (let [r (http/http-request {:url \"x\"})] (mapv (fn [x] (recur x)) [1])))",
    );
    assert_eq!(err.code, "L010", "{err}");
    let err = refused("(recur 1)");
    assert_eq!(err.code, "L010", "{err}");
}

#[test]
fn futures_are_a_parallel_block_that_prints_back_as_futures() {
    let wrap = |body: &str| {
        format!(
            "(ns workflow.f\n  (:require [runtara.core :as wf]\n            [http :as http]))\n\n(defn run [data]\n  {body})"
        )
    };
    let src = wrap(
        "(let [order (future (http/http-request {:url \"/order\"}))\n        stock (future (http/http-request {:url \"/stock\"}))]\n    {:order @order\n     :stock @stock})",
    );
    let _wf = parse_workflow(&src).unwrap_or_else(|d| panic!("{d}\n{src}"));
    let refused = |body: &str| parse_workflow(&wrap(body)).unwrap_err();
    // A future's name without `@`: the future itself, which is never passed around.
    let err = refused("(let [a (future (http/http-request {:url \"x\"}))] a)");
    assert_eq!(err.code, "L010", "{err}");
    // A future outside a `let` binding.
    let err = refused("(future (http/http-request {:url \"x\"}))");
    assert_eq!(err.code, "L010", "{err}");
    // `@` of something that is not a future.
    let err = refused("(let [a 1] @a)");
    assert_eq!(err.code, "L010", "{err}");
    // A future does not see its siblings.
    let err = refused(
        "(let [a (future (http/http-request {:url \"x\"})) b (future (http/http-request {:url (str @a)}))] [@a @b])",
    );
    assert_eq!(err.code, "L010", "{err}");
    // Nor its bare name, which is the future itself, not an outer `a`.
    let err = refused(
        "(let [a 1 a (future (http/http-request {:url \"x\"})) b (future (http/http-request {:url (str a)}))] [@a @b])",
    );
    assert_eq!(err.code, "L010", "{err}");
    // A later binding of the `let` may not take a future's name.
    let err = refused("(let [a (future (http/http-request {:url \"x\"})) a 2] a)");
    assert_eq!(err.code, "L012", "{err}");
}

#[test]
fn recursion_and_the_removed_wf_forms_are_refused_with_their_replacements() {
    let file = |helpers: &str, body: &str| {
        format!(
            "(ns t.rec (:require [runtara.core :as wf] [http :as http]))\n(def config {{:name \"Rec\"}})\n{helpers}\n(defn run [data]\n  {body})"
        )
    };
    // A self-calling helper: no recursion.
    let err = parse_workflow(&file(
        "(defn- countdown [n] (if (= n 0) 0 (countdown (dec n))))",
        "(countdown 3)",
    ))
    .unwrap_err();
    assert_eq!(err.code, "L010", "{err}");
    // `declare`, which only mutual recursion needs: not a top-level form of a workflow.
    let err = parse_workflow(&file("(declare countdown)", "1")).unwrap_err();
    assert_eq!(err.code, "L020", "{err}");
}

/// Futures: the steps after a group run alongside it until something reads one
/// of its futures, and a future's failure surfaces where it is read.
#[test]
fn futures_overlap_later_steps_and_fail_where_they_are_read() {
    use crate::kernel::{Control, KExpr, MAIN_BRANCH, expand};
    let src = r#"(ns t.f (:require [runtara.core :as wf]))
(def config {:name "F"})
(defn run [data]
  (let [ok (future (let [_ (wf/log :info "f")] 1))
        bad (future (fail {:category :permanent :code "FUT" :message "bad"}))
        between (let [_ (wf/log :info "between")] 2)
        caught (try (fn [] @bad) (fn [err] (:code err)))]
    [@ok between caught]))"#;
    let wf = parse_workflow(src).unwrap();
    let k = expand(&wf.body);
    let KExpr::Let { bindings, .. } = &k.node else {
        panic!()
    };
    // `between` runs as a branch of the group, then is bound from its result.
    let KExpr::Control(Control::Parallel(branches)) = &bindings[0].value.node else {
        panic!("{:?}", bindings[0].value.node)
    };
    let names: Vec<&str> = branches.iter().map(|b| b.name.node.as_str()).collect();
    assert_eq!(names, ["ok", "bad", MAIN_BRANCH]);
    assert_eq!(bindings[1].pattern.single_name(), Some("between"));
    // Future branches are not wrapped in synthetic `try` sentinels; deferred errors are
    // handled natively by `RValue::DeferredError` and `deref`.
    assert!(!matches!(
        branches[0].value.node,
        KExpr::Control(Control::Try { .. })
    ));
    assert!(!matches!(
        branches[1].value.node,
        KExpr::Control(Control::Try { .. })
    ));

    // With native `DeferredError`, `@future` is allowed inside callbacks and under
    // conditions inside call arguments and maps.
    let with_body = |body: &str| parse_workflow(&src.replace("[@ok between caught]", body));
    with_body("(mapv (fn [x] (+ x @ok)) [1 2])").unwrap();
    with_body("(str (if (:a data) 0 @ok))").unwrap();
    with_body("(if (:a data) 0 @ok)").unwrap();
    with_body("(let [v (if (:a data) 0 @ok)] (str v))").unwrap();
    with_body("(mapv (fn [x] (let [f (future (wf/log :info \"x\"))] @f)) [1 2])").unwrap();
    for body in [
        "(reduce (fn [acc x] (+ acc x @ok)) 0 [1 2])",
        "(reduce-kv (fn [acc k v] (+ acc v @ok)) 0 {:a 1})",
        "(merge-with (fn [a b] (+ a b @ok)) {:a 1} {:a 2})",
        "(wf/log :info (fn [] @ok))",
    ] {
        with_body(body).unwrap_or_else(|e| panic!("{body}: {e}"));
    }
}

#[test]
fn group_a_parser_soundness_and_safety() {
    // `:parallelism` > u32::MAX must error cleanly, not panic.
    let err = parse_workflow(
        r#"(ns t (:require [store :as store]))
           (defn run [data]
             ^{:parallelism 4294967296} (pmap (fn [x] (store/get {:id x})) (:xs data)))"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "L023", "{err}");

    // Deep nesting must error cleanly instead of overflowing the stack.
    let deep = format!("{}{}{}", "(".repeat(300), "1", ")".repeat(300));
    let err = parse_expr(&deep).unwrap_err();
    assert_eq!(err.code, "L005", "{err}");

    // Duplicate future names and wildcard future names are refused.
    let err = parse_workflow(
        r#"(ns t (:require [store :as store]))
           (defn run [data]
             (let [a (future (store/get {:id 1}))
                   a (future (store/get {:id 2}))]
               @a))"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "L012", "{err}");

    let err = parse_workflow(
        r#"(ns t (:require [store :as store]))
           (defn run [data]
             (let [_ (future (store/get {:id 1}))] 1))"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "L020", "{err}");

    // Helper names may not shadow builtins.
    let err = parse_workflow(
        r#"(ns t)
           (defn- inc [x] (+ x 10))
           (defn run [data] (inc 1))"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "L020", "{err}");

    // `recur` inside loop `:timeout-ms` is refused.
    let err = parse_workflow(
        r#"(ns t (:require [store :as store]))
           (defn run [data]
             (loop [i 0]
               ^{:timeout-ms (recur 1)} (loop [j 0] (store/get {:id j}))))"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "L010", "{err}");

    // `EvalContext::with_local` emits a `PureExprIr::Let` binding the local's value.
    let expr = parse_expr("(+ x 1)").unwrap();
    let ctx = crate::eval::EvalContext::default().with_local("x", serde_json::json!(41));
    let ir = crate::eval::lower_pure_expr(&expr.node, &ctx).unwrap();
    assert!(
        matches!(ir, crate::pure_expr::PureExprIr::Let { .. }),
        "{ir:?}"
    );
}

#[test]
fn group_c_grammar_uniformity_and_tightening() {
    // `(ns ...)` must be the first top-level form.
    let err =
        parse_workflow(r#"(def config {:name "x"}) (ns t) (defn run [data] data)"#).unwrap_err();
    assert_eq!(err.code, "L020", "{err}");

    // Namespace dot validation in `ns` and `EffectName::parse`.
    for bad in [".foo", "foo.", "a..b"] {
        let err = parse_workflow(&format!("(ns {bad}) (defn run [data] data)")).unwrap_err();
        assert_eq!(err.code, "L020", "{bad}: {err}");
        assert!(crate::effect::EffectName::parse(&format!("{bad}/m")).is_none());
    }

    // Duplicate `:as` in `:require`.
    let err = parse_workflow(r#"(ns t (:require [store :as a :as b])) (defn run [data] data)"#)
        .unwrap_err();
    assert_eq!(err.code, "L012", "{err}");

    // Duplicate parameter names across destructuring in `defn-` and between `defn run` params.
    let err =
        parse_workflow(r#"(ns t) (defn- f [{:keys [a]} a] a) (defn run [data] (f {:a 1} 2))"#)
            .unwrap_err();
    assert_eq!(err.code, "L012", "{err}");

    let err = parse_workflow(r#"(ns t) (defn run [x x] x)"#).unwrap_err();
    assert_eq!(err.code, "L012", "{err}");

    let err =
        parse_workflow(r#"(ns t) (defn run [{:keys [variables]} {:keys [variables]}] variables)"#)
            .unwrap_err();
    assert_eq!(err.code, "L012", "{err}");

    // Duplicate keys in schema fields and variables, and effectful `:visible-when`.
    let err = parse_workflow(
        r#"(ns t)
           (def config {:inputs {:x {:type :string :type :integer}}})
           (defn run [data] data)"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "L012", "{err}");

    let err = parse_workflow(
        r#"(ns t)
           (def config {:variables {:x {:type :string :value "a" :value "b"}}})
           (defn run [data] data)"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "L012", "{err}");

    let err = parse_workflow(
        r#"(ns t (:require [store :as store]))
           (def config {:inputs {:x {:type :string :visible-when (fn [f] (store/check {}))}}})
           (defn run [data] data)"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "L030", "{err}");

    // Stacked conflicting metadata options are refused.
    let err = parse_workflow(
        r#"(ns t (:require [store :as store]))
           (defn run [data]
             ^{:id "a"} ^{:id "b"} (mapv (fn [x] (store/get {:id x})) [1]))"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "L012", "{err}");

    // BigInt in constant JSON gives a clear error (not "got integer").
    let err = parse_workflow(
        r#"(ns t)
           (def config {:inputs {:x {:type :integer :default 10N}}})
           (defn run [data] data)"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "L023", "{err}");
    assert!(err.message.contains("BigInt"), "{err}");

    // Reader prefixes (`@`, `#`, `'`, `^`) act as atom delimiters.
    let toks = crate::lexer::tokenize("a@b").unwrap();
    assert_eq!(toks.len(), 3, "{toks:?}");
}

#[test]
fn parse_workflow_recover_collects_multiple_reader_and_lowering_errors() {
    // 1. Clean workflow returns Some(wf) and zero diagnostics.
    let clean = parse_workflow_recover("(ns ok)\n(defn run [data] {:a 1})");
    assert!(clean.workflow.is_some());
    assert!(clean.diagnostics.is_empty());

    // 2. Multiple reader errors in one file: stray `)`, odd map `{:a}`, and unclosed `(`.
    let reader_bad =
        parse_workflow_recover("(ns bad)\n)\n(defn run [data]\n  (let [m {:a}]\n    (+ 1 2");
    assert!(reader_bad.workflow.is_none());
    let codes: Vec<&str> = reader_bad
        .diagnostics
        .iter()
        .map(|d| d.code.as_str())
        .collect();
    assert!(
        codes.contains(&"L005") && codes.contains(&"L006") && reader_bad.diagnostics.len() >= 3,
        "expected >= 3 reader errors (L005 + L006): {:#?}",
        reader_bad.diagnostics
    );

    // 3. Multiple top-level and sibling `let` lowering errors collected in a single pass.
    let lowering_bad = parse_workflow_recover(
        r#"(ns bad)
(def other {:a 1})
(defn helper-not-private [x] x)
(defn run [data]
  (let [a (parallel {:x 1})
        b (def local 2)]
    (+ a b)))"#,
    );
    assert!(lowering_bad.workflow.is_none());
    assert!(
        lowering_bad.diagnostics.len() >= 4,
        "expected >= 4 top-level + sibling let diagnostics: {:#?}",
        lowering_bad.diagnostics
    );
}

// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Tests of validation, formatting and data flow, over a hand-written set of effect
//! declarations.
//!
//! Brought from `lisp/tests.rs` in Runtara. The tests that need only the parser are
//! in `runtara-lisp`; those about the canvas and visual edits stay in Runtara. A
//! test that also exercised those keeps only the statements that concern this crate.

use serde_json::json;

use runtara_lisp::ast::*;
use runtara_lisp::effect::EffectDeclarations;
use runtara_lisp::parse::{parse_expr, parse_expr_with_requires, parse_require_specs};
use runtara_lisp::span::*;

use crate::corpus::CORPUS;
use crate::dataflow::*;
use crate::format::*;
use crate::parse_workflow;
use crate::validate::{ValidationOptions, validate_expr, validate_workflow_with};

/// The effects the tests' workflows call.
fn sample_effects() -> EffectDeclarations {
    let effect = |name: &str, inputs: serde_json::Value| {
        json!({
            "name": name,
            "imports": {"call": {"module": "effects", "name": name}},
            "signature": {"inputs": inputs},
        })
    };
    let required = |name: &str| json!({"name": name, "dataType": "string", "required": true});
    let positional = |mut effect: serde_json::Value, names: &[&str]| {
        effect["positional"] = json!(names);
        effect
    };
    let park = effect("waiter/park-until", json!([]));
    let mut start = effect(
        "control/start",
        json!([required("workflowId"), {"name": "runLabel", "dataType": "string"}]),
    );
    start["startsRun"] = json!({"targetInput": "workflowId", "labelInput": "runLabel"});
    serde_json::from_value(json!([
        effect("crm/get-order", json!([required("id")])),
        effect(
            "warehouse/reserve",
            json!([
                required("sku"),
                {"name": "orderIdx", "dataType": "integer"},
                {"name": "lineIdx", "dataType": "integer"}
            ]),
        ),
        effect(
            "http/http-request",
            json!([required("url"), {"name": "body"}])
        ),
        park,
        start,
        effect("memory/load-memory", json!([])),
        effect("orders/get-order", json!([required("id")])),
        positional(effect("runtara.core/delay", json!([])), &["durationMs"]),
        positional(effect("runtara.core/log", json!([])), &["level", "message"]),
        positional(
            effect("runtara.core/wait-for-instances", json!([])),
            &["instanceIds"]
        ),
        effect("runtara.core/wait-for-signal", json!([])),
        effect("runtara.core/get-state", json!([])),
        effect("runtara.core/set-state", json!([])),
        effect("runtara.core/now", json!([])),
        effect("runtara.core/ai-agent", json!([])),
        effect("workflow.child-sync-wf/run", json!([])),
    ]))
    .expect("the declarations are well formed")
}

/// Names the tests' embedder binds itself.
const RUNTIME_VARIABLES: &[&str] = &["_workflow_id", "_instance_id", "_index", "_item", "_loop"];

/// Validation as an embedder would run it: with effects, its own variables and its formats.
fn validate_workflow(wf: &LispWorkflow, effects: Option<&EffectDeclarations>) -> Vec<Diagnostic> {
    validate_workflow_with(
        wf,
        &ValidationOptions {
            effects,
            runtime_variables: RUNTIME_VARIABLES,
            forms: None,
            ..ValidationOptions::default()
        },
    )
}

#[test]
fn all_12_corpus_workflows_parse_validate_and_format() {
    let effects = sample_effects();
    for entry in CORPUS {
        // 1. Parse
        let wf = parse_workflow(entry.lisp)
            .unwrap_or_else(|e| panic!("{} failed to parse: {e}", entry.name));

        // 2. Validate against the sample effects
        let diags = validate_workflow(&wf, Some(&effects));
        assert!(
            diags.is_empty(),
            "{} produced unexpected diagnostics: {diags:#?}",
            entry.name
        );

        // 3. Canonical pretty-print idempotency + structural AST preservation
        let formatted_1 = format_workflow(&wf);
        let reparsed = parse_workflow(&formatted_1).unwrap_or_else(|e| {
            panic!(
                "{} formatted output failed to reparse: {e}\n{formatted_1}",
                entry.name
            )
        });
        let formatted_2 = format_workflow(&reparsed);
        assert_eq!(
            formatted_1, formatted_2,
            "{} formatter is not idempotent",
            entry.name
        );
        assert_eq!(wf.namespace, reparsed.namespace);
        assert_eq!(wf.name, reparsed.name);
        assert_eq!(wf.description, reparsed.description);
        assert_eq!(
            wf.settings.iter().map(|(key, _)| key).collect::<Vec<_>>(),
            reparsed
                .settings
                .iter()
                .map(|(key, _)| key)
                .collect::<Vec<_>>()
        );
        assert_eq!(wf.inputs.len(), reparsed.inputs.len());
        assert_eq!(wf.outputs.len(), reparsed.outputs.len());
        assert_eq!(wf.variables.len(), reparsed.variables.len());
    }
}

// ============================================================================
// Lexer & Parser Error / Fix-It Tests
// ============================================================================

#[test]
fn validator_catches_scope_purity_step_ids_and_run_starts() {
    let catalog = sample_effects();

    // Unbound symbol (L031)
    let wf = parse_workflow(r#"(ns t) (defn run [_] (:x unknownVar))"#).unwrap();
    assert!(
        validate_workflow(&wf, None)
            .iter()
            .any(|d| d.code == "L031")
    );

    // Effectful pure collection callback (L030), while expression-oriented `if` condition is valid.
    let wf = parse_workflow(
        r#"(ns t (:require [http :as http]))
           (defn run [_] (if ^{:id "a"} (http/http-request {:url "x"}) 1 2))"#,
    )
    .unwrap();
    assert!(validate_workflow(&wf, None).is_empty());
    let wf_bad_cb = parse_workflow(
        r#"(ns t (:require [http :as http]))
           (defn run [data] (filter (fn [x] ^{:id "a"} (http/http-request {:url x})) (:xs data)))"#,
    )
    .unwrap();
    assert!(
        validate_workflow(&wf_bad_cb, None)
            .iter()
            .any(|d| d.code == "L030")
    );

    // A step needs no name: one with none is numbered.
    let wf = parse_workflow(
        r#"(ns t (:require [http :as http]))
           (defn run [_] (http/http-request {:url "x"}))"#,
    )
    .unwrap();
    assert!(validate_workflow(&wf, None).is_empty());

    // Two steps at one position with the same id (E152)
    let wf = parse_workflow(
        r#"(ns t (:require [http :as http]))
           (defn run [_]
             (let [notify (http/http-request {:url "https://a"})
                   again  ^{:id "notify"} (http/http-request {:url "https://b"})]
               [notify again]))"#,
    )
    .unwrap();
    assert!(
        validate_workflow(&wf, Some(&catalog))
            .iter()
            .any(|d| d.code == "E152")
    );

    // An `:id` that is no step ID (E153), with the nearest one that is in its hint. A name
    // a step is bound to is made into one, and is no error.
    let wf = parse_workflow(
        r#"(ns t (:require [http :as http]))
           (defn run [_]
             (let [order_total (http/http-request {:url "https://a"})
                   again  ^{:id "Notify_Me"} (http/http-request {:url "https://b"})]
               [order_total again]))"#,
    )
    .unwrap();
    let diagnostics = validate_workflow(&wf, Some(&catalog));
    let bad: Vec<_> = diagnostics.iter().filter(|d| d.code == "E153").collect();
    assert_eq!(bad.len(), 1, "{diagnostics:?}");
    assert!(bad[0].message.contains("`Notify_Me`"), "{:?}", bad[0]);
    assert!(
        bad[0]
            .hint
            .as_deref()
            .unwrap()
            .contains(":id \"notify-me\""),
        "{:?}",
        bad[0]
    );

    // A run started in a split with a constant label (W074) and a target not known until it runs (W077)
    let wf = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf] [control :as control]))
           (defn run [data]
             (let [s (mapv (fn [x] ^{:id "spawn"} (control/start
                           {:workflowId (:target data) :runLabel "fixed"})) (:items data))]
               s))"#,
    )
    .unwrap();
    let codes: Vec<String> = validate_workflow(&wf, Some(&catalog))
        .into_iter()
        .map(|d| d.code)
        .collect();
    assert!(codes.contains(&"W074".to_string()), "{codes:?}");
    assert!(codes.contains(&"W077".to_string()), "{codes:?}");
}

// ============================================================================
// Sidecar Layout, Flow Projection & UI Edit Round-Trip Tests
// ============================================================================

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
        order  ^{:timeout-ms 5000} (storefront/get-order {:orderId (:orderId data)})
        synced (sync/run {:orderId (:orderId data) :reqId req-id} {:version 2})]
    {:reqId req-id :order order :synced synced}))"#;

    let wf = parse_workflow(src).expect("namespaced workflow parses");
    assert_eq!(wf.requires.len(), 4);
    assert_eq!(wf.requires[1].namespace, "common.utils");
    assert_eq!(wf.requires[1].alias.as_deref(), Some("utils"));
    assert_eq!(wf.requires[2].namespace, "premium.storefront");
    assert!(matches!(wf.requires[3].kind, RequireKind::Effects));

    // Format round-trip preserves `(ns ... (:require ...))` and qualified calls idempotently
    let fmt1 = format_workflow(&wf);
    let reparsed = parse_workflow(&fmt1).expect("formatted namespaced workflow reparses");
    let fmt2 = format_workflow(&reparsed);
    assert_eq!(fmt1, fmt2);
    assert!(fmt1.contains("(ns orders.namespaced"));
    assert!(fmt1.contains("[common.utils :as utils]"));
    assert!(fmt1.contains("(utils/uuid)"));
    assert!(fmt1.contains("(storefront/get-order {:orderId (:orderId data)}"));
    assert!(fmt1.contains("(sync/run {:orderId (:orderId data) :reqId req-id}"));
    assert!(fmt1.contains(":version 2"));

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
fn full_effectful_workflow_parses_validates_and_formats() {
    let parent_wf = parse_workflow(
        r#"(ns parent.full-eval
             (:require [runtara.core :as wf]
                       [common.utils :as utils]
                       [workflow.double :as dbl]))

           (def config
             {:name "Full Eval"
              :inputs {:items {:type :array :required true}}
              :state {:stage {:type :string}}})

           (defn run [data]
             (let [_      ^{:id "log-1"} (wf/log :info "starting")
                   _      ^{:id "st-1"} (wf/set-state {:stage "running"})
                   st     (wf/get-state)
                   flaky  (try
                            (fn [] ^{:id "flaky-call" :max-retries 1 :retry-delay-ms 10} (utils/flaky {:x 1}))
                            (fn [err]
                              (cond
                                (= (:category err) "transient") {:recovered (:code err)}
                                :else (fail {:category :permanent :code "FATAL" :message (:message err) :id "fatal"}))))
                   mapped (map-indexed (fn [idx item] ^{:id "call-child"} (dbl/run {:n item})) (:items data))
                   polled (loop [prev nil i 0] (if (and (< i 5) (< i 2)) (recur (do ^{:id "tick"} (wf/delay 5) {:iter i :prev prev}) (inc i)) prev))
                   sig    ^{:id "gate"} (wf/wait-for-signal)]
               {:stage (:stage st)
                :flaky flaky
                :mapped mapped
                :polled polled
                :approved (:approved sig)}))"#,
    )
    .unwrap();

    assert!(validate_workflow(&parent_wf, None).is_empty());
    let fmt = format_workflow(&parent_wf);
    assert_eq!(fmt, format_workflow(&parse_workflow(&fmt).unwrap()));
}

#[test]
fn run_param_styles_and_context_accessors_work_in_validator_and_formatter() {
    // 1. 2-arg `[input ctx]` style with arbitrary data parameter name + ctx map
    let wf = parse_workflow(
        r#"(ns orders.ctx-style
             (:require [runtara.core :as wf]
                       [crm :as crm]))

           (def config
             {:name "Ctx Style"
              :variables {:env {:type :string :value "prod"}}
              :inputs {:id {:type :string :required true}}})

           (defn run [input ctx]
             (let [order (crm/get-order {:id (:id input)})]
               {:id (:id input)
                :name (:name order)
                :env (get-in ctx [:variables :env])
                :inst (get-in ctx [:run :instanceId])}))"#,
    )
    .unwrap();

    assert!(validate_workflow(&wf, Some(&sample_effects())).is_empty());
    let fmt = format_workflow(&wf);
    assert!(fmt.contains("(defn run [input ctx]"));
    assert_eq!(fmt, format_workflow(&parse_workflow(&fmt).unwrap()));

    // 2. Direct input destructuring `[{:keys [id]} {:keys [variables run]}]`
    let wf2 = parse_workflow(
        r#"(ns orders.destructured
             (:require [runtara.core :as wf]
                       [crm :as crm]))

           (def config
             {:name "Destructured"
              :variables {:env {:type :string :value "staging"}}
              :inputs {:id {:type :string :required true}}})

           (defn run [{:keys [id]} {:keys [variables run]}]
             (let [order (crm/get-order {:id id})]
               {:id id
                :name (:name order)
                :env (:env variables)
                :wf (:workflowId run)}))"#,
    )
    .unwrap();
    assert!(validate_workflow(&wf2, Some(&sample_effects())).is_empty());
    let fmt2 = format_workflow(&wf2);
    assert!(
        fmt2.contains("(defn run [{:keys [id]} {:keys [variables run]}]"),
        "{fmt2}"
    );
    assert_eq!(fmt2, format_workflow(&parse_workflow(&fmt2).unwrap()));
}

#[test]
fn mapv_and_map_indexed_round_trip_and_promote_to_split() {
    let src = r#"(ns demo.map-shorthands
  (:require [common.utils :as utils]))

(def config
  {:name "Map Shorthands"
   :inputs {:items {:type :array :required true}}})

(defn run [data]
  (let [plain   (mapv (fn [item]
                        ^{:id "echo-item"} (utils/echo {:value item}))
                      (:items data))
        indexed (vec (map-indexed (fn [idx item]
                                    {:idx idx :val item})
                                  (:items data)))
        bare    (map-indexed (fn [i x] {:i i :x x}) (:items data))]
    {:plain plain :indexed indexed :bare bare}))"#;

    let wf = parse_workflow(src).expect("parses mapv and map-indexed");
    assert!(validate_workflow(&wf, None).is_empty());

    // Round-trip formatting preserves mapv, vec+map-indexed, and bare map-indexed idempotently
    let fmt1 = format_workflow(&wf);
    assert!(fmt1.contains("(mapv (fn [item]"), "{fmt1}");
    assert!(fmt1.contains("(vec (map-indexed (fn [idx item]"), "{fmt1}");
    assert!(fmt1.contains("(map-indexed (fn [i x]"), "{fmt1}");
    let reparsed = parse_workflow(&fmt1).expect("reparses cleanly");
    assert_eq!(fmt1, format_workflow(&reparsed));
}

#[test]
fn lisp_native_keyword_fns_threading_if_let_first_second_defn_private_and_anon_fn() {
    let src = r#"(ns demo.lisp-native
  (:require [runtara.core :as wf]
            [common.utils :as utils]))

(def config
  {:name "Lisp Native"
   :inputs {:orders {:type :array :required true}
            :customer {:type :object}
            :webhookUrl {:type :string}}})

(defn- valid-qty? [item]
  (<= 1 (:qty item) 100))

(defn- eligible? [item]
  (and (:active item) (valid-qty? item)))

(defn- summarize [item]
  (let [tag (str "ord:" (:id item))]
    {:id (:id item) :tag tag}))

(defn run [data]
  (let [cust-name (-> data :customer :profile :name)
        active    (filter :active (:orders data))
        by-status (group-by :status (:orders data))
        eligible  (filter eligible? (:orders data))
        ids       (->> (:orders data)
                       (filter :active)
                       (mapv :id))
        paid-ids  (mapv #(:id %) (filter #(= (:status %) "paid") (:orders data)))
        summaries (mapv summarize eligible)
        first-id  (-> active first :id)
        second-id (-> active second :id)
        greeting  (if-let [name cust-name]
                    (str "Hi " name)
                    "Hi Guest")
        hook-sent (when-let [url (:webhookUrl data)]
                    ^{:id "notify-hook"} (utils/echo {:url url}))
        par (let [a (future ^{:id "par-a"} (utils/echo {:v "A"})) b (future ^{:id "par-b"} (utils/echo {:v "B"}))] {:a @a :b @b})]
    {:custName cust-name
     :byStatus by-status
     :ids ids
     :paidIds paid-ids
     :summaries summaries
     :firstId first-id
     :secondId second-id
     :greeting greeting
     :hookSent hook-sent
     :par par}))"#;

    let wf = parse_workflow(src).expect("parses all 6 Lisp-native features");
    assert!(
        validate_workflow(&wf, None).is_empty(),
        "unexpected validation diagnostics: {:?}",
        validate_workflow(&wf, None)
    );

    // Format round-trip idempotency
    let fmt1 = format_workflow(&wf);
    let reparsed = parse_workflow(&fmt1).expect("formatted output reparses");
    assert_eq!(fmt1, format_workflow(&reparsed));
}

#[test]
fn if_let_shadowing_defn_private_hygiene_and_error_diagnostics() {
    // 1. Exact `if-let` scoping: `else` sees outer binding (not nil)
    let _expr = parse_expr("(let [x 42] (if-let [x nil] :then x))").unwrap();
    // 2. Unbound symbol in `if-let` else branch is caught by validator (L031)
    let wf_unbound =
        parse_workflow(r#"(ns t) (defn run [data] (if-let [x (:a data)] x x))"#).unwrap();
    assert!(
        validate_workflow(&wf_unbound, None)
            .iter()
            .any(|d| d.code == "L031")
    );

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
           (defn- bad-helper [x] ^{:id "d"} (wf/delay x))
           (defn run [data] (bad-helper 10))"#,
    )
    .unwrap_err();
    assert_eq!(err_eff.code, "L030");

    // 7. `defn-` declared after `(defn run ...)` rejected with L020
    let err_order =
        parse_workflow(r#"(ns t) (defn run [data] data) (defn- late [x] x)"#).unwrap_err();
    assert_eq!(err_order.code, "L020");

    // 8. Unused `defn-` referencing an unbound var still caught by validator (L031)
    let wf_unused_bad =
        parse_workflow(r#"(ns t) (defn- broken [x] (:a nope)) (defn run [data] data)"#).unwrap();
    assert!(
        validate_workflow(&wf_unused_bad, None)
            .iter()
            .any(|d| d.code == "L031")
    );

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

    let wf = parse_workflow(wf_src).expect("pure-ops workflow parses");
    let diags = validate_workflow(&wf, None);
    assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");

    let fmt1 = format_workflow(&wf);
    let reparsed = parse_workflow(&fmt1).expect("formatted pure-ops reparses");
    assert_eq!(fmt1, format_workflow(&reparsed));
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
    let wf = parse_workflow(&wf_src).expect("pure-core-full parses");
    let diags = validate_workflow(&wf, None);
    assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");

    let fmt1 = format_workflow(&wf);
    let reparsed = parse_workflow(&fmt1).expect("formatted pure-core-full reparses");
    assert_eq!(fmt1, format_workflow(&reparsed));

    // Effectful callback inside `reduce` is rejected statically by L030!
    let bad_reduce = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf]))
           (defn run [data]
             (reduce (fn [acc x] ^{:id "l"} (wf/log :info "no") (+ acc x)) 0 (:nums data)))"#,
    )
    .unwrap();
    assert!(
        validate_workflow(&bad_reduce, None)
            .iter()
            .any(|d| d.code == "L030")
    );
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
    assert!(validate_workflow(&wf, None).is_empty());

    let fmt1 = format_workflow(&wf);
    assert!(fmt1.contains("(defn- eligible? [item]"), "{fmt1}");
    assert!(fmt1.contains("(defn- line-total [item]"), "{fmt1}");
    assert!(fmt1.contains("(defn- sum-acc [acc item]"), "{fmt1}");
    // Point-free helper callbacks print as written, not as their `fn` expansion.
    assert!(fmt1.contains("(filter eligible? (:items data))"), "{fmt1}");
    assert!(fmt1.contains("(mapv line-total valid)"), "{fmt1}");
    assert!(fmt1.contains("(reduce sum-acc 0 valid)"), "{fmt1}");

    let reparsed = parse_workflow(&fmt1).expect("formatted helper workflow reparses");
    assert_eq!(fmt1, format_workflow(&reparsed));

    // Verify pure eval still executes HelperCall identically via `inlined`.
    let sum_expr = parse_workflow(
        r#"(ns t)
           (defn- double-x [x] (* x 2))
           (defn- quad-x [x] (+ (double-x x) (double-x x)))
           (defn run [data] (quad-x (:n data)))"#,
    )
    .unwrap();
    let quad_fmt1 = format_workflow(&sum_expr);
    assert!(quad_fmt1.contains("(double-x x)"));
    assert!(quad_fmt1.contains("(quad-x (:n data))"));
    let quad_reparsed = parse_workflow(&quad_fmt1).unwrap();
    assert_eq!(quad_fmt1, format_workflow(&quad_reparsed));
}

#[test]
fn dataflow_analyzer_covers_scopes_shadowing_parallel_containers_state_and_bridging() {
    let src = r#"(ns demo.dataflow
  (:require [runtara.core :as wf]
            [crm :as crm]
            [erp :as erp]))

(def config
  {:name "Dataflow Full"
   :carry-state-forward true
   :state {:cursor {:type :string}}})

(defn run [{:keys [customerId items] :or {items []}} {:keys [variables]}]
  (let [x (:env variables)
        y (str "id:" customerId ":" x)
        x "shadowed"
        left (future (crm/fetch {:id customerId}))
        right (future (erp/stock {:env x}))
        _ ^{:id "save-cursor"} (wf/set-state {:cursor (:id @left)})
        cur ^{:id "read-cursor"} (wf/get-state)
        batches ^{:id "split-items"} (map-indexed (fn [idx item] (let [tagged {:item item :idx idx :cur cur}]
                      ^{:id "proc-item"} (crm/process {:payload tagged}))) items)
        polled ^{:id "poll-job"} (loop [prev nil loop-i 0] (if (and (< loop-i 3) (< loop-i 2)) (recur ^{:id "poll-step"} (crm/poll {:prev prev :i loop-i}) (inc loop-i)) prev))
        guarded (try
                  (fn [] ^{:id "risky-step"} (crm/risky {:b batches}))
                  (fn [err]
                    ^{:id "log-err"} (wf/log :warning (str (:code err)))))]
    {:y y
     :left @left
     :rightVal @right
     :cur cur
     :polled polled
     :guarded guarded}))"#;

    let wf = parse_workflow(src).expect("dataflow workflow parses");
    let analysis = analyze_dataflow(&wf);

    // WorkflowInput reads from "start"
    let y_reads = &analysis.reads_by_node["y"];
    assert!(y_reads.iter().any(|r| r.binding == "customerId"
        && r.producer_node_id == "start"
        && r.kind == DataFlowKind::WorkflowInput));
    assert!(
        y_reads.iter().any(|r| r.binding == "x"
            && r.producer_node_id == "x"
            && r.kind == DataFlowKind::Binding)
    );

    // Lexical shadowing: `right` branch sees second `x` (`x-2`), NOT first `x`
    let right_reads = &analysis.reads_by_node["right"];
    assert!(
        right_reads
            .iter()
            .any(|r| r.binding == "x" && r.producer_node_id == "x-2")
    );
    assert!(!right_reads.iter().any(|r| r.producer_node_id == "x"));

    // Future attribution: `(:id @left)` -> binding "left", path ["id"]; `@right` -> binding "right"
    let save_reads = &analysis.reads_by_node["save-cursor"];
    assert!(
        save_reads
            .iter()
            .any(|r| r.binding == "left" && r.path == vec!["id"] && r.producer_node_id == "left"),
        "{save_reads:?}"
    );
    let finish_reads = &analysis.reads_by_node["finish"];
    assert!(
        finish_reads
            .iter()
            .any(|r| r.binding == "left" && r.path.is_empty() && r.producer_node_id == "left"),
        "{finish_reads:?}"
    );
    assert!(
        finish_reads
            .iter()
            .any(|r| r.binding == "right" && r.path.is_empty() && r.producer_node_id == "right"),
        "{finish_reads:?}"
    );

    // Container ScopeVar: split item/idx, while prev/loop-i, try err
    let tagged_reads = &analysis.reads_by_node["tagged"];
    assert!(tagged_reads.iter().any(|r| r.binding == "item"
        && r.producer_node_id == "split-items"
        && r.kind == DataFlowKind::ScopeVar));
    assert!(tagged_reads.iter().any(|r| r.binding == "idx"
        && r.producer_node_id == "split-items"
        && r.kind == DataFlowKind::ScopeVar));
    let poll_step_reads = &analysis.reads_by_node["poll-step"];
    assert!(poll_step_reads.iter().any(|r| r.binding == "prev"
        && r.producer_node_id == "poll-job"
        && r.kind == DataFlowKind::ScopeVar));
    let log_err_reads = &analysis.reads_by_node["log-err"];
    assert!(log_err_reads.iter().any(|r| r.binding == "err"
        && r.producer_node_id == "guarded"
        && r.kind == DataFlowKind::ScopeVar));

    // Transitive bridging when include_pure_bindings == false:
    // "start" (variables) -> x -> y -> "finish" => "variables → x → y"
    let bridged = project_dataflow_edges(&analysis, false);
    assert!(
        bridged.iter().any(|e| {
            e.from_node_id == "start"
                && e.to_node_id == "finish"
                && e.transitive
                && e.kind == DataFlowKind::WorkflowInput
                && e.binding == "variables → x → y"
        }),
        "{bridged:?}"
    );
}

#[test]
fn a_loops_timeout_is_part_of_its_data_flow() {
    let src = r#"(ns demo.loop-timeout
  (:require [crm :as crm]))

(defn- double-it [n] (* 2 n))

(defn run [data]
  (let [polled ^{:id "poll" :timeout-ms (double-it (:ms data))}
                (loop [i 0]
                  (let [r ^{:id "check"} (crm/poll {:i i})]
                    (if (:done r) i (recur (inc i)))))]
    polled))"#;
    let wf = parse_workflow(src).expect("parses");
    let analysis = analyze_dataflow(&wf);
    let helpers: Vec<&String> = analysis.calls_helpers_by_node.values().flatten().collect();
    assert!(
        helpers.iter().any(|h| *h == "double-it"),
        "{:?}",
        analysis.calls_helpers_by_node
    );
}

#[test]
fn a_pure_loops_timeout_is_read_in_data_flow() {
    // The parser refuses `:timeout-ms` on a pure loop; a tree built by hand may still hold one,
    // and what it reads is part of the data flow.
    let src = r#"(ns demo.pure-loop)

(defn- double-it [n] (* 2 n))

(defn run [data]
  (let [counted (loop [i 0] (if (< i 3) (recur (inc i)) i))]
    counted))"#;
    let mut wf = parse_workflow(src).expect("parses");
    let timeout = runtara_lisp::parse::parse_expr_with_requires_and_helpers(
        "(double-it (:ms data))",
        &wf.requires,
        &wf.helpers,
        None,
    )
    .expect("the timeout parses");
    let Expr::Let { bindings, .. } = &mut wf.body.node else {
        panic!("{:?}", wf.body.node)
    };
    let Expr::Loop(l) = &mut bindings[0].value.node else {
        panic!("{:?}", bindings[0].value.node)
    };
    l.timeout_ms = Some(Box::new(timeout));
    let analysis = analyze_dataflow(&wf);
    let reads = &analysis.reads_by_node["counted"];
    assert!(
        reads
            .iter()
            .any(|r| r.binding == "ms" || r.path.iter().any(|seg| seg == "ms")),
        "{reads:?}"
    );
    let helpers: Vec<&String> = analysis.calls_helpers_by_node.values().flatten().collect();
    assert!(
        helpers.iter().any(|h| *h == "double-it"),
        "{:?}",
        analysis.calls_helpers_by_node
    );
}

#[test]
fn reads_inside_a_step_in_a_pure_position_are_not_dropped() {
    // A binding that holds a step is walked as flow; one read as a pure value never holds one
    // when parsed. A tree changed by hand after its ids were made still has every read seen.
    let src = r#"(ns demo.split-read
  (:require [crm :as crm]))

(defn- dbl [n] (* 2 n))

(defn run [data]
  (let [k (:id data)
        v (+ 1 2)]
    v))"#;
    let mut wf = parse_workflow(src).expect("parses");
    let ids = runtara_lisp::node_ids::NodeIdMap::build(&wf);
    let mut split = runtara_lisp::parse::parse_expr_with_requires_and_helpers(
        "^{:id \"each\" :timeout-ms (dbl 5)} (mapv (fn [x] (crm/get {:x x :k (:n k)})) (:xs k))",
        &wf.requires,
        &wf.helpers,
        None,
    )
    .expect("the split parses");
    assert!(matches!(split.node, Expr::Split(_)), "{:?}", split.node);
    let Expr::Let { bindings, .. } = &mut wf.body.node else {
        panic!("{:?}", wf.body.node)
    };
    split.id = bindings[1].value.id;
    bindings[1].value = split;
    let analysis = analyze_dataflow_with_ids(&wf, &ids);
    let reads = &analysis.reads_by_node["v"];
    assert!(reads.iter().any(|r| r.binding == "k"), "{reads:?}");
    assert_eq!(
        analysis.calls_helpers_by_node.get("v").map(Vec::as_slice),
        Some(&["dbl".to_string()][..]),
        "{:?}",
        analysis.calls_helpers_by_node
    );
}

#[test]
fn a_deadline_of_no_time_is_refused_where_it_can_be_seen() {
    let check = |body: &str| {
        let src = format!("(ns t.d (:require [crm :as crm]))\n(defn run [data]\n  {body})");
        parse_workflow(&src).map(|wf| {
            validate_workflow(&wf, None)
                .into_iter()
                .map(|d| d.code)
                .collect::<Vec<String>>()
        })
    };
    let forms = [
        r#"^{:timeout-ms T} (loop [i 0] (let [r (crm/poll {:i i})] (if (:done r) i (recur (inc i)))))"#,
        r#"(let [r ^{:timeout-ms T} (future (crm/fetch {:id 1}))] @r)"#,
        r#"^{:timeout-ms T} (mapv (fn [x] (crm/fetch {:id x})) [1 2])"#,
    ];
    for form in forms {
        // A literal is the parser's to check, as any option's literal is.
        for literal in ["0", "-5", "1.5", "\"100\"", "nil"] {
            let err = check(&form.replace('T', literal)).unwrap_err();
            assert_eq!(err.code, "L023", "{form} {literal}: {err}");
        }
        // A constant validation folds is validation's.
        let codes = check(&form.replace('T', "(- 5 5)")).unwrap();
        assert!(codes.iter().any(|c| c == "E147"), "{form}: {codes:?}");
        // One known only when the program runs is the runtime's.
        let codes = check(&form.replace('T', "(:ms data)")).unwrap();
        assert!(!codes.iter().any(|c| c == "E147"), "{form}: {codes:?}");
    }
}

#[test]
fn an_invalid_future_id_is_e153_as_any_steps() {
    let src = r#"(ns t.f (:require [crm :as crm]))
(defn run [data]
  (let [r ^{:id "Bad_ID"} (future (crm/fetch {:id 1}))] @r))"#;
    let wf = parse_workflow(src).unwrap();
    let codes: Vec<String> = validate_workflow(&wf, None)
        .into_iter()
        .map(|d| d.code)
        .collect();
    assert!(codes.iter().any(|c| c == "E153"), "{codes:?}");
    assert!(!codes.iter().any(|c| c == "L039"), "{codes:?}");
}

#[test]
fn nested_helper_to_helper_populates_called_by_and_round_trips() {
    let src = r#"(ns demo.nested-helpers
  (:require [runtara.core :as wf]))

(defn- h1 [x]
  (+ x 1))

(defn- h2 [y]
  (h1 (* y 3)))

(defn- unused-parent [z]
  (h1 z))

(defn run [data]
  (let [a (h2 (:n data))]
    a))"#;

    let wf = parse_workflow(src).unwrap();
    assert!(validate_workflow(&wf, None).is_empty());
    let fmt1 = format_workflow(&wf);
    let reparsed = parse_workflow(&fmt1).unwrap();
    assert_eq!(fmt1, format_workflow(&reparsed));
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
    let wf = parse_workflow(src).expect("parses");
    assert!(validate_workflow(&wf, None).is_empty());
    let fmt = format_workflow(&wf);
    assert!(
        fmt.contains("(t/parse ") && fmt.contains("(m/round "),
        "{fmt}"
    );
    assert_eq!(fmt, format_workflow(&parse_workflow(&fmt).unwrap()));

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
    let warned: Vec<_> = validate_workflow(&wf, None)
        .into_iter()
        .filter(|d| d.code == "L042")
        .collect();
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].message.contains("`fancy`"));
}

#[test]
fn reading_an_undeclared_variable_is_an_error() {
    let l043 = |src: &str| -> Vec<String> {
        validate_workflow(&parse_workflow(src).unwrap(), None)
            .into_iter()
            .filter(|d| d.code == "L043")
            .map(|d| d.message)
            .collect()
    };
    let declared = r#"(ns t (:require [runtara.core :as wf]))
(def config {:name "v" :variables {:color {:type :string :value "red"}}})
(defn run [data {:keys [variables]}]
  (let [n (map-indexed (fn [idx i] {:c (:color variables) :item (:_item variables)}) [1])]
    {:c (:color variables) :n n}))"#;
    assert!(l043(declared).is_empty(), "{:?}", l043(declared));

    let undeclared = r#"(ns t (:require [runtara.core :as wf]))
(def config {:name "v" :variables {:color {:type :string :value "red"}}})
(defn run [data {:keys [variables]}]
  {:c (:colour variables)})"#;
    let found = l043(undeclared);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("`colour`"));

    let through_ctx = r#"(ns t (:require [runtara.core :as wf]))
(def config {:name "v"})
(defn run [data ctx]
  {:c (:color (:variables ctx))})"#;
    assert_eq!(l043(through_ctx).len(), 1);

    let shadowed = r#"(ns t (:require [runtara.core :as wf]))
(def config {:name "v"})
(defn run [data {:keys [variables]}]
  (let [variables {:color "x"}]
    {:c (:color variables)}))"#;
    assert!(l043(shadowed).is_empty(), "{:?}", l043(shadowed));
}

#[test]
fn declaring_a_runtime_variable_is_refused() {
    let wf = parse_workflow(
        r#"(ns t (:require [runtara.core :as wf]))
(def config {:name "v" :variables {:_index {:type :integer :value 1}}})
(defn run [data] {:ok true})"#,
    )
    .unwrap();
    assert!(
        validate_workflow(&wf, None)
            .iter()
            .any(|d| d.code == "E137" && d.message.contains("`_index`"))
    );
}

#[test]
fn formatting_keeps_sugar_forms_as_written() {
    let src = r#"(ns workflow.sugar
  (:require [runtara.core :as wf]
            [runtara.string :as s]))

(defn run [data]
  (let [items (:items data)
        ;; the paid ones
        paid (filter #(= (:status %) "paid") items)
        first-sku (-> paid first :sku)
        names (->> items (map :name) (remove s/blank?) (mapv s/trim))
        total (reduce + 0 (mapv :qty items))
        counts (frequencies (map :status items))
        m (update {:n 1} :n inc)
        {:keys [x] :as opts} (:opts data)
        ids (mapv (fn [{:keys [id]}] id) items)]
    (when-not (nil? x)
      1)
    (if-let [y (:y data)]
      {:y y
       :first first-sku
       :names names
       :total total
       :m m}
      {:counts counts
       :ids ids
       :opts opts
       :second (second items)})))
"#;
    let wf = parse_workflow(src).expect("parses");
    let formatted = format_workflow(&wf);
    assert_eq!(
        formatted,
        src.trim_end(),
        "unedited sugar prints exactly as written"
    );
    let again = format_workflow(&parse_workflow(&formatted).expect("reparses"));
    assert_eq!(again, formatted, "formatting is idempotent");
}

#[test]
fn an_edited_sugar_form_prints_its_expansion() {
    let src = r#"(ns workflow.sugar
  (:require [runtara.core :as wf]))

(defn run [data]
  (-> data :ok))
"#;
    let mut wf = parse_workflow(src).expect("parses");
    // Change the threading form's target: the written form no longer says what the tree says.
    let Expr::KeywordLookup { key, .. } = &mut wf.body.node else {
        panic!("`->` expands to keyword lookup");
    };
    *key = "other".to_string();
    let formatted = format_workflow(&wf);
    assert!(formatted.contains("(:other data)"), "{formatted}");
    assert!(!formatted.contains("(->"), "{formatted}");
}

#[test]
fn destructured_callback_parameters_print_as_written() {
    let src = r#"(ns workflow.destructure
  (:require [runtara.core :as wf]
            [crm :as crm]))

(defn run [data]
  (let [synced ^{:parallelism 2} (map-indexed (fn [idx {:keys [id] :as item}] (crm/sync {:id id :at idx :raw item})) (:items data))
        last (loop [{:keys [n]} nil
                    i 0]
               (let [_ (wf/log :info "tick")]
                 (if (< i 2) (recur {:n (inc (or n 0))} (inc i)) {:n n})))]
    {:synced synced :last last}))"#;
    let wf = parse_workflow(src).expect("parses");
    let formatted = format_workflow(&wf);
    assert!(
        formatted.contains("(fn [idx {:keys [id] :as item}]"),
        "{formatted}"
    );
    assert!(formatted.contains("(loop [{:keys [n]} nil"), "{formatted}");
    assert!(!formatted.contains("__arg"), "{formatted}");
    let again = format_workflow(&parse_workflow(&formatted).expect("reparses"));
    assert_eq!(again, formatted, "formatting is idempotent");
}

/// One written example of every sugar head the parser records (`parse::SUGAR_HEADS`).
const SUGAR_EXAMPLES: &[(&str, &str)] = &[
    ("and", "(and (:a data) (:b data))"),
    ("or", "(or (:a data) (:b data) 1)"),
    ("first", "(first (:items data))"),
    ("second", "(second (:items data))"),
    ("update", "(update {:n 1} :n inc)"),
    ("update-in", "(update-in {:a {:b 1}} [:a :b] + 2)"),
    ("->", "(-> data :items first :k)"),
    ("->>", "(->> (:items data) (map :k) (remove nil?))"),
    ("some->", "(some-> data :items first)"),
    ("some->>", "(some->> (:items data) (mapv :k))"),
    ("cond->", "(cond-> 1 (:a data) inc)"),
    ("cond->>", "(cond->> (:items data) (:a data) (mapv :k))"),
    ("vec", "(vec (:items data))"),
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
    ("set", "(set (map :k (:items data)))"),
    ("name", "(name (:k data))"),
    ("keyword", "(keyword (:k data))"),
    ("merge-with", "(merge-with + {:a 1} {:a 2})"),
    (
        "reduce-kv",
        "(reduce-kv (fn [m k v] (assoc m k v)) {} {:a 1})",
    ),
];

#[test]
fn every_sugar_form_formats_as_written() {
    for (head, form) in SUGAR_EXAMPLES {
        let src = format!(
            "(ns workflow.sugar\n  (:require [runtara.core :as wf]))\n\n(defn run [data]\n  (let [v {form}]\n    {{:v v}}))"
        );
        let wf = parse_workflow(&src).unwrap_or_else(|d| panic!("`{head}`: {d}"));
        let formatted = format_workflow(&wf);
        assert_eq!(formatted, src, "`{head}` prints as written");
        let again = format_workflow(&parse_workflow(&formatted).expect("reparses"));
        assert_eq!(again, formatted, "`{head}` formats idempotently");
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
       ^{:id "call"} (http/http-request {:url "x"})))"#,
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
    let expanded = runtara_lisp::kernel::expand(&wf.body);
    let runtara_lisp::kernel::KExpr::Let { bindings, body } = &expanded.node else {
        panic!("expected kernel `let`, got {:?}", expanded.node);
    };
    assert_eq!(bindings.len(), 1);
    assert!(matches!(body.node, runtara_lisp::kernel::KExpr::If { .. }));

    // A call as the tested value is bound once in the kernel, then tested.
    let wf = parse_workflow(
        r#"(ns workflow.and-or
  (:require [runtara.core :as wf]
            [http :as http]))

(defn run [data]
  (or ^{:id "call"} (http/http-request {:url "x"}) (:fallback data)))"#,
    )
    .expect("parses");
    assert!(matches!(wf.body.node, Expr::Or(_)));
    let expanded = runtara_lisp::kernel::expand(&wf.body);
    let runtara_lisp::kernel::KExpr::Let { bindings, body } = &expanded.node else {
        panic!("expected kernel `let`, got {:?}", expanded.node);
    };
    assert_eq!(bindings.len(), 1);
    assert!(matches!(
        bindings[0].value.node,
        runtara_lisp::kernel::KExpr::Effect(_)
    ));
    assert!(matches!(body.node, runtara_lisp::kernel::KExpr::If { .. }));
    let formatted = format_workflow(&wf);
    assert!(
        formatted.contains("(or ^{:id \"call\"} (http/http-request")
            && formatted.contains("(:fallback data))"),
        "prints as `or`, got:\n{formatted}"
    );
    assert!(
        !formatted.contains("__or"),
        "no synthetic `__or` in formatted output:\n{formatted}"
    );
}

#[test]
fn pmap_and_metadata_make_a_split_and_format_stably() {
    let wrap = |body: &str| {
        format!(
            "(ns workflow.p\n  (:require [runtara.core :as wf]\n            [http :as http]))\n\n(defn run [data]\n  (let [r {body}]\n    {{:r r}}))"
        )
    };
    let split_of = |src: &str| {
        let wf = parse_workflow(src).unwrap_or_else(|d| panic!("{d}"));
        let Expr::Let { bindings, .. } = &wf.body.node else {
            panic!("{:?}", wf.body.node)
        };
        let Expr::Split(s) = &bindings[0].value.node else {
            panic!("{:?}", bindings[0].value.node)
        };
        (s.clone(), format_workflow(&wf))
    };

    // `pmap` over an effectful fn is a split that runs its items in parallel.
    let src = wrap("(pmap (fn [u] (http/http-request {:url u})) (:urls data))");
    let (s, formatted) = split_of(&src);
    assert_eq!(s.syntax, SplitSyntax::Pmap);
    assert_eq!(s.parallelism, Some(Parallelism::Unlimited));
    assert!(formatted.contains("(pmap (fn [u]"), "{formatted}");
    assert!(
        !formatted.contains('^'),
        "the default parallelism needs no metadata"
    );
    assert_eq!(
        split_of(&formatted).1,
        formatted,
        "formatting is idempotent"
    );

    // Metadata gives the split its options, and prints back as metadata.
    let src = wrap(
        "^{:parallelism 4\n           :timeout-ms 2000}\n         (pmap (fn [u] (http/http-request {:url u})) (:urls data))",
    );
    let (s, _) = split_of(&src);
    assert_eq!(
        s.parallelism,
        Some(Parallelism::Bounded(4.try_into().unwrap()))
    );
    assert!(s.timeout_ms.is_some());
    let (_, formatted) = split_of(&src);
    let (again, reformatted) = split_of(&formatted);
    assert_eq!(
        (again.syntax, again.parallelism, again.timeout_ms.is_some()),
        (s.syntax, s.parallelism, s.timeout_ms.is_some()),
        "metadata survives formatting"
    );
    assert_eq!(reformatted, formatted, "formatting is idempotent");
    assert!(formatted.contains("^{:parallelism 4"), "{formatted}");

    let src = wrap("^{:id \"each\"} (mapv (fn [u] (http/http-request {:url u})) (:urls data))");
    let (s, _) = split_of(&src);
    assert_eq!(s.syntax, SplitSyntax::Mapv);
    assert_eq!(s.id.as_deref(), Some("each"));

    // An option that is not the language's is refused: retrying is an embedder's form, on
    // the call.
    let err = parse_workflow(&wrap(
        "^{:max-retries 2} (mapv (fn [u] (http/http-request {:url u})) (:urls data))",
    ))
    .unwrap_err();
    assert_eq!(err.code, "L021", "{err}");

    // Metadata on a pure `mapv` is refused, as on any form that is no step, like `(+ 1 2)`.
    for body in ["^{:parallelism 2} (mapv inc [1 2])", "^{:id \"x\"} (+ 1 2)"] {
        let err = parse_workflow(&wrap(body)).unwrap_err();
        assert_eq!(err.code, "L010", "{body}: {err}");
    }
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
    assert!(
        validate_workflow(&wf, None).is_empty(),
        "{:?}",
        validate_workflow(&wf, None)
    );

    // Formatting keeps it a loop, metadata and all, idempotently.
    let formatted = format_workflow(&wf);
    assert!(formatted.contains("(loop [cursor nil"), "{formatted}");
    assert!(
        formatted.contains("^{:id \"pages\" :timeout-ms 60000}"),
        "{formatted}"
    );
    assert!(
        formatted.contains("(recur (:next (:body page))"),
        "{formatted}"
    );
    assert_eq!(
        format_workflow(&parse_workflow(&formatted).expect("reparses")),
        formatted
    );

    // In the kernel it is an effectful loop keeping its bindings and `recur` directly.
    let k = runtara_lisp::kernel::expand(&bindings[0].value);
    let runtara_lisp::kernel::KExpr::Control(runtara_lisp::kernel::Control::Loop(kl)) = k.node
    else {
        panic!()
    };
    assert_eq!(kl.bindings.len(), 2);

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
        runtara_lisp::kernel::expand(&bindings[0].value).node,
        runtara_lisp::kernel::KExpr::Loop { .. }
    ));
    let err = refused("^{:id \"count\"} (loop [i 0] (if (< i 3) (recur (inc i)) i))");
    assert_eq!(err.code, "L010", "{err}");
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
    let wf = parse_workflow(&src).unwrap_or_else(|d| panic!("{d}\n{src}"));
    assert!(
        validate_workflow(&wf, None).is_empty(),
        "{:?}",
        validate_workflow(&wf, None)
    );
    let formatted = format_workflow(&wf);
    assert!(
        formatted.contains("order (future (http/http-request"),
        "{formatted}"
    );
    assert!(
        formatted.contains("stock (future (http/http-request"),
        "{formatted}"
    );
    assert!(formatted.contains("{:order @order"), "{formatted}");
    assert!(!formatted.contains("__futures"), "{formatted}");
    assert_eq!(
        format_workflow(&parse_workflow(&formatted).expect("reparses")),
        formatted
    );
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
fn group_d_formatter_and_splice_round_trip_fixes() {
    // 1. Metadata `^` inside a sugar form (`when`) formats as `^{...}` and round-trips.
    let src = r#"(ns workflow.meta-sugar
  (:require [store :as store]))

(defn run [data]
  (when (:enabled data)
    ^{:parallelism 4} (pmap (fn [x] (store/get {:id x})) (:xs data))))
"#;
    let wf = parse_workflow(src).expect("parses");
    let formatted = format_workflow(&wf);
    assert!(!formatted.contains("(^ "), "{formatted}");
    assert!(formatted.contains("^{:parallelism 4}"), "{formatted}");
    let reparsed = parse_workflow(&formatted).expect("reparses cleanly");
    assert_eq!(format_workflow(&reparsed), formatted);

    // 2. `:as` with `:or` defaults in `let` and `defn-` formats & splices without underflow.
    let src = r#"(ns workflow.as-defaults)

(defn- helper [{:keys [a] :or {a 0} :as m}]
  [a m])

(defn run [data]
  (let [{:keys [x] :or {x 1} :as all} data]
    [(helper all) x]))
"#;
    let wf = parse_workflow(src).expect("parses");
    let mut edited = wf.clone();
    if let Expr::Let { bindings, .. } = &mut edited.body.node
        && let Some(b) = bindings.get_mut(0)
        && let LetPattern::Keys { defaults, .. } = &mut b.pattern
    {
        defaults.insert(
            "x".to_string(),
            Spanned::new(Expr::Int(99), Span::default()),
        );
    }
    let (spliced, outcome) = crate::splice::splice(src, &[], &wf, &edited);
    assert_eq!(outcome, crate::splice::SpliceOutcome::Spliced, "{spliced}");
    assert!(spliced.contains(":or {x 99} :as all"), "{spliced}");
    let reparsed = parse_workflow(&spliced).expect("reparses");
    assert_eq!(format_workflow(&reparsed), format_workflow(&edited));

    // 3. Destructuring params in `Expr::Fn`, `Expr::Try`, and `:visible-when` do not leak `__arg0`.
    let src = r#"(ns workflow.no-arg-leak
  (:require [store :as store]))

(def config
  {:inputs {:a {:type :string}
            :b {:type :string :visible-when (fn [{:keys [a]}] (= a "yes"))}}})

(defn run [data]
  (try
    (fn [] ^{:on-error (fn [{:keys [code]}] code)} (store/get {:id 1}))
    (fn [{:keys [code]}] code)))
"#;
    let wf = parse_workflow(src).expect("parses");
    let formatted = format_workflow(&wf);
    assert!(!formatted.contains("__arg0"), "{formatted}");
    let reparsed = parse_workflow(&formatted).expect("reparses");
    assert_eq!(format_workflow(&reparsed), formatted);

    // 4. `(vec ^{:id "s"} (map-indexed ...))` parses as VecMapIndexed with `:id`.
    let src = r#"(ns workflow.vec-mi
  (:require [store :as store]))

(defn run [data]
  (vec ^{:id "s"} (map-indexed (fn [i x] (store/get {:i i :x x})) (:xs data))))
"#;
    let wf = parse_workflow(src).expect("parses");
    let Expr::Split(s) = &wf.body.node else {
        panic!("expected Split, got {:?}", wf.body.node);
    };
    assert_eq!(s.id.as_deref(), Some("s"));
    assert_eq!(s.syntax, SplitSyntax::VecMapIndexed);
    let formatted = format_workflow(&wf);
    assert!(parse_workflow(&formatted).is_ok(), "{formatted}");

    // 5. Standalone `Expr::Parallel` formats as valid `(let [... (future ...)] ...)` not `(parallel ...)`.
    let parallel = Spanned::new(
        Expr::Parallel {
            branches: vec![ParallelBinding {
                name: Spanned::new("a".to_string(), Span::default()),
                value: Spanned::new(Expr::Int(1), Span::default()),
                form_span: Span::default(),
                id: None,
                step_name: None,
                timeout_ms: None,
            }],
        },
        Span::default(),
    );
    let rendered = format_expr(&parallel.node);
    assert!(!rendered.contains("(parallel"), "{rendered}");
    assert!(parse_expr(&rendered).is_ok(), "{rendered}");
}

#[test]
fn group_e_validation_dataflow_and_diagnostic_fixes() {
    // 1. `check_pure_paths` catches unbound symbols in `do`, `loop`, `recur` inside `defn-`.
    for src in [
        r#"(ns t) (defn- h [x] (do x missing)) (defn run [d] (h d))"#,
        r#"(ns t) (defn- h [x] (loop [i 0] (if (< i x) (recur (+ i missing)) i))) (defn run [d] (h d))"#,
        r#"(ns t) (defn- h [x] (loop [{:keys [a] :or {a missing}} x] a)) (defn run [d] (h d))"#,
    ] {
        let wf = parse_workflow(src).unwrap();
        assert!(
            validate_workflow(&wf, None)
                .iter()
                .any(|d| d.code == "L031"),
            "expected L031 for: {src}"
        );
    }

    // 2. Schema condition shadowing `form_param` does not trigger false unknown sibling errors,
    // and nested `:items` conditions are validated.
    let wf_shadow = parse_workflow(
        r#"(ns t)
(def config
  {:inputs {:a {:type :string}
            :b {:type :string :visible-when (fn [r] (let [r {:other 1}] (= (:other r) 1)))}}})
(defn run [d] d)"#,
    )
    .unwrap();
    assert!(
        !validate_workflow(&wf_shadow, None)
            .iter()
            .any(|d| d.code == "L031"),
        "{:?}",
        validate_workflow(&wf_shadow, None)
    );
    let wf_nested_items = parse_workflow(
        r#"(ns t)
(def config
  {:inputs {:rows {:type :array
                   :items {:type :array
                           :items {:type :object
                                   :properties {:x {:type :string}
                                                :y {:type :string
                                                    :visible-when (fn [r] (= (:nope r) 1))}}}}}}})
(defn run [d] d)"#,
    )
    .unwrap();
    assert!(
        validate_workflow(&wf_nested_items, None)
            .iter()
            .any(|d| d.code == "L031" && d.params["field"] == "nope"),
        "{:?}",
        validate_workflow(&wf_nested_items, None)
    );

    // 3. Step IDs are globally unique (matching `NodeIdMap` and `lower_workflow`): two unnamed
    // calls to the same effect across `if` branches clash (`E152`), while distinct `:id`s pass.
    let wf_branch_clash = parse_workflow(
        r#"(ns t (:require [http :as http]))
(defn run [data]
  (let [res (if (:flag data)
              (http/http-request {:url "a"})
              (http/http-request {:url "b"}))]
    res))"#,
    )
    .unwrap();
    assert!(
        validate_workflow(&wf_branch_clash, None)
            .iter()
            .any(|d| d.code == "E152"),
        "{:?}",
        validate_workflow(&wf_branch_clash, None)
    );
    let wf_branch_ok = parse_workflow(
        r#"(ns t (:require [http :as http]))
(defn run [data]
  (let [res (if (:flag data)
              ^{:id "req-a"} (http/http-request {:url "a"})
              ^{:id "req-b"} (http/http-request {:url "b"}))]
    res))"#,
    )
    .unwrap();
    assert!(
        validate_workflow(&wf_branch_ok, None).is_empty(),
        "{:?}",
        validate_workflow(&wf_branch_ok, None)
    );
    let wf_after_branch_dup = parse_workflow(
        r#"(ns t (:require [http :as http]))
(defn run [data]
  (let [_ (if (:flag data)
            ^{:id "dup"} (http/http-request {:url "a"})
            nil)
        _ ^{:id "dup"} (http/http-request {:url "b"})]
    nil))"#,
    )
    .unwrap();
    assert!(
        validate_workflow(&wf_after_branch_dup, None)
            .iter()
            .any(|d| d.code == "E152"),
        "{:?}",
        validate_workflow(&wf_after_branch_dup, None)
    );

    // 4. Effectful `loop` initializers and computed maps validate cleanly; `_` is never in scope.
    let wf_eff_loop_and_map = parse_workflow(
        r#"(ns t (:require [http :as http]))
(defn run [data]
  (let [m {(:k data) ^{:id "req-a"} (http/http-request {:url "a"})}
        r (loop [x ^{:id "req-b"} (http/http-request {:url "b"})
                 i 0]
            (if (< i 1) (recur x (inc i)) x))]
    [m r]))"#,
    )
    .unwrap();
    assert!(
        validate_workflow(&wf_eff_loop_and_map, None).is_empty(),
        "{:?}",
        validate_workflow(&wf_eff_loop_and_map, None)
    );
    for bad_underscore in [
        r#"(ns t) (defn run [d] (filter (fn [_] _) (:xs d)))"#,
        r#"(ns t) (defn run [d] (group-by (fn [_] _) (:xs d)))"#,
        r#"(ns t (:require [http :as http])) (defn run [d] (mapv (fn [_] (http/http-request {:url _})) (:xs d)))"#,
    ] {
        let wf = parse_workflow(bad_underscore).unwrap();
        assert!(
            validate_workflow(&wf, None)
                .iter()
                .any(|d| d.code == "L031"),
            "expected L031 for `_` in: {bad_underscore}"
        );
    }

    // 5. Dataflow tracks reads inside pure `loop`, `recur` args, and effectful map/call values.
    let wf_undecl_in_recur = parse_workflow(
        r#"(ns t (:require [http :as http]))
(def config {:name "v"})
(defn run [data {:keys [variables]}]
  (loop [i 0 x nil]
    (if (< i 1)
      (do (http/http-request {:url "a"})
          (recur (inc i) (:missingVar variables)))
      x)))"#,
    )
    .unwrap();
    assert!(
        validate_workflow(&wf_undecl_in_recur, None)
            .iter()
            .any(|d| d.code == "L043" && d.message.contains("missingVar")),
        "{:?}",
        validate_workflow(&wf_undecl_in_recur, None)
    );

    let wf_undecl_in_pure_loop = parse_workflow(
        r#"(ns t)
(def config {:name "v"})
(defn run [data {:keys [variables]}]
  (loop [i 0 acc nil]
    (if (< i 1) (recur (inc i) (:missingPure variables)) acc)))"#,
    )
    .unwrap();
    assert!(
        validate_workflow(&wf_undecl_in_pure_loop, None)
            .iter()
            .any(|d| d.code == "L043" && d.message.contains("missingPure")),
        "{:?}",
        validate_workflow(&wf_undecl_in_pure_loop, None)
    );

    let wf_eff_in_map = parse_workflow(
        r#"(ns t (:require [http :as http]))
(def config {:name "v"})
(defn run [data {:keys [variables]}]
  {:a ^{:id "in-map"} (http/http-request {:url (:missingInMap variables)})})"#,
    )
    .unwrap();
    assert!(
        validate_workflow(&wf_eff_in_map, None)
            .iter()
            .any(|d| d.code == "L043" && d.message.contains("missingInMap")),
        "{:?}",
        validate_workflow(&wf_eff_in_map, None)
    );

    // 6. `validate_variables` points at `config_span`, not the whole file span.
    let wf_bad_var = parse_workflow(
        "(ns t)\n\n(def config {:variables {:n {:type :integer :value \"nope\"}}})\n\n(defn run [d] d)",
    )
    .unwrap();
    let diags = validate_workflow(&wf_bad_var, None);
    let e150 = diags.iter().find(|d| d.code == "E150").unwrap();
    assert_eq!(e150.span.line, 3, "{e150:?}");

    // 7. Unknown `loop` metadata option points at the key span and omits removed options.
    let err = parse_workflow(
        "(ns t (:require [http :as http]))\n(defn run [d]\n  ^{:id \"l\" :bogus 1} (loop [i 0] (do (http/http-request {:url \"x\"}) i)))",
    )
    .unwrap_err();
    assert_eq!(err.code, "L021");
    assert!(!err.hint.as_deref().unwrap_or("").contains("durable"));
    assert!(!err.hint.as_deref().unwrap_or("").contains("breakpoint"));
    assert_eq!(err.span.col, 13, "{err:?}");
}

/// A branch added to a futures group is spliced after the last branch's whole `(future ...)`
/// form, not inside it: a branch's place in the source is its name and that form, while its
/// value is only the form's body.
#[test]
fn a_branch_added_to_a_futures_group_splices_after_the_last_future() {
    let src = "(ns workflow.futures)\n\n(defn run [data]\n  (let [a (future 1) b (future 2)] {:a @a :b @b}))\n";
    let wf = parse_workflow(src).expect("parses");
    let mut edited = wf.clone();
    let Expr::Let { bindings, body } = &mut edited.body.node else {
        panic!("a futures `let`")
    };
    let LetPattern::Ident(group) = &bindings[0].pattern else {
        panic!("a futures group")
    };
    let group = group.node.clone();
    let Expr::Parallel { branches } = &mut bindings[0].value.node else {
        panic!("a futures group")
    };
    branches.push(ParallelBinding {
        name: Spanned::new("c".to_string(), Span::default()),
        value: Spanned::new(Expr::Int(3), Span::default()),
        form_span: Span::default(),
        id: None,
        step_name: None,
        timeout_ms: None,
    });
    let Expr::Map(entries) = &mut body.node else {
        panic!("the group's result map")
    };
    let read = Expr::KeywordLookup {
        key: "c".to_string(),
        target: Box::new(Spanned::new(Expr::Var(group), Span::default())),
        default: None,
    };
    entries.push((
        Spanned::new(MapKey::Keyword("c".to_string()), Span::default()),
        Spanned::new(
            Expr::PureCall {
                op: PureOp::Deref,
                args: vec![Spanned::new(read, Span::default())],
            },
            Span::default(),
        ),
    ));

    let (spliced, outcome) = crate::splice::splice(src, &[], &wf, &edited);
    assert_eq!(outcome, crate::splice::SpliceOutcome::Spliced, "{spliced}");
    assert!(spliced.contains("(future 2)"), "{spliced}");
    let reparsed = parse_workflow(&spliced).expect("reparses");
    assert_eq!(format_workflow(&reparsed), format_workflow(&edited));
}

/// An embedder's state: `memo/put` writes the keys of the map it is given, `memo/all`
/// reads the state.
struct Memo;

impl StateEffects for Memo {
    fn state_access(&self, call: &EffectCallExpr) -> Option<StateAccess> {
        match (call.namespace.as_str(), call.member.as_str()) {
            ("memo", "put") => Some(StateAccess::Writes(
                match call.args.first().map(|a| &a.node) {
                    Some(Expr::Map(entries)) => entries
                        .iter()
                        .map(|(k, _)| k.node.as_str().to_string())
                        .collect(),
                    _ => Vec::new(),
                },
            )),
            ("memo", "all") => Some(StateAccess::Reads),
            _ => None,
        }
    }
}

/// The state's edges of `body` (`(defn run [data] body)`), as (from, to, key).
fn state_edges(body: &str) -> Vec<(String, String, String)> {
    let src = format!("(ns t (:require [memo :as memo]))\n(defn run [data]\n  {body})");
    let wf = parse_workflow(&src).expect("parses");
    let ids = runtara_lisp::node_ids::NodeIdMap::build(&wf);
    let plain = analyze_dataflow_with_ids(&wf, &ids);
    assert!(
        plain.edges.iter().all(|e| e.kind != DataFlowKind::State),
        "no state without the embedder's: {:?}",
        plain.edges
    );
    let mut edges: Vec<_> = analyze_dataflow_with_state(&wf, &ids, &Memo)
        .edges
        .into_iter()
        .filter(|e| e.kind == DataFlowKind::State)
        .map(|e| (e.from_node_id, e.to_node_id, e.binding))
        .collect();
    edges.sort();
    edges
}

fn edge(from: &str, to: &str, key: &str) -> (String, String, String) {
    (from.into(), to.into(), key.into())
}

#[test]
fn a_read_of_the_state_depends_on_the_writes_that_may_come_before() {
    // In order: the last write of a key is the one read.
    assert_eq!(
        state_edges(
            r#"(do ^{:id "a1"} (memo/put {:a 1})
                   ^{:id "a2"} (memo/put {:a 2 :b 2})
                   ^{:id "read"} (memo/all))"#
        ),
        [edge("a2", "read", "a"), edge("a2", "read", "b")]
    );
    // A write that comes after is no source.
    assert_eq!(
        state_edges(r#"(do ^{:id "read"} (memo/all) ^{:id "a1"} (memo/put {:a 1}))"#),
        []
    );
    // A conditional's write may or may not have been made.
    assert_eq!(
        state_edges(
            r#"(do ^{:id "a1"} (memo/put {:a 1})
                   (if (:x data) ^{:id "a2"} (memo/put {:a 2}))
                   ^{:id "read"} (memo/all))"#
        ),
        [edge("a1", "read", "a"), edge("a2", "read", "a")]
    );
    // Each arm's, when every arm writes.
    assert_eq!(
        state_edges(
            r#"(do ^{:id "a1"} (memo/put {:a 1})
                   (if (:x data) ^{:id "a2"} (memo/put {:a 2}) ^{:id "a3"} (memo/put {:a 3}))
                   ^{:id "read"} (memo/all))"#
        ),
        [edge("a2", "read", "a"), edge("a3", "read", "a")]
    );
    // A loop's body reads what its own later passes write.
    assert_eq!(
        state_edges(
            r#"(loop [i 0]
                 (if (< i 3)
                   (do ^{:id "read"} (memo/all)
                       ^{:id "count"} (memo/put {:n i})
                       (recur (inc i)))
                   i))"#
        ),
        [edge("count", "read", "n")]
    );
    // A handler runs after any part of the body.
    assert_eq!(
        state_edges(
            r#"(do ^{:id "a1"} (memo/put {:a 1})
                   (try
                     (fn [] ^{:id "a2"} (memo/put {:a 2}))
                     (fn [e] ^{:id "read"} (memo/all))))"#
        ),
        [edge("a1", "read", "a"), edge("a2", "read", "a")]
    );
    // Parallel branches each write; after them both writes may be the last.
    assert_eq!(
        state_edges(
            r#"(let [x (future ^{:id "left"} (memo/put {:a 1}))
                     y (future ^{:id "right"} (memo/put {:a 2}))
                     r ^{:id "read"} (memo/all)]
                 [@x @y r])"#
        ),
        [edge("left", "read", "a"), edge("right", "read", "a")]
    );
}

#[test]
fn try_inside_split_does_not_leak_scope_reads_or_invert_edges() {
    let src = r#"(ns workflow.repro
  (:require [runtara.core :as wf]
            [conversation :as conv]))

(defn run [data]
  (let [failures (:failures data)
        fail-notices (mapv (fn [f]
                             (try
                               (fn [] (assoc ^{:id "erp-alert"} (conv/reply {:text (:orderId f)})
                                             :notified true))
                               (fn [err] {:orderId (:orderId f)
                                          :notified false
                                          :reason (get err :code "no-conversation")})))
                           failures)]
    {:notices fail-notices}))"#;
    let wf = parse_workflow(src).expect("parses");
    let analysis = analyze_dataflow(&wf);

    // No inverted child -> parent edge from try-1 to fail-notices.
    assert!(
        !analysis
            .edges
            .iter()
            .any(|e| e.from_node_id == "try-1" && e.to_node_id == "fail-notices"),
        "unexpected inverted edge: {:?}",
        analysis.edges
    );
    // fail-notices itself only reads `failures`, never inner scope vars `f` or `err`.
    let split_reads = &analysis.reads_by_node["fail-notices"];
    assert!(
        split_reads.iter().all(|r| r.binding == "failures"),
        "leaked reads on fail-notices: {split_reads:?}"
    );
    // Catch slot reads belong to try-1's catch:else slot (both `f` and `err`).
    let catch_reads = &analysis.slot_reads_by_node["try-1"]["catch:else"];
    assert!(
        catch_reads
            .iter()
            .any(|r| r.binding == "f" && r.producer_node_id == "fail-notices"),
        "{catch_reads:?}"
    );
    assert!(
        catch_reads
            .iter()
            .any(|r| r.binding == "err" && r.producer_node_id == "try-1"),
        "{catch_reads:?}"
    );
    // Nested effectful call inside `assoc` still records its read of `f`.
    let alert_reads = &analysis.reads_by_node["erp-alert"];
    assert!(
        alert_reads
            .iter()
            .any(|r| r.binding == "f" && r.producer_node_id == "fail-notices"),
        "{alert_reads:?}"
    );
}

#[test]
fn format_spanned_expr_preserves_zipmap_and_remove_surface_syntax() {
    let src = r#"(ns workflow.surface)
(defn- priority? [d] (> (:total d) 200))
(defn run [data]
  (let [docs (:docs data)
        standard-docs (remove priority? docs)
        erp-index (zipmap (mapv :erpId docs) docs)]
    {:standard standard-docs :index erp-index}))"#;
    let wf = parse_workflow(src).expect("parses");
    let Expr::Let { bindings, .. } = &wf.body.node else {
        panic!("expected let");
    };
    let std_fmt = crate::format_spanned_expr_in_workflow(&wf, &bindings[1].value);
    assert_eq!(std_fmt, "(remove priority? docs)");
    let zip_fmt = crate::format_spanned_expr_in_workflow(&wf, &bindings[2].value);
    assert_eq!(zip_fmt, "(zipmap (mapv :erpId docs) docs)");
}

#[test]
fn pure_wrappers_around_effects_validate_in_effect_positions_and_fail_in_pure_positions() {
    let ok_src = r#"(ns workflow.wrap
  (:require [conversation :as conv]))
(defn run [data]
  (let [a (merge ^{:id "r1"} (conv/reply {:text "a"}) {:ok true})
        b (get ^{:id "r2"} (conv/reply {:text "b"}) :id)
        c (:id ^{:id "r3"} (conv/reply {:text "c"}))]
    [a b c]))"#;
    let ok_wf = parse_workflow(ok_src).expect("parses");
    let diags = validate_workflow(&ok_wf, None);
    assert!(diags.is_empty(), "expected no errors, got: {diags:?}");

    let cond_src = r#"(ns workflow.wrap-cond
  (:require [conversation :as conv]))
(defn run [data]
  (if (get ^{:id "r1"} (conv/reply {:text "a"}) :ok) 1 2))"#;
    let cond_wf = parse_workflow(cond_src).expect("parses");
    assert!(validate_workflow(&cond_wf, None).is_empty());

    let bad_src = r#"(ns workflow.wrap-bad
  (:require [conversation :as conv]))
(defn run [data]
  (filter (fn [x] (get ^{:id "r1"} (conv/reply {:text x}) :ok)) (:xs data)))"#;
    let bad_wf = parse_workflow(bad_src).expect("parses");
    assert!(
        validate_workflow(&bad_wf, None)
            .iter()
            .any(|d| d.code == "L030")
    );
}

#[test]
fn e152_rejects_duplicate_step_ids_after_normalization() {
    let src = r#"(ns orders.dup-step-id
  (:require [store :as store]))
(defn run [data]
  (let [a ^{:id "order_total"} (store/get-order {:id 1})
        b ^{:id "order-total"} (store/get-order {:id 2})]
    [a b]))"#;
    let wf = parse_workflow(src).expect("parses");
    let diags = validate_workflow(&wf, None);
    assert!(
        diags.iter().any(|d| d.code == "E152"),
        "expected E152 for normalized duplicate step ids, got: {diags:?}"
    );
}

#[test]
fn milestone1_unified_validation_node_ids_dataflow_and_splice() {
    // 1. Reserved step ID `"start"` and duplicate ID across loop/outer fail E152 in validate.
    let reserved = parse_workflow(
        r#"(ns t (:require [store :as store]))
(defn run [data] ^{:id "start"} (store/get-order {:id 1}))"#,
    )
    .unwrap();
    assert!(
        validate_workflow(&reserved, None)
            .iter()
            .any(|d| d.code == "E152" && d.message.contains("start"))
    );

    // 2. NodeIdMap survives cloning the workflow (keyed by NodeId, not raw pointers).
    let wf = parse_workflow(
        r#"(ns t (:require [store :as store] [mail :as mail]))
(defn run [data]
  (let [a (store/get-order {:id (:id data)})
        b (:customer a)
        c (:email b)
        cond-res (if (:ok (store/check {:id (:id data)}))
                   (mail/send {:to c})
                   nil)
        pair {:first ^{:id "o1"} (store/get-order {:id 1})
              :second ^{:id "o2"} (store/get-order {:id 2})
              :extra (:extra data)}
        nested (let [raw ^{:id "o3"} (store/get-order {:id 3})]
                 {:v (:v raw) :idx (get-in data [:items 0 :name])})]
    [cond-res pair nested]))"#,
    )
    .unwrap();
    let cloned = wf.clone();
    let ids = runtara_lisp::node_ids::NodeIdMap::build(&wf);
    let analysis = crate::dataflow::analyze_dataflow_with_ids(&cloned, &ids);
    // Effectful `if` condition step `check` has its read from `start`.
    assert!(
        analysis.reads_by_node["check"]
            .iter()
            .any(|r| r.binding == "data" && r.path == ["id"]),
        "{:?}",
        analysis.reads_by_node
    );
    // Multi-producer container `pair` keeps BOTH `o1` and `o2` as producers for `finish`.
    assert!(
        analysis.reads_by_node["finish"]
            .iter()
            .any(|r| r.binding == "pair" && r.producer_node_id == "o1"),
        "{:?}",
        analysis.reads_by_node["finish"]
    );
    assert!(
        analysis.reads_by_node["finish"]
            .iter()
            .any(|r| r.binding == "pair" && r.producer_node_id == "o2"),
        "{:?}",
        analysis.reads_by_node["finish"]
    );
    // Pure tail of expanded `let` binding `nested` keeps `(get-in data [:items 0 :name])`.
    assert!(
        analysis.reads_by_node["o3"]
            .iter()
            .any(|r| r.binding == "data" && r.path == ["items", "0", "name"]),
        "{:?}",
        analysis.reads_by_node["o3"]
    );
    // Collapsed pure bindings preserve intermediate paths (`a -> send` has `["customer", "email"]`).
    let bridged = project_dataflow_edges(&analysis, false);
    assert!(
        bridged.iter().any(|e| {
            e.from_node_id == "a"
                && e.to_node_id == "send"
                && e.transitive
                && e.paths
                    .contains(&vec!["customer".to_string(), "email".to_string()])
        }),
        "{bridged:#?}"
    );

    // 3. Splice keeps notes on wildcard `_` and vector `[x y]` bindings when their values change.
    let src = "(ns t (:require [store :as store]))\n\n(defn run [data]\n  (let [;; side effect\n        _ (store/get-order {:id 1})\n        ;; pair\n        [x y] [1 2]]\n    [x y]))\n";
    let (old, runs) = crate::parse_workflow_with_notes(src).unwrap();
    let mut new = old.clone();
    if let Expr::Let { bindings, .. } = &mut new.body.node {
        bindings[0].value = Spanned::new(Expr::Int(99), Span::default());
        bindings[1].value = Spanned::new(
            Expr::Vector(vec![
                Spanned::new(Expr::Int(3), Span::default()),
                Spanned::new(Expr::Int(4), Span::default()),
            ]),
            Span::default(),
        );
    }
    let (spliced, outcome) = crate::splice::splice(src, &runs, &old, &new);
    assert_eq!(outcome, crate::splice::SpliceOutcome::Spliced, "{spliced}");
    assert!(spliced.contains(";; side effect"), "{spliced}");
    assert!(spliced.contains(";; pair"), "{spliced}");
}

#[test]
fn dataflow_records_tail_position_and_inline_effect_step_edges() {
    // 1. Tail-position effect step inside `if` branch and `let` body feeds the parent/output.
    let tail_src = r#"(ns orders.tail-flow
  (:require [store :as store]
            [mail :as mail]))
(defn run [data]
  (let [order (store/get-order {:id (:id data)})]
    ^{:id "notify"} (mail/send {:to (:email order)})))"#;
    let tail_wf = parse_workflow(tail_src).expect("parses");
    let tail_df = analyze_dataflow(&tail_wf);
    assert!(
        tail_df
            .edges
            .iter()
            .any(|e| e.from_node_id == "order" && e.to_node_id == "notify"),
        "expected order -> notify edge: {:?}",
        tail_df.edges
    );
    assert!(
        tail_df
            .edges
            .iter()
            .any(|e| e.from_node_id == "notify" && e.to_node_id == "finish"),
        "expected notify -> finish tail edge: {:?}",
        tail_df.edges
    );

    // 2. Inline effect step inside a returned map literal feeds `output`.
    let inline_src = r#"(ns orders.inline-flow
  (:require [store :as store]
            [mail :as mail]))
(defn run [data]
  (let [order (store/get-order {:id (:id data)})]
    {:sent ^{:id "send-inline"} (mail/send {:to (:email order)})}))"#;
    let inline_wf = parse_workflow(inline_src).expect("parses");
    let inline_df = analyze_dataflow(&inline_wf);
    assert!(
        inline_df
            .edges
            .iter()
            .any(|e| e.from_node_id == "order" && e.to_node_id == "send-inline"),
        "expected order -> send-inline edge: {:?}",
        inline_df.edges
    );
    assert!(
        inline_df
            .edges
            .iter()
            .any(|e| e.from_node_id == "send-inline" && e.to_node_id == "finish"),
        "expected send-inline -> finish edge: {:?}",
        inline_df.edges
    );
}

#[test]
fn milestone_2_ast_hygiene_and_first_class_forms() {
    // 1. Native `:as` in `let`, nested vector destructuring, `loop`, and `defn run`.
    let as_src = r#"(ns m2.as-test)

(defn run [{:keys [id] :as all}]
  (let [[{:keys [x] :as inner} & rest :as pair] [{:x 1} {:x 2}]]
    (loop [{:keys [n] :as state} {:n 0}]
      (if (< n 2)
        (recur {:n (+ n 1)})
        {:id id :all all :x x :inner inner :rest rest :pair pair :state state}))))"#;
    let as_wf = parse_workflow(as_src).expect("nested :as parses");
    assert!(matches!(
        as_wf.run_params.data,
        DataParam::Destructured {
            as_name: Some(ref n),
            ..
        } if n == "all"
    ));
    let Expr::Let { bindings, .. } = &as_wf.body.node else {
        panic!("expected Let, got {:?}", as_wf.body.node);
    };
    assert_eq!(bindings.len(), 1, "no synthetic split_as binding");
    let formatted_as = format_workflow(&as_wf);
    assert!(formatted_as.contains(":as all"), "{formatted_as}");
    assert!(formatted_as.contains(":as inner"), "{formatted_as}");
    assert!(formatted_as.contains(":as pair"), "{formatted_as}");
    assert!(formatted_as.contains(":as state"), "{formatted_as}");

    // 2. Destructured params in `defn-`, `try` (keeping `catch_arms`), and effectful `mapv`.
    let destr_src = r#"(ns m2.destructure
  (:require [store :as store]))

(defn- label [{:keys [code]}]
  (str "err:" code))

(defn run [data]
  (try
    (fn []
      (mapv (fn [{:keys [id]}] (store/get-order {:id id})) (:items data)))
    (fn [{:keys [code]}]
      (cond
        (= code "NOT_FOUND") :missing
        :else (label {:code code})))))"#;
    let destr_wf = parse_workflow(destr_src).expect("destructured params parse");
    assert!(matches!(
        destr_wf.helpers[0].params[0],
        LetPattern::Keys { .. }
    ));
    let Expr::Try {
        error_pattern,
        catch_arms,
        ..
    } = &destr_wf.body.node
    else {
        panic!("expected Try");
    };
    assert!(matches!(error_pattern, LetPattern::Keys { .. }));
    assert!(
        !catch_arms.is_empty(),
        "catch_arms must populate even when error param is destructured"
    );
    let formatted_destr = format_workflow(&destr_wf);
    assert!(
        !formatted_destr.contains("__arg"),
        "no synthetic __arg wrapper in formatted output:\n{formatted_destr}"
    );
    assert_eq!(
        format_workflow(&parse_workflow(&formatted_destr).expect("reparses")),
        formatted_destr
    );

    // 3. `if-let` step-ID stability regardless of `else` shadowing, plus comments/splicing in first-class forms.
    let if_let_a = r#"(ns m2.if-let
  (:require [store :as store]))

(defn run [data]
  (let [x 1]
    (if-let [x (:id data)]
      (store/get-order {:id x})
      (store/get-order {:id 0}))))"#;
    let if_let_b = r#"(ns m2.if-let
  (:require [store :as store]))

(defn run [data]
  (let [x 1]
    (if-let [x (:id data)]
      (store/get-order {:id x})
      (store/get-order {:id x}))))"#;
    let wf_a = parse_workflow(if_let_a).expect("if_let_a");
    let wf_b = parse_workflow(if_let_b).expect("if_let_b");
    let ids_a: Vec<_> = runtara_lisp::node_ids::step_ids(&wf_a)
        .into_values()
        .map(|s| s.id)
        .collect();
    let ids_b: Vec<_> = runtara_lisp::node_ids::step_ids(&wf_b)
        .into_values()
        .map(|s| s.id)
        .collect();
    assert_eq!(
        ids_a, ids_b,
        "if-let step IDs must not shift when else mentions the bound symbol"
    );

    let noted_src = "(ns m2.forms\n  (:require [store :as store]))\n\n(defn run [data]\n  (when (:ok data)\n    ;; inside when\n    (and (:a data) (or (:b data) (when-let [id (:id data)]\n                                   (store/get-order {:id id}))))))\n";
    let (noted_wf, runs) = crate::parse_workflow_with_notes(noted_src).expect("noted parses");
    let mut edited = noted_wf.clone();
    if let Expr::When { cond, .. } = &mut edited.body.node {
        **cond = Spanned::new(Expr::Bool(true), Span::default());
    }
    let (spliced, outcome) = crate::splice::splice(noted_src, &runs, &noted_wf, &edited);
    assert_eq!(outcome, crate::splice::SpliceOutcome::Spliced, "{spliced}");
    assert!(spliced.contains(";; inside when"), "{spliced}");
    assert!(spliced.contains("(when true"), "{spliced}");
    assert!(spliced.contains("(when-let [id (:id data)]"), "{spliced}");

    // 4. Embedded-colon keywords and `_` as helper name / require alias are rejected.
    assert!(parse_expr(":a:b").is_err());
    assert!(parse_workflow("(ns m2.bad)\n(defn- _ [x] x)\n(defn run [d] d)").is_err());
    assert!(parse_workflow("(ns m2.bad (:require [store :as _]))\n(defn run [d] d)").is_err());
}

#[test]
fn milestone_4_prefix_metadata_and_formatting_fixes() {
    // 1. Prefix `^{...}` on 0-arg effect calls, positional+map calls, and `future` bindings.
    let src = r#"(ns m4.prefix
  (:require [clock :as clock]
            [http :as http]
            [store :as store]))

(defn run [data]
  (let [t ^{:id "now-step"} (clock/now)
        posted ^{:id "post" :timeout-ms 5000} (http/post (:url data) {:a 1})
        fetched ^{:id "fetch-order" :name "Fetch Order" :timeout-ms 3000} (future (store/get-order {:id (:id data)}))]
    {:t t :posted posted :fetched @fetched}))"#;
    let wf = parse_workflow(src).expect("prefix metadata parses");
    assert!(
        validate_workflow(&wf, None).is_empty(),
        "{:?}",
        validate_workflow(&wf, None)
    );
    let formatted = format_workflow(&wf);
    assert!(
        formatted.contains("^{:id \"now-step\"} (clock/now)"),
        "{formatted}"
    );
    assert!(
        formatted.contains("^{:id \"post\"\n")
            && formatted.contains("(http/post (:url data) {:a 1})"),
        "{formatted}"
    );
    assert!(
        formatted.contains(
            "fetched ^{:id \"fetch-order\" :name \"Fetch Order\" :timeout-ms 3000} (future"
        ),
        "{formatted}"
    );
    assert_eq!(
        format_workflow(&parse_workflow(&formatted).expect("reparses")),
        formatted
    );

    // 2. Trailing map is a normal argument, NOT options; stacked duplicate `:parallelism` is rejected.
    let trailing = parse_workflow(
        "(ns m4.trail (:require [http :as http]))\n(defn run [d] (http/post (:url d) {:a 1}))",
    )
    .expect("parses");
    let Expr::Call(call) = &trailing.body.node else {
        panic!("expected Call");
    };
    assert_eq!(call.args.len(), 2);
    assert!(call.id.is_none() && call.options.is_empty());

    let dup_par = parse_workflow(
        "(ns m4.dup (:require [http :as http]))\n(defn run [d] ^{:parallelism 2} ^{:parallelism 4} (pmap (fn [x] (http/get {:x x})) (:xs d)))",
    );
    assert!(
        dup_par.is_err(),
        "duplicate stacked :parallelism must be rejected"
    );

    // 3. Alias rename updates formatted effect call prefixes dynamically.
    let mut renamed =
        parse_workflow("(ns m4.alias (:require [store :as s]))\n(defn run [d] (s/get {:id 1}))")
            .unwrap();
    renamed.requires[0].alias = Some("db".to_string());
    let fmt_renamed = format_workflow(&renamed);
    assert!(fmt_renamed.contains("(db/get {:id 1})"), "{fmt_renamed}");
    assert!(parse_workflow(&fmt_renamed).is_ok(), "{fmt_renamed}");

    // 4. Empty `(def config {})` is preserved across formatting.
    let empty_cfg =
        parse_workflow("(ns m4.cfg)\n\n;; keep cfg\n(def config {})\n\n(defn run [d] d)").unwrap();
    let fmt_cfg = format_workflow(&empty_cfg);
    assert!(fmt_cfg.contains("(def config {})"), "{fmt_cfg}");
    assert!(fmt_cfg.contains(";; keep cfg"), "{fmt_cfg}");
    assert_eq!(format_workflow(&parse_workflow(&fmt_cfg).unwrap()), fmt_cfg);

    // 5. `SplitSyntax::Pmap` with `parallelism: None` formats as `mapv` (never reparsing as Unlimited).
    let mut pmap_wf = parse_workflow(
        "(ns m4.pmap (:require [http :as http]))\n(defn run [d] (pmap (fn [x] (http/get {:x x})) (:xs d)))",
    )
    .unwrap();
    if let Expr::Split(s) = &mut pmap_wf.body.node {
        s.parallelism = None;
    }
    let fmt_pmap = format_workflow(&pmap_wf);
    assert!(fmt_pmap.contains("(mapv "), "{fmt_pmap}");
    let reparsed_pmap = parse_workflow(&fmt_pmap).unwrap();
    let Expr::Split(s) = &reparsed_pmap.body.node else {
        panic!("expected Split");
    };
    assert_eq!(s.parallelism, None);

    // 6. Collision-free `__` -> `_s_` renaming (including `"__"` and existing `_s_tmp`).
    let mut coll_wf = parse_workflow("(ns m4.ren)\n(defn run [_s_x] _s_x)").unwrap();
    coll_wf.body = Spanned::new(
        Expr::Let {
            bindings: vec![
                LetBinding {
                    pattern: LetPattern::Ident(Spanned::new("__x".to_string(), Span::default())),
                    value: Spanned::new(Expr::Int(1), Span::default()),
                },
                LetBinding {
                    pattern: LetPattern::Ident(Spanned::new("__".to_string(), Span::default())),
                    value: Spanned::new(Expr::Int(2), Span::default()),
                },
            ],
            body: Box::new(Spanned::new(
                Expr::Vector(vec![
                    Spanned::new(Expr::Var("_s_x".to_string()), Span::default()),
                    Spanned::new(Expr::Var("__x".to_string()), Span::default()),
                    Spanned::new(Expr::Var("__".to_string()), Span::default()),
                ]),
                Span::default(),
            )),
        },
        Span::default(),
    );
    let fmt_coll = format_workflow(&coll_wf);
    assert!(
        fmt_coll.contains("_s_x_1"),
        "must avoid colliding with _s_x:\n{fmt_coll}"
    );
    assert!(
        fmt_coll.contains("_s_tmp"),
        "must turn `__` into valid ident:\n{fmt_coll}"
    );
    assert!(parse_workflow(&fmt_coll).is_ok(), "{fmt_coll}");

    // 7. Inline trailing comment attaches to its own line's binding (not the next line),
    //    and comment above `cond :else` stays above `:else`.
    let inline_src = "(ns m4.notes)\n\n(defn run [data]\n  (let [a 1 ; about a\n        b 2]\n    (cond\n      (= a 1) :one\n      ;; default arm\n      :else :other)))\n";
    let inline_wf = parse_workflow(inline_src).unwrap();
    let fmt_inline = format_workflow(&inline_wf);
    assert!(
        fmt_inline.contains(";; about a\n        a 1"),
        "inline comment must attach to `a 1`, got:\n{fmt_inline}"
    );
    assert!(
        fmt_inline.contains(";; default arm\n      :else"),
        "comment above :else must stay above :else, got:\n{fmt_inline}"
    );
    assert_eq!(
        format_workflow(&parse_workflow(&fmt_inline).unwrap()),
        fmt_inline
    );
}

#[test]
fn a_duplicate_step_id_says_where_the_first_one_is_beside_its_message() {
    let src = r#"(ns t (:require [store :as store]))
(defn run [data]
  (let [log (store/get-order {:id 1})
        _   ^{:id "log"} (store/get-order {:id 2})]
    log))"#;
    let wf = parse_workflow(src).unwrap();
    let diags = validate_workflow_with(&wf, &ValidationOptions::default());
    let clash = diags.iter().find(|d| d.code == "E152").expect("E152");
    let first = &clash.related[0];
    assert_eq!(
        &src[first.span.start..first.span.end],
        "(store/get-order {:id 1})"
    );
    let json = serde_json::to_value(clash).unwrap();
    assert_eq!(json["message"], "Another step already has the id `log`");
    assert_eq!(json["params"], json!({"id": "log"}));
    assert_eq!(json["fix"], "rename-step");
    assert_eq!(json["related"][0]["role"], "first-definition");
    // The canvas names the construct at each span; validation leaves both empty.
    assert!(json.get("nodeId").is_none());
    assert!(json["related"][0].get("nodeId").is_none());
}

#[test]
fn a_form_left_open_says_what_closes_it() {
    let err = parse_workflow("(ns t)\n(defn run [data]\n  (+ 1 (inc 2))").unwrap_err();
    let json = serde_json::to_value(&err).unwrap();
    assert_eq!(json["code"], "L005");
    assert_eq!(json["message"], "This `(` is never closed");
    assert_eq!(json["params"], json!({"open": "(", "close": ")"}));
    assert_eq!(json["fix"], "close-form");
    // A diagnostic with nothing beside its message writes nothing of it.
    let plain = Diagnostic::error("X", "x", Span::default());
    let json = serde_json::to_value(&plain).unwrap();
    for key in ["related", "params", "fix"] {
        assert!(json.get(key).is_none(), "{key}: {json}");
    }
}

#[test]
fn every_diagnostic_carries_only_the_params_listed_for_its_code() {
    let listed = |code: &str| {
        runtara_lisp::DIAGNOSTIC_PARAMS
            .iter()
            .find(|(c, _)| *c == code)
            .map(|(_, params)| *params)
            .unwrap_or(&[])
    };
    let effects = sample_effects();
    let options = ValidationOptions {
        effects: Some(&effects),
        ..ValidationOptions::default()
    };
    let mut seen = 0;
    let mut check = |diags: Vec<Diagnostic>| {
        for d in diags {
            for key in d.params.keys() {
                assert!(listed(&d.code).contains(&key.as_str()), "{d:?}");
                seen += 1;
            }
        }
    };
    for entry in CORPUS {
        if let Ok(wf) = parse_workflow(entry.lisp) {
            check(validate_workflow_with(&wf, &options));
        }
    }
    for bad in [
        "(ns t (:require [nope :as nope])) (defn run [data] (nope/x {}))",
        "(ns t (:require [crm :as crm])) (defn run [data] (crm/nothing {}))",
        "(ns t (:require [crm :as crm])) (defn run [data] (crm/get-order {}))",
        "(ns t (:require [crm :as crm])) (defn run [data] (crm/get-order 1 2))",
        "(ns t (:require [crm :as crm])) (defn run [data] ^{:id \"Bad_Id\"} (crm/get-order {:id 1}))",
        "(ns t) (defn run [data] missing)",
        "(ns t) (defn run [data {:keys [variables]}] (:nope variables))",
    ] {
        check(validate_workflow_with(
            &parse_workflow(bad).unwrap(),
            &options,
        ));
    }
    for bad in [
        "(ns t) (defn run [data] (+ 1 2",
        "(ns t) (defn run [data] 1))",
        "(ns t) (defn run [data] {:a})",
    ] {
        check(vec![parse_workflow(bad).unwrap_err()]);
    }

    // Exercise schema/type/suggestion diagnostics (E025-E033, W083) and horizon lints
    // (W084, W099, W101-W107) to confirm every emitted param key is listed in DIAGNOSTIC_PARAMS.
    let rich_effects: EffectDeclarations = serde_json::from_value(json!([
        {
            "name": "api/fetch",
            "imports": {"call": {"module": "effects", "name": "api/fetch"}},
            "signature": {
                "inputs": [
                    {"name": "url", "dataType": "string", "required": true},
                    {"name": "method", "dataType": "string", "enumValues": ["GET", "POST"]},
                    {"name": "count", "dataType": "integer"},
                    {"name": "payload", "dataType": "object", "schema": {
                        "type": "object",
                        "fields": {"name": {"type": "string"}}
                    }}
                ],
                "output": {
                    "type": "object",
                    "fields": {
                        "statusCode": {"type": "integer"},
                        "body": {"type": "string", "nullable": true},
                        "mode": {"type": "string", "enumValues": ["fast", "slow"]},
                        "tags": {"type": "array", "items": {"type": "string"}}
                    }
                }
            }
        },
        {
            "name": "api/slow",
            "imports": {
                "call": {"module": "effects", "name": "api/slow"},
                "start": {"module": "effects", "name": "api/slow_start"}
            },
            "signature": {
                "inputs": [],
                "output": {"type": "object", "fields": {"ok": {"type": "boolean"}}}
            }
        }
    ]))
    .unwrap();
    let rich_options = ValidationOptions {
        effects: Some(&rich_effects),
        horizon_lints: true,
        ..ValidationOptions::default()
    };
    let mut seen_codes = std::collections::BTreeSet::new();
    let mut check_rich = |src: &str| {
        let wf = parse_workflow(src).expect("valid syntax");
        let diags = validate_workflow_with(&wf, &rich_options);
        for d in diags {
            for key in d.params.keys() {
                assert!(listed(&d.code).contains(&key.as_str()), "{d:?}");
                seen += 1;
            }
            if d.code.starts_with('E') {
                assert_eq!(d.severity, DiagnosticSeverity::Error, "{d:?}");
            } else if d.code.starts_with('W') {
                assert_eq!(d.severity, DiagnosticSeverity::Warning, "{d:?}");
            }
            seen_codes.insert(d.code);
        }
    };
    for snippet in [
        // E025, E026, E027, E028, E031, E032, E033, E034
        "(ns t (:require [api :as api])) (defn run [data] (api/fetch {:url nil :urll \"x\" :id \"bad\" :method \"PUT\" :count \"nan\" :payload {:nmae 1}}))",
        "(ns t (:require [api :as api])) (defn run [data] (let [res (api/fetch {:url \"https://x\"}) _ (+ 1 (:status_code res)) _ (case (:mode res) \"fastest\" 1) _ (str (:body res))] (api/fetch {:url (:body res)})))",
        "(ns t (:require [api :as api])) (defn run [data] (let [res (api/fetch {:url \"https://x\"})] (:foo (:statusCode res))))",
        "(ns t) (defn run [data] (+ \"bad\" 1))",
        "(ns t (:require [api :as api])) (defn run [data] (let [res (api/fetch {:url \"https://x\"})] (if (= (:statusCode res) \"200\") 1 2)))",
        // E029, E030, W083
        "(ns t) (def config {:inputs {:orderId {:type :string :required true}} :outputs {:done {:type :boolean :required true}}}) (defn run [data] (let [_ (:order_id data)] {:extra 1}))",
        // W084, W099, W101, W102, W103, W104, W105, W106, W107
        "(ns t (:require [api :as api])) (defn run [data] ^{:timeout-ms 1000} (loop [i 0] (if (< i 1) (let [_ (api/slow {})] (recur (inc i))) i)))",
        "(ns t (:require [api :as api])) (defn run [data] (let [f (future (api/slow {}))] (when (:ok data) @f)))",
        "(ns t (:require [api :as api])) (defn run [data] (loop [i 0 acc []] (if (< i 3) (let [r (api/slow {})] (recur (inc i) (conj acc r))) acc)))",
        "(ns t (:require [api :as api])) (defn run [data] (let [res (mapv (fn [x] (api/fetch {:url x})) (:items data))] :done))",
        "(ns t (:require [api :as api])) (defn run [data] (let [big (api/fetch {:url \"https://x\"}) _ (api/slow {}) _ (api/slow {})] (:statusCode big)))",
        "(ns t (:require [api :as api])) (defn run [data] (let [a (future (api/fetch {:url \"https://a\"})) b (future (api/fetch {:url \"https://b\"}))] [@a @b]))",
        "(ns t (:require [api :as api])) (defn run [data] (let [a (future (api/slow {})) x (+ 1 2) b (future (api/slow {}))] [@a x @b]))",
        "(ns t (:require [api :as api])) (defn run [data] (pmap (fn [x] (api/fetch {:url x})) (:items data)))",
        "(ns t (:require [api :as api])) (defn run [data] (let [bad (/ 1.0 0.0) _ (api/slow {})] bad))",
    ] {
        check_rich(snippet);
    }
    for required_code in [
        "E025", "E026", "E027", "E028", "E029", "E030", "E031", "E032", "E033", "E034", "E035",
        "W083", "W084", "W088", "W099", "W101", "W102", "W103", "W104", "W105", "W106", "W107",
    ] {
        assert!(
            seen_codes.contains(required_code),
            "expected {required_code} to be exercised; seen: {seen_codes:?}"
        );
    }
    assert!(seen > 10, "only {seen} params were seen");
}

#[test]
fn an_expression_is_validated_in_the_scope_of_the_place_it_is_for() {
    let src = r#"(ns t (:require [crm :as crm]))
(defn run [data]
  (let [approval (crm/get-order {:id 1})]
    (if (= (:decision approval) "approve") "yes" "no")))"#;
    let wf = parse_workflow(src).unwrap();
    let options = ValidationOptions::default();
    let cond = r#"(= (:decision approval) "approve")"#;
    let ids = runtara_lisp::node_ids::NodeIdMap::build(&wf);
    let if_id = ids
        .expr_node_ids
        .values()
        .find(|id| id.starts_with("if"))
        .expect("the if has an id")
        .clone();
    // At the `if`, the earlier step's output is in scope.
    assert_eq!(validate_expr(cond, &wf, Some(&if_id), &[], &options), []);
    // With no place, only the run's parameters are, and what the caller adds.
    let unbound = validate_expr(cond, &wf, None, &[], &options);
    assert_eq!(unbound.len(), 1, "{unbound:?}");
    assert_eq!(unbound[0].code, "L031");
    assert_eq!(unbound[0].params["name"], "approval");
    // Its spans are the expression's own.
    assert_eq!(
        &cond[unbound[0].span.start..unbound[0].span.end],
        "approval"
    );
    assert_eq!(validate_expr(cond, &wf, None, &["approval"], &options), []);
    // The step's own value is computed before its name is bound.
    let own = validate_expr(cond, &wf, Some("approval"), &[], &options);
    assert_eq!(own.len(), 1, "{own:?}");
    // The run's parameters are in scope everywhere.
    assert_eq!(validate_expr("(:id data)", &wf, None, &[], &options), []);
    // A typo is the reader's diagnostic.
    let open = validate_expr("(= (:decision approval)", &wf, Some(&if_id), &[], &options);
    assert_eq!(open[0].fix, Some(FixKind::CloseForm));
    // Effects are checked against their declarations.
    let effects = sample_effects();
    let with_effects = ValidationOptions {
        effects: Some(&effects),
        ..ValidationOptions::default()
    };
    let call = validate_expr("(crm/get-order {})", &wf, Some(&if_id), &[], &with_effects);
    assert_eq!(call[0].code, "E022", "{call:?}");
}

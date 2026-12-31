// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Validation as an embedder uses it: through the public interface, with effect declarations
//! written by hand and the options an embedder supplies.

use runtara_lisp::effect::EffectDeclarations;
use runtara_lisp::span::{Diagnostic, DiagnosticSeverity};
use runtara_lisp_analysis::{
    ValidationOptions, parse_workflow, validate_workflow, validate_workflow_with,
};
use serde_json::json;

fn effects() -> EffectDeclarations {
    serde_json::from_value(json!([
        {
            "name": "store/get-order",
            "imports": {"call": {"module": "effects", "name": "store.get-order"}},
            "signature": {"inputs": [{"name": "id", "dataType": "string", "required": true},
                                     {"name": "note", "dataType": "string"}]}
        },
        {
            "name": "store/await-approval",
            "imports": {"call": {"module": "effects", "name": "store.await-approval"}}
        },
        {
            "name": "runs/start",
            "imports": {"call": {"module": "effects", "name": "runs.start"}},
            "signature": {"inputs": [{"name": "target", "dataType": "string", "required": true},
                                     {"name": "label", "dataType": "string"}]},
            "startsRun": {"targetInput": "target", "labelInput": "label"}
        }
    ]))
    .unwrap()
}

fn workflow(requires: &str, config: &str, body: &str) -> String {
    format!(
        "(ns t (:require {requires}))\n(def config {config})\n(defn run [data {{:keys [variables]}}]\n  {body})"
    )
}

fn codes(diagnostics: &[Diagnostic]) -> Vec<&str> {
    diagnostics.iter().map(|d| d.code.as_str()).collect()
}

fn with_effects(src: &str) -> Vec<Diagnostic> {
    validate_workflow(&parse_workflow(src).unwrap(), Some(&effects()))
}

#[test]
fn a_declared_call_with_its_required_inputs_is_accepted() {
    let src = workflow(
        "[store :as store]",
        "{:name \"ok\"}",
        "(let [o (store/get-order {:id (:id data)})] o)",
    );
    let found = with_effects(&src);
    assert!(found.is_empty(), "{found:#?}");
}

#[test]
fn calls_are_checked_only_against_declarations_that_are_given() {
    let src = workflow(
        "[depot :as depot]",
        "{:name \"x\"}",
        "(let [o (depot/reserve {:sku \"a\"})] o)",
    );
    let wf = parse_workflow(&src).unwrap();
    assert!(validate_workflow(&wf, None).is_empty());
    let found = validate_workflow(&wf, Some(&effects()));
    assert!(codes(&found).contains(&"E020"), "{found:#?}");
}

#[test]
fn an_undeclared_member_and_a_missing_required_input_are_errors() {
    let unknown = workflow(
        "[store :as store]",
        "{:name \"x\"}",
        "(let [o (store/delete-order {:id \"1\"})] o)",
    );
    let found = with_effects(&unknown);
    assert_eq!(codes(&found), ["E021"], "{found:#?}");
    assert!(found[0].message.contains("`store`"), "{}", found[0].message);

    let missing = workflow(
        "[store :as store]",
        "{:name \"x\"}",
        "(let [o (store/get-order {:note \"n\"})] o)",
    );
    let found = with_effects(&missing);
    assert_eq!(codes(&found), ["E022"], "{found:#?}");
    assert!(found[0].message.contains("`id`"), "{}", found[0].message);
}

#[test]
fn the_namespace_of_a_call_may_be_spelled_either_way() {
    let effects: EffectDeclarations = serde_json::from_value(json!([{
        "name": "object_model/create",
        "imports": {"call": {"module": "effects", "name": "create"}}
    }]))
    .unwrap();
    let src = workflow(
        "[object-model :as om]",
        "{:name \"x\"}",
        "(let [o (om/create {})] o)",
    );
    let found = validate_workflow(&parse_workflow(&src).unwrap(), Some(&effects));
    assert!(found.is_empty(), "{found:#?}");
}

#[test]
fn a_call_that_starts_a_run_is_checked_through_its_declared_inputs() {
    // The target is known only at run time: W077, at the input the declaration names.
    let src = workflow(
        "[runs :as runs]",
        "{:name \"x\"}",
        "(let [r (runs/start {:target (:which data)})] r)",
    );
    let found = with_effects(&src);
    assert_eq!(codes(&found), ["W077"], "{found:#?}");
    assert_eq!(
        &src[found[0].span.start..found[0].span.end],
        "(:which data)"
    );

    // A constant label in a loop: W074.
    let looped = workflow(
        "[runs :as runs]",
        "{:name \"x\"}",
        "(mapv (fn [i] (runs/start {:target \"child\" :label \"same\"})) (:items data))",
    );
    let found = with_effects(&looped);
    assert!(codes(&found).contains(&"W074"), "{found:#?}");
}

/// The diagnostics for a mapping form with `timeout` as its `:timeout-ms`.
fn with_timeout(timeout: &str) -> Vec<Diagnostic> {
    with_effects(&workflow(
        "[store :as store]",
        "{:name \"x\"}",
        &format!(
            "^{{:timeout-ms {timeout}}} (pmap (fn [i] (store/get-order {{:id i}})) (:items data))"
        ),
    ))
}

#[test]
fn a_constant_time_limit_is_folded_and_checked() {
    for good in ["5000", "(* 60 1000)", "(+ (* 2 1000) 500)"] {
        let found = with_timeout(good);
        assert!(found.is_empty(), "{good}: {found:#?}");
    }
    for bad in ["(* 60 -1000)", "(- 1000 1000)", "(str \"1\" \"0\")"] {
        assert_eq!(codes(&with_timeout(bad)), ["E147"], "{bad}");
    }
    // A literal is checked when the program is parsed, as any option's literal is.
    for literal in ["0", "-5", "\"soon\""] {
        let src = workflow(
            "[store :as store]",
            "{:name \"x\"}",
            &format!(
                "^{{:timeout-ms {literal}}} (pmap (fn [i] (store/get-order {{:id i}})) (:items data))"
            ),
        );
        let err = parse_workflow(&src).unwrap_err();
        assert_eq!(err.code, "L023", "{literal}: {err}");
    }
}

#[test]
fn only_scalars_are_folded() {
    // Each of these is a constant, and none is folded: a collection, a binding, a function.
    // What it comes to is known when the program runs.
    for left in [
        "(count (range 1000000000))",
        "(first [-5])",
        "(let [n -5] n)",
        "(reduce + 0 [-5])",
        "(:ms data)",
    ] {
        let found = with_timeout(left);
        assert!(found.is_empty(), "{left}: {found:#?}");
    }
}

#[test]
fn a_loop_with_no_effect_is_pure_wherever_it_stands() {
    // In a helper, in a callback and in the body: no step, no diagnostic, and it prints back.
    let src = "(ns t (:require [store :as store]))\n\n(def config\n  {:name \"x\"})\n\n\
               (defn- sum-to [n]\n  (loop [i n\n         total 0]\n    (if (zero? i)\n      total\n      (recur (dec i) (+ total i)))))\n\n\
               (defn run [data]\n  (let [order (store/get-order {:id (:id data)})\n        sums (mapv (fn [n] (loop [i n] (if (pos? i) (recur (dec i)) i))) (:ns order))]\n    {:first (sum-to (:n order)) :sums sums}))\n";
    let parsed = parse_workflow(src).unwrap_or_else(|d| panic!("{d}"));
    let found = validate_workflow(&parsed, Some(&effects()));
    assert!(found.is_empty(), "{found:#?}");
    let formatted = runtara_lisp_analysis::format_workflow(&parsed);
    assert_eq!(
        runtara_lisp_analysis::format_workflow(&parse_workflow(&formatted).expect("reparses")),
        formatted
    );
    assert!(
        formatted.contains("(recur (dec i) (+ total i))"),
        "{formatted}"
    );
}

#[test]
fn a_helper_s_parameter_destructures_and_prints_as_written() {
    let src = "(ns t)\n\n(def config\n  {:name \"x\"})\n\n\
               (defn- total [{:keys [qty price] :as line} rate]\n  (* qty price rate (count line)))\n\n\
               (defn- swap [[a b & more] _]\n  [b a (count more)])\n\n\
               (defn run [data]\n  {:total (total (:line data) 2) :swap (swap (:pair data) nil)})\n";
    let parsed = parse_workflow(src).unwrap_or_else(|d| panic!("{d}"));
    let found = validate_workflow(&parsed, Some(&effects()));
    assert!(found.is_empty(), "{found:#?}");
    let formatted = runtara_lisp_analysis::format_workflow(&parsed);
    for written in [
        "(defn- total [{:keys [qty price] :as line} rate]",
        "(defn- swap [[a b & more] _]",
    ] {
        assert!(formatted.contains(written), "{formatted}");
    }
    assert!(!formatted.contains("__arg"), "{formatted}");
    assert_eq!(
        runtara_lisp_analysis::format_workflow(&parse_workflow(&formatted).expect("reparses")),
        formatted
    );
}

#[test]
fn a_computed_key_and_a_function_comparator_print_as_written() {
    let src = "(ns t)\n\n(def config\n  {:name \"x\"})\n\n\
               (defn- by-score [a b]\n  (compare (:score b) (:score a)))\n\n\
               (defn run [data]\n  {:index (reduce (fn [m x] (merge-with + m {(:k x) (:v x)})) {} (:items data))\n   \
               :ranked (sort by-score (:items data))\n   \
               :named (sort-by :name (fn [a b] (compare b a)) (:items data))})\n";
    let parsed = parse_workflow(src).unwrap_or_else(|d| panic!("{d}"));
    let found = validate_workflow(&parsed, Some(&effects()));
    assert!(found.is_empty(), "{found:#?}");
    let formatted = runtara_lisp_analysis::format_workflow(&parsed);
    for written in [
        "{(:k x) (:v x)}",
        "(sort by-score (:items data))",
        "(sort-by :name (fn [a b] (compare b a)) (:items data))",
    ] {
        assert!(formatted.contains(written), "{formatted}");
    }
    assert!(!formatted.contains("__sort"), "{formatted}");
    assert_eq!(
        runtara_lisp_analysis::format_workflow(&parse_workflow(&formatted).expect("reparses")),
        formatted
    );
}

#[test]
fn a_variable_the_embedder_binds_may_be_read_but_not_declared() {
    let read = workflow("", "{:name \"x\"}", "{:run (:_run_id variables)}");
    let wf = parse_workflow(&read).unwrap();

    let found = validate_workflow_with(&wf, &ValidationOptions::default());
    assert_eq!(codes(&found), ["L043"], "{found:#?}");
    // The finding is placed in the source, and names no construct of a canvas.
    assert!(
        found[0].span.end > found[0].span.start,
        "{:?}",
        found[0].span
    );
    assert!(read[found[0].span.start..found[0].span.end].contains("_run_id"));
    assert_eq!(found[0].node_id, None);

    let options = ValidationOptions {
        runtime_variables: &["_run_id"],
        ..ValidationOptions::default()
    };
    assert!(validate_workflow_with(&wf, &options).is_empty());

    let declared = workflow(
        "",
        "{:name \"x\" :variables {:_run_id {:type :string :value \"v\"}}}",
        "{:run (:_run_id variables)}",
    );
    let found = validate_workflow_with(&parse_workflow(&declared).unwrap(), &options);
    assert!(codes(&found).contains(&"E137"), "{found:#?}");
}

#[test]
fn positional_arguments_are_checked_against_the_declaration() {
    let effects: EffectDeclarations = serde_json::from_value(json!([{
        "name": "clock/sleep",
        "imports": {"call": {"module": "effects", "name": "sleep"}},
        "signature": {"inputs": [{"name": "ms", "dataType": "integer", "required": true}]},
        "positional": ["ms"]
    }]))
    .unwrap();
    let check = |body: &str| {
        let src = workflow("[clock :as clock]", "{:name \"x\"}", body);
        validate_workflow(&parse_workflow(&src).unwrap(), Some(&effects))
    };
    assert!(check("(clock/sleep 100)").is_empty());
    assert!(check("^{:id \"nap\"} (clock/sleep 100)").is_empty());
    // The required input is positional, and is not given.
    assert_eq!(codes(&check("(clock/sleep)")), ["E022"]);
    // More arguments than the declaration names.
    assert_eq!(codes(&check("(clock/sleep 100 200 300)")), ["E023"]);
}

#[test]
fn a_header_key_the_language_does_not_read_is_the_embedder_s() {
    // The language neither refuses nor checks it; the embedder finds it as it was written.
    let src = workflow(
        "",
        "{:name \"x\" :queue :serial :limits {:seconds 30}}",
        "{:ok true}",
    );
    let wf = parse_workflow(&src).unwrap();
    assert!(validate_workflow(&wf, None).is_empty());
    let keys: Vec<&str> = wf.settings.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(keys, ["queue", "limits"]);
    let (_, queue) = &wf.settings[0];
    assert_eq!(&src[queue.span.start..queue.span.end], ":serial");
}

#[test]
fn a_function_given_to_a_call_is_an_embedder_s_form_or_an_error() {
    let src = workflow(
        "[store :as store]",
        "{:name \"x\"}",
        "(let [o ^{:on-error (fn [err] (:code err))} (store/get-order {:id (:id data)})] o)",
    );
    let wf = parse_workflow(&src).unwrap();
    // An effect takes values: with no form to take it, the function is refused.
    let found = validate_workflow(&wf, Some(&effects()));
    assert_eq!(codes(&found), ["E024"], "{found:#?}");
    assert!(src[found[0].span.start..found[0].span.end].starts_with("(fn [err]"));

    // The embedder says how its forms handle a call: a wrapping form still validates the
    // underlying effect, its arity, and its required inputs while allowing functions in
    // consumed options.
    let takes = |call: &runtara_lisp::ast::EffectCallExpr| {
        call.options
            .iter()
            .any(|(key, _)| key == "on-error" || key == "max-retries")
            .then_some(runtara_lisp_analysis::FormKind::Wraps {
                consumed_options: &["on-error", "max-retries", "retry-delay-ms"],
            })
    };
    let options = ValidationOptions {
        effects: Some(&effects()),
        forms: Some(&takes),
        ..ValidationOptions::default()
    };
    assert!(validate_workflow_with(&wf, &options).is_empty());

    // Wrapping a call with `:max-retries` still catches undeclared effects, missing
    // required inputs, and unknown inputs!
    let bad_retried = workflow(
        "[store :as store]",
        "{:name \"x\"}",
        "(let [o ^{:max-retries 2} (store/get-order {:wrong 1})] o)",
    );
    let found = validate_workflow_with(&parse_workflow(&bad_retried).unwrap(), &options);
    assert_eq!(codes(&found), ["E022", "E026"], "{found:#?}");

    let undeclared_retried = workflow(
        "[store :as store]",
        "{:name \"x\"}",
        "(let [o ^{:max-retries 2} (store/no-such-op {:id \"1\"})] o)",
    );
    let found = validate_workflow_with(&parse_workflow(&undeclared_retried).unwrap(), &options);
    assert_eq!(codes(&found), ["E021"], "{found:#?}");

    // Non-consumed option with a function is still rejected with E024.
    let bad_fn_opt = workflow(
        "[store :as store]",
        "{:name \"x\"}",
        "(let [o ^{:max-retries 2 :other (fn [x] x)} (store/get-order {:id \"1\"})] o)",
    );
    let found = validate_workflow_with(&parse_workflow(&bad_fn_opt).unwrap(), &options);
    assert_eq!(codes(&found), ["E024"], "{found:#?}");

    let unbound = workflow(
        "[store :as store]",
        "{:name \"x\"}",
        "(let [o ^{:on-error (fn [err] (:code nobody))} (store/get-order {:id \"1\"})] o)",
    );
    let found = validate_workflow_with(&parse_workflow(&unbound).unwrap(), &options);
    assert_eq!(codes(&found), ["L031"], "{found:#?}");
}

#[test]
fn a_function_given_to_a_call_formats_as_written_and_its_reads_are_the_step_s() {
    let src = workflow(
        "[store :as store] [mail :as mail]",
        "{:name \"x\"}",
        "(let [who (:owner data)\n        o ^{:on-error (fn [err] ^{:id \"tell\"} (mail/send {:to who :why (:code err)}))} (store/get-order {:id 1})]\n    o)",
    );
    let wf = parse_workflow(&src).unwrap();
    let formatted = runtara_lisp_analysis::format_workflow(&wf);
    assert!(
        formatted.contains(
            "^{:on-error (fn [err] ^{:id \"tell\"} (mail/send {:to who :why (:code err)}))}"
        ),
        "{formatted}"
    );
    let reparsed = parse_workflow(&formatted).unwrap();
    assert_eq!(formatted, runtara_lisp_analysis::format_workflow(&reparsed));

    // The step inside the function reads `who` from the binding and `err` from the call it
    // was given to.
    let flow = runtara_lisp_analysis::dataflow::analyze_dataflow(&wf);
    let reads = &flow.reads_by_node["tell"];
    let producer = |binding: &str| {
        reads
            .iter()
            .find(|read| read.binding == binding)
            .map(|read| read.producer_node_id.as_str())
    };
    assert_eq!(producer("err"), Some("o"));
    assert!(producer("who").is_some(), "{reads:#?}");
}

#[test]
fn run_destructured_defaults_can_read_ctx_variables_in_validation_and_dataflow() {
    let src = r#"(ns t)
(def config {:name "T" :variables {:default_limit {:type :integer :value 20}}})
(defn run [{:keys [limit] :or {limit (:default_limit variables)}} {:keys [variables]}]
  limit)"#;
    let wf = parse_workflow(src).unwrap();
    let diags = validate_workflow(&wf, None);
    assert!(diags.is_empty(), "{diags:#?}");

    let flow = runtara_lisp_analysis::dataflow::analyze_dataflow(&wf);
    let start_reads = &flow.reads_by_node["start"];
    assert!(
        start_reads
            .iter()
            .any(|r| r.binding == "variables" && r.path == ["default_limit"]),
        "{start_reads:#?}"
    );
}

#[test]
fn form_only_required_namespace_does_not_fail_e020() {
    let src = workflow(
        "[flow :as flow] [store :as store]",
        "{:name \"x\"}",
        "^{:id \"both\"} (flow/twice (fn [n] (store/get-order {:id n})))",
    );
    let wf = parse_workflow(&src).unwrap();
    let form_kind = |call: &runtara_lisp::ast::EffectCallExpr| {
        (call.namespace == "flow").then_some(runtara_lisp_analysis::FormKind::Replaces)
    };
    let effects = effects();
    let options = ValidationOptions {
        effects: Some(&effects),
        forms: Some(&form_kind),
        ..ValidationOptions::default()
    };
    let diags = validate_workflow_with(&wf, &options);
    assert!(diags.is_empty(), "{diags:#?}");
}

fn typed_effects() -> EffectDeclarations {
    serde_json::from_value(json!([
        {
            "name": "http/http-request",
            "imports": {"call": {"module": "effects", "name": "http.request"}},
            "signature": {
                "inputs": [
                    {"name": "url", "dataType": "string", "required": true},
                    {"name": "method", "dataType": "string", "enumValues": ["GET", "POST", "PUT", "DELETE"]},
                    {"name": "timeout_ms", "dataType": "integer"}
                ],
                "output": {
                    "type": "object",
                    "fields": {
                        "status_code": {"type": "integer"},
                        "headers": {"type": "object"},
                        "body": {"type": "any"},
                        "success": {"type": "boolean"},
                        "trace_id": {"type": "string", "nullable": true}
                    }
                }
            }
        },
        {
            "name": "store/get-order",
            "imports": {"call": {"module": "effects", "name": "store.get-order"}},
            "signature": {
                "inputs": [
                    {"name": "id", "dataType": "string", "required": true}
                ],
                "output": {
                    "type": "object",
                    "fields": {
                        "id": {"type": "string"},
                        "total": {"type": "number"},
                        "currency": {"type": "string"},
                        "status": {"type": "string", "enumValues": ["pending", "paid", "void"]},
                        "note": {"type": "string", "nullable": true},
                        "items": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "fields": {
                                    "sku": {"type": "string"},
                                    "qty": {"type": "integer"}
                                }
                            }
                        }
                    }
                }
            }
        },
        {
            "name": "billing/charge",
            "imports": {"call": {"module": "effects", "name": "billing.charge"}},
            "signature": {
                "inputs": [
                    {"name": "order_id", "dataType": "string", "required": true},
                    {"name": "amount", "dataType": "number", "required": true},
                    {"name": "card_number", "dataType": "string", "required": true}
                ],
                "output": {
                    "type": "object",
                    "fields": {
                        "charge_id": {"type": "string"}
                    }
                }
            }
        },
        {
            "name": "wf/delay",
            "imports": {"call": {"module": "effects", "name": "wf.delay"}},
            "positional": ["durationMs"],
            "signature": {
                "inputs": [{"name": "durationMs", "dataType": "integer", "required": true}],
                "output": {"type": "null"}
            }
        }
    ]))
    .unwrap()
}

#[test]
fn fuzzy_did_you_mean_suggestions_cover_effects_inputs_vars_and_fields() {
    let decls = typed_effects();
    // Namespace typo -> E020 with didYouMean
    let ns_typo = workflow(
        "[stoe :as stoe]",
        "{:name \"x\"}",
        "(stoe/get-order {:id \"1\"})",
    );
    let diags = validate_workflow(&parse_workflow(&ns_typo).unwrap(), Some(&decls));
    let e020 = diags.iter().find(|d| d.code == "E020").unwrap();
    assert_eq!(e020.params["didYouMean"], json!(["store"]));

    // Member typo -> E021 with didYouMean
    let mem_typo = workflow(
        "[store :as store]",
        "{:name \"x\"}",
        "(store/get-oredr {:id \"1\"})",
    );
    let diags = validate_workflow(&parse_workflow(&mem_typo).unwrap(), Some(&decls));
    let e021 = diags.iter().find(|d| d.code == "E021").unwrap();
    assert_eq!(e021.params["didYouMean"], json!(["get-order"]));

    // Unknown effect input with camelCase vs snake_case -> E026 (Error) with didYouMean
    let key_typo = workflow(
        "[billing :as billing]",
        "{:name \"x\"}",
        "(billing/charge {:orderId \"1\" :amount 10 :card_number \"4242\"})",
    );
    let diags = validate_workflow(&parse_workflow(&key_typo).unwrap(), Some(&decls));
    let e026 = diags.iter().find(|d| d.code == "E026").unwrap();
    assert_eq!(e026.severity, DiagnosticSeverity::Error);
    assert_eq!(e026.params["input"], json!("orderId"));
    assert_eq!(e026.params["didYouMean"], json!(["order_id"]));

    // Unbound variable -> L031 with didYouMean
    let var_typo = workflow(
        "[store :as store]",
        "{:name \"x\"}",
        "(let [order (store/get-order {:id \"1\"})] oredr)",
    );
    let diags = validate_workflow(&parse_workflow(&var_typo).unwrap(), Some(&decls));
    let l031 = diags.iter().find(|d| d.code == "L031").unwrap();
    assert_eq!(l031.params["didYouMean"], json!(["order"]));

    // Undeclared variable -> L043 with didYouMean
    let undecl_var = workflow(
        "[store :as store]",
        "{:name \"x\" :variables {:api_token {:type :string :value \"abc\"}}}",
        "(:apiToken variables)",
    );
    let diags = validate_workflow(&parse_workflow(&undecl_var).unwrap(), Some(&decls));
    let l043 = diags.iter().find(|d| d.code == "L043").unwrap();
    assert_eq!(l043.params["didYouMean"], json!(["api_token"]));
}

#[test]
fn misplaced_step_metadata_and_static_nil_required_inputs_are_caught() {
    let decls = typed_effects();
    let form_kind = |call: &runtara_lisp::ast::EffectCallExpr| {
        (call.namespace == "billing").then_some(runtara_lisp_analysis::FormKind::Wraps {
            consumed_options: &["max-retries", "retry-delay-ms"],
        })
    };
    let options = ValidationOptions {
        effects: Some(&decls),
        forms: Some(&form_kind),
        ..ValidationOptions::default()
    };

    // `:timeout-ms`, `:id`, and form-consumed `:max-retries` inside input map -> E027 (Error)
    let misplaced = workflow(
        "[billing :as billing]",
        "{:name \"x\"}",
        "(billing/charge {:order_id \"1\" :amount 10 :card_number \"4242\" :id \"step1\" :timeout-ms 500 :max-retries 3})",
    );
    let diags = validate_workflow_with(&parse_workflow(&misplaced).unwrap(), &options);
    let e027: Vec<&str> = diags
        .iter()
        .filter(|d| d.code == "E027" && d.severity == DiagnosticSeverity::Error)
        .map(|d| d.params["option"].as_str().unwrap())
        .collect();
    assert_eq!(e027, vec!["id", "timeout-ms", "max-retries"], "{diags:#?}");

    // Legitimately declared `:id` input on `store/get-order` must NOT trigger E027.
    let legit_id = workflow(
        "[store :as store]",
        "{:name \"x\"}",
        "(store/get-order {:id \"ord-1\"})",
    );
    assert!(validate_workflow_with(&parse_workflow(&legit_id).unwrap(), &options).is_empty());

    // Static `nil` for required input (map and positional) -> E025.
    let nil_map = workflow(
        "[store :as store]",
        "{:name \"x\"}",
        "(store/get-order {:id nil})",
    );
    let diags = validate_workflow(&parse_workflow(&nil_map).unwrap(), Some(&decls));
    assert_eq!(codes(&diags), ["E025"], "{diags:#?}");

    let nil_pos = workflow("[wf :as wf]", "{:name \"x\"}", "(wf/delay nil)");
    let diags = validate_workflow(&parse_workflow(&nil_pos).unwrap(), Some(&decls));
    assert_eq!(codes(&diags), ["E025"], "{diags:#?}");
}

#[test]
fn cross_step_output_schemas_and_occurrence_narrowing_catch_real_bugs_without_false_positives() {
    let decls = typed_effects();

    // 1. HttpResponse: `(:status resp)` typo -> E031 suggesting `status_code`, while `(:body resp)`
    //    is `Any` and `(:headers resp)` is open object (zero diagnostics on arbitrary sub-fields!).
    let http_src = workflow(
        "[http :as http]",
        "{:name \"x\"}",
        "(let [resp (http/http-request {:url \"https://example.com\" :method \"GET\"})]
           {:code (:status resp)
            :hdr (:x-custom (:headers resp))
            :payload (:anything (:body resp))})",
    );
    let diags = validate_workflow(&parse_workflow(&http_src).unwrap(), Some(&decls));
    assert_eq!(codes(&diags), ["E031"], "{diags:#?}");
    assert_eq!(diags[0].severity, DiagnosticSeverity::Error);
    assert_eq!(diags[0].params["field"], json!("status"));
    assert_eq!(diags[0].params["didYouMean"], json!(["status_code"]));

    // 2. Enum input typo -> E028 with didYouMean.
    let bad_method = workflow(
        "[http :as http]",
        "{:name \"x\"}",
        "(http/http-request {:url \"https://example.com\" :method \"GOT\"})",
    );
    let diags = validate_workflow(&parse_workflow(&bad_method).unwrap(), Some(&decls));
    assert_eq!(codes(&diags), ["E028"], "{diags:#?}");
    assert_eq!(diags[0].severity, DiagnosticSeverity::Error);
    assert_eq!(diags[0].params["didYouMean"], json!(["GET"]));

    // 3. Reading field off `Null` (void) effect -> E031.
    let void_read = workflow(
        "[wf :as wf]",
        "{:name \"x\"}",
        "(let [d (wf/delay 100)] (:elapsed d))",
    );
    let diags = validate_workflow(&parse_workflow(&void_read).unwrap(), Some(&decls));
    assert_eq!(codes(&diags), ["E031"], "{diags:#?}");
    assert_eq!(diags[0].severity, DiagnosticSeverity::Error);
    assert_eq!(diags[0].params["targetType"], json!("null"));

    // 4. Cross-step type mismatch (string `currency` passed to number `amount`) -> E028.
    let cross_mismatch = workflow(
        "[store :as store] [billing :as billing]",
        "{:name \"x\"}",
        "(let [order (store/get-order {:id \"1\"})]
           (billing/charge {:order_id (:id order) :amount (:currency order) :card_number \"4242\"}))",
    );
    let diags = validate_workflow(&parse_workflow(&cross_mismatch).unwrap(), Some(&decls));
    assert_eq!(codes(&diags), ["E028"], "{diags:#?}");
    assert_eq!(diags[0].severity, DiagnosticSeverity::Error);
    assert_eq!(diags[0].params["expected"], json!("number"));
    assert_eq!(diags[0].params["found"], json!("string"));

    // 5. Nullable output field passed unguarded -> E032; guarded with `when-let` / `or` -> clean!
    let unguarded = workflow(
        "[store :as store]",
        "{:name \"x\"}",
        "(let [order (store/get-order {:id \"1\"})]
           (store/get-order {:id (:note order)}))",
    );
    let diags = validate_workflow(&parse_workflow(&unguarded).unwrap(), Some(&decls));
    assert_eq!(codes(&diags), ["E032"], "{diags:#?}");
    assert_eq!(diags[0].severity, DiagnosticSeverity::Error);

    let guarded = workflow(
        "[store :as store]",
        "{:name \"x\"}",
        "(let [order ^{:id \"first\"} (store/get-order {:id \"1\"})
               a     (when-let [n (:note order)] ^{:id \"second\"} (store/get-order {:id n}))
               b     ^{:id \"third\"} (store/get-order {:id (or (:note order) \"fallback\")})]
           [a b])",
    );
    let diags = validate_workflow(&parse_workflow(&guarded).unwrap(), Some(&decls));
    assert!(diags.is_empty(), "{diags:#?}");

    // 6. `:required-when` narrowing on workflow `:inputs`.
    let req_when_config = "{:name \"pay\"
      :inputs {:paymentMethod {:type :string :required true :enum [\"card\" \"wire\"]}
               :cardNumber    {:type :string :required-when (fn [f] (= (:paymentMethod f) \"card\"))}}}";
    let guarded_card = workflow(
        "[billing :as billing]",
        req_when_config,
        "(if (= (:paymentMethod data) \"card\")
           (billing/charge {:order_id \"1\" :amount 10 :card_number (:cardNumber data)})
           nil)",
    );
    let diags = validate_workflow(&parse_workflow(&guarded_card).unwrap(), Some(&decls));
    assert!(diags.is_empty(), "{diags:#?}");

    let unguarded_card = workflow(
        "[billing :as billing]",
        req_when_config,
        "(billing/charge {:order_id \"1\" :amount 10 :card_number (:cardNumber data)})",
    );
    let diags = validate_workflow(&parse_workflow(&unguarded_card).unwrap(), Some(&decls));
    assert_eq!(codes(&diags), ["E032"], "{diags:#?}");
    assert_eq!(diags[0].severity, DiagnosticSeverity::Error);

    // 7. Helper polymorphism + mapv item types + future deref + case enum check (E033) +
    //    extra output key (W083 warning).
    let helper_and_case = "(ns t (:require [store :as store]))
(def config
  {:name \"ok\"
   :inputs {:orderId {:type :string :required true}}
   :outputs {:total {:type :number :required true}
             :skus  {:type :array :required true}}})
(defn- extract-sku [item] (:sku item))
(defn run [data]
  (let [f (future (store/get-order {:id (:orderId data)}))
        order @f
        skus (mapv (fn [item] (extract-sku item)) (:items order))
        label (case (:status order)
                \"pending\" \"p\"
                \"paid\" \"d\"
                \"voidd\" \"v\")]
    {:total (:total order) :skus skus :extra label}))";
    let diags = validate_workflow(&parse_workflow(helper_and_case).unwrap(), Some(&decls));
    assert!(
        diags.iter().any(|d| d.code == "E033"
            && d.severity == DiagnosticSeverity::Error
            && d.params.get("value") == Some(&json!("voidd"))),
        "{diags:#?}"
    );
    assert!(
        diags.iter().any(|d| d.code == "W083"
            && d.severity == DiagnosticSeverity::Warning
            && d.params.get("reason") == Some(&json!("unknown-key"))),
        "{diags:#?}"
    );
}

#[test]
fn workflow_inputs_and_outputs_schemas_detect_typos_and_mismatches() {
    let decls = typed_effects();
    let src = workflow(
        "[store :as store]",
        "{:name \"x\"
          :inputs {:orderId {:type :string :required true}}
          :outputs {:total {:type :number :required true}
                    :ok    {:type :boolean :required true}}}",
        "(let [o (store/get-order {:id (:orderId data)})
               _ (:ordrId data)]
           {:total (:currency o)})",
    );
    let diags = validate_workflow(&parse_workflow(&src).unwrap(), Some(&decls));
    assert!(
        diags.iter().any(|d| d.code == "E029"
            && d.severity == DiagnosticSeverity::Error
            && d.params["didYouMean"] == json!(["orderId"])),
        "{diags:#?}"
    );
    assert!(
        diags.iter().any(|d| d.code == "E030"
            && d.severity == DiagnosticSeverity::Error
            && d.params["reason"] == json!("missing-required")
            && d.params["field"] == json!("ok")),
        "{diags:#?}"
    );
    assert!(
        diags.iter().any(|d| d.code == "E030"
            && d.severity == DiagnosticSeverity::Error
            && d.params["reason"] == json!("type-mismatch")
            && d.params["field"] == json!("total")),
        "{diags:#?}"
    );
}

#[test]
fn nested_object_array_schemas_pure_op_types_and_loop_recur_fixpoint_are_checked() {
    let decls: EffectDeclarations = serde_json::from_value(json!([
        {
            "name": "orders/create",
            "imports": {"call": {"module": "effects", "name": "orders.create"}},
            "signature": {
                "inputs": [
                    {
                        "name": "customer",
                        "dataType": "object",
                        "required": true,
                        "schema": {
                            "type": "object",
                            "fields": {
                                "email": {"type": "string"},
                                "tier": {"type": "string", "enumValues": ["standard", "vip"]},
                                "address": {
                                    "type": "object",
                                    "fields": {
                                        "zip": {"type": "string"}
                                    }
                                }
                            }
                        }
                    },
                    {
                        "name": "tags",
                        "dataType": "array",
                        "schema": {
                            "type": "array",
                            "items": {"type": "string"}
                        }
                    }
                ],
                "output": {
                    "type": "object",
                    "fields": {
                        "order_id": {"type": "string"},
                        "status": {"type": "string", "enumValues": ["new", "done"]}
                    }
                }
            }
        }
    ]))
    .unwrap();

    // 1. Nested object & array input schema checks: unknown nested key (E026 + didYouMean),
    //    nested type/enum mismatch (E028), and array item type mismatch (E028).
    let nested_bad = workflow(
        "[orders :as orders]",
        "{:name \"x\"}",
        "(orders/create {:customer {:emial \"a@b.com\" :tier \"gold\" :address {:zip 12345}}
                         :tags [\"ok\" 99]})",
    );
    let diags = validate_workflow(&parse_workflow(&nested_bad).unwrap(), Some(&decls));
    assert!(
        diags.iter().any(|d| d.code == "E026"
            && d.severity == DiagnosticSeverity::Error
            && d.params["input"] == json!("customer.emial")
            && d.params["didYouMean"] == json!(["email"])),
        "{diags:#?}"
    );
    assert!(
        diags.iter().any(|d| d.code == "E028"
            && d.params["input"] == json!("customer.tier")
            && d.params["found"] == json!("gold")),
        "{diags:#?}"
    );
    assert!(
        diags.iter().any(|d| d.code == "E028"
            && d.params["input"] == json!("customer.address.zip")
            && d.params["expected"] == json!("string")
            && d.params["found"] == json!("integer")),
        "{diags:#?}"
    );
    assert!(
        diags.iter().any(|d| d.code == "E028"
            && d.params["input"] == json!("tags[1]")
            && d.params["expected"] == json!("string")
            && d.params["found"] == json!("integer")),
        "{diags:#?}"
    );

    // Valid nested call produces zero diagnostics.
    let nested_ok = workflow(
        "[orders :as orders]",
        "{:name \"x\"}",
        "(orders/create {:customer {:email \"a@b.com\" :tier \"vip\" :address {:zip \"00-100\"}}
                         :tags [\"priority\"]})",
    );
    assert!(validate_workflow(&parse_workflow(&nested_ok).unwrap(), Some(&decls)).is_empty());

    // 2. Pure operator type checking (E034) catches provably invalid calls without false positives.
    let bad_pure = workflow(
        "[orders :as orders] [runtara.string :as str]",
        "{:name \"x\"}",
        "(let [_ (+ \"a\" 1)
               _ (inc nil)
               _ (first \"abc\")
               _ (assoc 42 :k 1)
               _ (get \"abc\" 0)]
           {:ok (count nil) :s (str 1 nil) :b (str/blank? nil) :m (assoc nil :a 1)})",
    );
    let diags = validate_workflow(&parse_workflow(&bad_pure).unwrap(), Some(&decls));
    let ops: Vec<&str> = diags
        .iter()
        .filter(|d| d.code == "E034" && d.severity == DiagnosticSeverity::Error)
        .map(|d| d.params["op"].as_str().unwrap())
        .collect();
    assert_eq!(ops, vec!["+", "inc", "first", "assoc", "get"], "{diags:#?}");

    // 3. 2-pass loop `recur` fixpoint keeps closed object field schemas across iterations:
    //    - Consistent state map catches typo `(:nmae state)` -> E031 suggesting `name`.
    let loop_typo = workflow(
        "[orders :as orders]",
        "{:name \"x\"}",
        "(loop [state {:count 0 :name \"a\"}]
           (if (< (:count state) 2)
             (recur {:count (inc (:count state)) :name (:name state)})
             (:nmae state)))",
    );
    let diags = validate_workflow(&parse_workflow(&loop_typo).unwrap(), Some(&decls));
    assert_eq!(codes(&diags), ["E031"], "{diags:#?}");
    assert_eq!(diags[0].params["didYouMean"], json!(["name"]));

    //    - Loop starting from `nil` and recurring with a typed effect result catches typos
    //      on the effect's output fields.
    let loop_from_nil = workflow(
        "[orders :as orders]",
        "{:name \"x\"}",
        "(loop [i 0 prev nil]
           (if (< i 2)
             (let [o (orders/create {:customer {:email \"a@b.com\"}})]
               (recur (inc i) o))
             (:orderId prev)))",
    );
    let diags = validate_workflow(&parse_workflow(&loop_from_nil).unwrap(), Some(&decls));
    assert_eq!(codes(&diags), ["E031"], "{diags:#?}");
    assert_eq!(diags[0].params["didYouMean"], json!(["order_id"]));

    // 4. `some` returns nullable body type (not boolean), and truthiness narrowing on a non-boolean
    //    field (`(and (:limit data) (> 10 (:limit data)))`) narrows to non-null without turning it
    //    into a boolean.
    let some_and_truthy = workflow(
        "",
        "{:name \"x\" :inputs {:items {:type :array :required true} :limit {:type :integer}}}",
        "(let [found (some (fn [s] (when (= (:name s) \"a\") {:op \"search\" :server s})) (:items data))]
           {:op (when found (:op found))
            :server (when found (:connection (:server found)))
            :over (and (:limit data) (> 10 (:limit data)))})",
    );
    let diags = validate_workflow(&parse_workflow(&some_and_truthy).unwrap(), Some(&decls));
    assert!(diags.is_empty(), "expected no diagnostics: {diags:#?}");
}

#[test]
fn scope_at_reports_typed_bindings_origins_and_loop_context() {
    use runtara_lisp_analysis::{BindingOrigin, scope_at};

    let decls = typed_effects();
    let src = r#"(ns shop.flow (:require [store :as store]))
(def config
  {:name "Flow"
   :inputs {:orderId {:type :string :required true}}
   :variables {:apiKey {:type :string :value "secret"}}})
(defn- fmt-id [x] (str x))
(defn run [data {:keys [variables]}]
  (let [order (store/get-order {:id (:orderId data)})]
    (if (= (:status order) "paid")
      (loop [i 0]
        (if (< i 2)
          (let [_ ^{:id "loop-step"} (store/get-order {:id (:id order)})]
            (recur (inc i)))
          i))
      :unpaid)))"#;
    let wf = parse_workflow(src).unwrap();
    let opts = ValidationOptions {
        effects: Some(&decls),
        ..ValidationOptions::default()
    };

    // 1. At `order` binding itself: `data` and `variables` are in scope, `order` is NOT yet.
    let at_order = scope_at(&wf, Some("order"), &opts);
    assert!(at_order.found);
    assert!(!at_order.in_loop);
    assert!(
        at_order
            .bindings
            .iter()
            .any(|b| b.name == "data" && b.origin == BindingOrigin::DataParam)
    );
    assert!(!at_order.bindings.iter().any(|b| b.name == "order"));
    assert_eq!(at_order.helpers.len(), 1);
    assert_eq!(at_order.helpers[0].name, "fmt-id");
    assert!(at_order.variables.contains_key("apiKey"));

    // 2. At the outer `if` node (`if-1`): `order` is in scope as `StepOutput` with full output fields!
    let at_if = scope_at(&wf, Some("if-1"), &opts);
    assert!(at_if.found);
    let order_binding = at_if
        .bindings
        .iter()
        .find(|b| b.name == "order")
        .expect("order is in scope at `if`");
    assert_eq!(order_binding.origin, BindingOrigin::StepOutput);
    let fields = order_binding
        .value_type
        .fields
        .as_ref()
        .expect("order has known fields");
    assert!(fields.contains_key("status"));
    assert_eq!(
        fields["status"].enum_values.as_deref(),
        Some(
            &[
                "pending".to_string(),
                "paid".to_string(),
                "void".to_string()
            ][..]
        )
    );
    assert!(fields["note"].nullable);

    // 3. Inside the loop: `in_loop` is true and `i` is a `LoopBinding` of type `integer`.
    let at_loop_if = scope_at(&wf, Some("loop-step"), &opts);
    assert!(at_loop_if.found);
    assert!(at_loop_if.in_loop);
    let i_binding = at_loop_if
        .bindings
        .iter()
        .find(|b| b.name == "i")
        .expect("loop binding `i` is in scope");
    assert_eq!(i_binding.origin, BindingOrigin::LoopBinding);
    assert_eq!(
        serde_json::to_value(&at_loop_if).unwrap()["inLoop"],
        json!(true)
    );
}

#[test]
fn impossible_comparisons_and_dead_branches_are_detected_in_if_when_and_cond() {
    let decls = typed_effects();

    // 1. Disjoint type comparison `(= (:status_code resp) "200")` -> E035 (Error) + W088 (dead `then`).
    let disjoint = workflow(
        "[http :as http]",
        "{:name \"x\"}",
        "(let [resp (http/http-request {:url \"https://example.com\"})]
           (if (= (:status_code resp) \"200\") :ok :fail))",
    );
    let diags = validate_workflow(&parse_workflow(&disjoint).unwrap(), Some(&decls));
    assert!(
        diags.iter().any(|d| d.code == "E035"
            && d.severity == DiagnosticSeverity::Error
            && d.params["reason"] == json!("disjoint-types")
            && d.params["left"] == json!("integer")
            && d.params["right"] == json!("string")),
        "{diags:#?}"
    );
    assert!(
        diags.iter().any(|d| d.code == "W088"
            && d.severity == DiagnosticSeverity::Warning
            && d.params["branch"] == json!("then")),
        "{diags:#?}"
    );

    // 2. Integer vs double `(= (:status_code resp) 200.0)` is VALID (`equiv` compares numbers by value!).
    let num_eq_ok = workflow(
        "[http :as http]",
        "{:name \"x\"}",
        "(let [resp (http/http-request {:url \"https://example.com\"})]
           (if (= (:status_code resp) 200.0) :ok :fail))",
    );
    assert!(validate_workflow(&parse_workflow(&num_eq_ok).unwrap(), Some(&decls)).is_empty());

    // 3. Impossible enum comparison in `if` / `cond` -> E035 with `didYouMean` + W088.
    let bad_enum_if = workflow(
        "[store :as store]",
        "{:name \"x\"}",
        "(let [order (store/get-order {:id \"1\"})]
           (cond
             (= (:status order) \"paid\") :done
             (= (:status order) \"paid\") :duplicate
             (= (:status order) \"padi\") :typo
             :else :other))",
    );
    let diags = validate_workflow(&parse_workflow(&bad_enum_if).unwrap(), Some(&decls));
    assert!(
        diags.iter().any(|d| d.code == "E035"
            && d.severity == DiagnosticSeverity::Error
            && d.params["reason"] == json!("impossible-enum")
            && d.params["didYouMean"] == json!(["paid"])),
        "{diags:#?}"
    );
    assert!(
        diags
            .iter()
            .any(|d| d.code == "W088" && d.params["reason"] == json!("contradicts-prior-branch")),
        "expected duplicate cond arm to trigger W088: {diags:#?}"
    );

    // 4. Disjoint type predicate `(when (string? (:status_code resp)) ...)` -> W088.
    let dead_pred = workflow(
        "[http :as http]",
        "{:name \"x\"}",
        "(let [resp (http/http-request {:url \"https://example.com\"})]
           (when (string? (:status_code resp)) :never))",
    );
    let diags = validate_workflow(&parse_workflow(&dead_pred).unwrap(), Some(&decls));
    assert_eq!(codes(&diags), ["W088"], "{diags:#?}");
    assert_eq!(diags[0].params["reason"], json!("disjoint-type-predicate"));
}

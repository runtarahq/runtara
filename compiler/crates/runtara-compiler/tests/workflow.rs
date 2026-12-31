// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A workflow compiled and run over the fake host: the module, its description, and what the
//! effect cases do not say.

mod common;

use common::{durable_runtime_bytes, runtime_bytes};
use runtara_compiler::workflow::{
    CompileError, Compiled, compile, compile_kernel, compile_kernel_carrying, compile_with,
};
use runtara_lisp::EffectName;
use runtara_lisp_forms::{EffectCall, GExpr, Handler, IdFrom, LowerError, Step};
use runtara_test_host::forms::TestForms;
use runtara_test_host::{Answer, Ended, Host, declarations, run};
use serde_json::{Value, json};
use wasmtime::{Engine, Module};

const SOURCE: &str = r#"
(ns orders.total
  (:require [runtara.core :as wf]
            [store :as store]))

(def config {:name "Order total"})

(defn run [data]
  (let [order ^{:timeout-ms 500} (store/get-order {:id (:id data)})
        _     (wf/log :info (str "order " (:id order)))]
    {:total (reduce + 0 (mapv (fn [l] (* (:qty l) (:price l))) (:lines order)))}))
"#;

fn compiled(source: &str, runtime: &[u8]) -> Compiled {
    let effects = declarations(&["store/get-order"], &[("store/get-order", "id")]);
    let compiled = compile(source, &effects, runtime).unwrap_or_else(|e| panic!("{e}"));
    wasmparser::Validator::new()
        .validate_all(&compiled.module)
        .unwrap_or_else(|e| panic!("the compiled module is not valid: {e}"));
    compiled
}

fn order() -> Value {
    json!({"id": "o1", "lines": [{"qty": 2, "price": 5}, {"qty": 1, "price": 3}]})
}

fn run_once(compiled: &Compiled, host: Host, data: Value) -> (Ended, Host) {
    let engine = Engine::default();
    let module = Module::new(&engine, &compiled.module).expect("wasmtime compiles the module");
    run(
        &engine,
        &module,
        &compiled.description,
        host,
        &json!({"data": data}),
    )
}

#[test]
fn a_workflow_runs_with_no_plug() {
    let compiled = compiled(SOURCE, runtime_bytes());
    let mut host = Host::default();
    host.script("store/get-order", Answer::Value(order()));
    let (ended, host) = run_once(&compiled, host, json!({"id": "o1"}));
    assert_eq!(ended, Ended::Value(json!({"total": 13})));
    let calls: Vec<(&str, &Value)> = host
        .calls
        .iter()
        .map(|c| (c.effect.as_str(), &c.arguments))
        .collect();
    assert_eq!(
        calls,
        [
            (
                "store/get-order",
                &json!({"input": {"id": "o1"}, "options": {"timeout-ms": 500}})
            ),
            (
                "runtara.core/log",
                &json!({"input": {"level": "info", "message": "order o1"}})
            ),
        ]
    );
    assert_eq!((host.gets, host.puts), (0, 0));
}

#[test]
fn the_description_names_steps_sites_and_imports() {
    let plain = compiled(SOURCE, runtime_bytes()).description;
    let durable = compiled(SOURCE, durable_runtime_bytes()).description;
    assert!(!plain.has_plug);
    assert!(durable.has_plug);
    let plain_json = plain.to_json();
    let order_span = plain.step_spans[0].expect("order step span");
    let log_span = plain.step_spans[1].expect("log step span");
    assert_eq!(plain.site_spans, vec![Some(order_span), Some(log_span)]);
    assert_eq!(plain.synthetic_sites, vec![false, false]);
    let span_val = |s: runtara_lisp::Span| json!({"start": s.start, "end": s.end, "line": s.line, "col": s.col});
    assert_eq!(
        plain_json,
        json!({
            "steps": [
                {"stepId": "order", "kind": "store/get-order", "effect": "store/get-order",
                 "name": null, "path": [], "parent": null, "idFrom": "name",
                 "resultUsed": true, "caught": false, "span": span_val(order_span)},
                {"stepId": "log", "kind": "Log", "effect": "runtara.core/log",
                 "name": null, "path": [], "parent": null, "idFrom": "derived",
                 "resultUsed": false, "caught": false, "span": span_val(log_span)},
            ],
            "sites": [
                {"effect": "store/get-order", "group": 0, "ordinal": 0, "path": [],
                 "required": [{"name": "id", "type": "any"}],
                 "span": span_val(order_span), "synthetic": false},
                {"effect": "runtara.core/log", "group": 1, "ordinal": 0, "path": [], "required": [],
                 "span": span_val(log_span), "synthetic": false},
            ],
            "fails": [],
            "imports": [
                {"module": "effects", "name": "store/get-order", "effects": ["store/get-order"],
                 "role": "call"},
                {"module": "effects", "name": "runtara.core/log", "effects": ["runtara.core/log"],
                 "role": "call"},
            ],
            "hasPlug": false,
            "fingerprint": plain.fingerprint,
        })
    );
    // The durable module imports its store ahead of the effects, and nothing else differs
    // but the fingerprint, which the runtime module is part of.
    let names: Vec<(&str, &str)> = durable
        .imports
        .iter()
        .map(|i| (i.module.as_str(), i.name.as_str()))
        .collect();
    assert_eq!(names[..2], [("durable", "get"), ("durable", "put")]);
    assert_eq!(durable.imports[2..], plain.imports[..]);
    assert_eq!(
        (&durable.steps, &durable.sites),
        (&plain.steps, &plain.sites)
    );
    assert_ne!(durable.fingerprint, plain.fingerprint);
    assert_eq!(plain.fingerprint.len(), 64);
    assert_eq!(
        plain.fingerprint,
        compiled(SOURCE, runtime_bytes()).description.fingerprint
    );

    // What the module imports is what the description says, in the same order.
    let engine = Engine::default();
    let module = Module::new(&engine, &compiled(SOURCE, durable_runtime_bytes()).module).unwrap();
    let imported: Vec<(String, String)> = module
        .imports()
        .map(|i| (i.module().to_string(), i.name().to_string()))
        .collect();
    let described: Vec<(String, String)> = durable
        .imports
        .iter()
        .map(|i| (i.module.clone(), i.name.clone()))
        .collect();
    assert_eq!(imported, described);
    let exports: Vec<&str> = module.exports().map(|e| e.name()).collect();
    assert_eq!(exports, ["memory", "alloc", "run"]);
}

/// Steps inside a mapping form and a loop, and steps in futures.
const NESTED: &str = r#"
(ns orders.each
  (:require [runtara.core :as wf]
            [store :as store]))

(defn run [data]
  (let [head (store/get-order {:id 0})
        both (let [a (future (store/get-order {:id 1}))
                   b (future (store/get-order {:id 2}))]
               {:a @a :b @b})
        rows (mapv (fn [id]
                     (let [order (store/get-order {:id id})]
                       (loop [n 0]
                         (if (< n 1)
                           (do (wf/log :info "again") (recur (inc n)))
                           order))))
                   (:ids data))]
    {:rows rows}))
"#;

/// A step says what each entry of its path counts: the step around the loop, the mapping
/// form or the futures that number it.
#[test]
fn the_description_names_each_fail_the_author_wrote_and_whether_it_is_caught() {
    let source = r#"
(ns orders.check
  (:require [store :as store]))

(def config {:name "Check"})

(defn- must [x] (if x x (fail {:code "NONE"})))

(defn run [data]
  (let [order   (store/get-order {:id 1})
        unpaid  (fail {:code "UNPAID"})
        soft    (try (fn [] (if (:id order) (fail {:code "SOFT"}) 1)) (fn [e] (:code e)))
        checked (future (let [o (store/get-order {:id 2})] (if (:paid o) o (fail {:code "LATE"}))))
        kept    (must (:id order))]
    [unpaid soft @checked kept]))
"#;
    for runtime in [runtime_bytes(), durable_runtime_bytes()] {
        let description = compiled(source, runtime).description;
        let fails: Vec<(&str, IdFrom, bool)> = description
            .fails
            .iter()
            .map(|f| (f.id.as_str(), f.id_from, f.caught))
            .collect();
        // A `fail` bound to a name is named after it; one that is not is numbered. The
        // helper's `fail` is no construct of the workflow's, and has no place.
        assert_eq!(
            fails,
            [
                ("unpaid", IdFrom::Name, false),
                ("fail-1", IdFrom::Derived, true),
                ("fail-2", IdFrom::Derived, true),
            ]
        );
        // The one in the future is inside the future's step.
        let late = &description.fails[2];
        let step = &description.steps[late.group.expect("a step around it") as usize];
        assert_eq!(step.step_id, "checked");
        assert_eq!(late.path, step.path);
        // Each has its span, and the description writes them as the tables do.
        let unpaid = description.fail_spans[0].expect("a span");
        assert_eq!(
            &source[unpaid.start..unpaid.end],
            r#"(fail {:code "UNPAID"})"#
        );
        let json = description.to_json();
        assert_eq!(json["fails"][0]["id"], "unpaid");
        assert_eq!(json["fails"][0]["idFrom"], "name");
        assert_eq!(json["fails"][0]["caught"], false);
        assert_eq!(json["fails"][0]["span"]["start"], unpaid.start);
        // No `fail` is a step: the steps are the calls and the future's.
        let steps: Vec<&str> = description
            .steps
            .iter()
            .map(|s| s.step_id.as_str())
            .collect();
        assert_eq!(steps, ["order", "checked", "o"]);
    }
}

#[test]
fn a_step_knows_which_step_each_entry_of_its_path_is_counted_in() {
    let description = compiled(NESTED, durable_runtime_bytes()).description;
    let at = |id: &str| {
        description
            .steps
            .iter()
            .position(|step| step.step_id == id)
            .unwrap_or_else(|| panic!("no step `{id}` in {:?}", description.steps)) as u32
    };
    let path = |id: &str| description.steps[at(id) as usize].path.clone();
    use runtara_durable_keys::Entry::{Branch, Pass};
    assert_eq!(path("head"), []);
    // Each future is a parallel body, and the step of it: its number is left out of keys.
    assert_eq!(path("a"), [Branch]);
    assert_eq!(path("b"), [Branch]);
    assert_eq!(path("rows"), []);
    assert_eq!(path("order"), [Pass(at("rows"))]);
    let looped = description
        .steps
        .iter()
        .find(|step| step.kind == "Loop")
        .expect("the loop is a step");
    assert_eq!(looped.path, [Pass(at("rows"))]);
    let log = description
        .steps
        .iter()
        .find(|step| step.kind == "Log")
        .expect("the log is a step");
    assert_eq!(log.path, [Pass(at("rows")), Pass(at(&looped.step_id))]);
    assert_eq!(
        description.to_json()["steps"][at("order") as usize]["path"],
        json!([at("rows")])
    );

    // A step also says which step it is directly inside, whether or not that step counts
    // anything: a step later in the program has a greater place in the table, and the steps
    // around a step have lesser ones.
    let parent = |id: &str| description.steps[at(id) as usize].parent;
    assert_eq!(parent("head"), None);
    assert_eq!(parent("a"), None);
    assert_eq!(parent("rows"), None);
    assert_eq!(parent("order"), Some(at("rows")));
    assert_eq!(looped.parent, Some(at("rows")));
    assert_eq!(log.parent, Some(at(&looped.step_id)));
    assert!(at("rows") < at("order") && at("order") < at(&looped.step_id));
    assert_eq!(
        description.to_json()["steps"][at("order") as usize]["parent"],
        json!(at("rows"))
    );
}

/// A `fail` is no step: a durable run records the steps around it and nothing of it.
#[test]
fn a_durable_run_records_nothing_of_a_fail() {
    let source = r#"
(ns orders.refuse
  (:require [store :as store]))

(def config {:name "Refuse"})

(defn run [data]
  (let [order (store/get-order {:id 1})
        soft  (try (fn [] (fail {:code "SOFT"})) (fn [e] (:code e)))]
    (if (:paid order) soft (fail {:code "UNPAID"}))))
"#;
    let compiled = compiled(source, durable_runtime_bytes());
    let mut host = Host::default();
    host.script("store/get-order", Answer::Value(json!({"paid": false})));
    let (ended, host) = run_once(&compiled, host, json!({}));
    assert!(matches!(ended, Ended::Error(_)), "{ended:?}");
    let keys: Vec<String> = host
        .store
        .keys()
        .map(|k| String::from_utf8(k.clone()).unwrap())
        .collect();
    assert_eq!(keys, ["order", "order_e0"]);
}

/// Each record is under the steps around it, each with its pass: a durability key.
#[test]
fn a_durable_run_keys_each_record_by_the_steps_around_it() {
    let compiled = compiled(NESTED, durable_runtime_bytes());
    let mut host = Host::default();
    for _ in 0..5 {
        host.script("store/get-order", Answer::Value(order()));
    }
    let (ended, host) = run_once(&compiled, host, json!({"ids": [7, 8]}));
    assert!(matches!(ended, Ended::Value(_)), "{ended:?}");
    let keys: Vec<String> = host
        .store
        .keys()
        .map(|k| String::from_utf8(k.clone()).unwrap())
        .collect();
    for key in &keys {
        runtara_durable_keys::parse(key).unwrap_or_else(|e| panic!("{key}: {e}"));
    }
    assert_eq!(
        keys,
        [
            // Each future is one step, named after its binding: its number is left out.
            "a",
            "a_e0",
            "b",
            "b_e0",
            "head",
            "head_e0",
            "rows",
            "rows~0.order",
            "rows~0.order_e0",
            "rows~0.while",
            "rows~0.while~0.log",
            "rows~0.while~0.log_e0",
            "rows~1.order",
            "rows~1.order_e0",
            "rows~1.while",
            "rows~1.while~0.log",
            "rows~1.while~0.log_e0",
        ]
    );
}

/// An embedder's form keeps the steps it makes under the call's: a child workflow's steps
/// under the step that runs it, and each attempt of a retried call on a pass of its own.
#[test]
fn a_form_s_steps_are_keyed_under_the_call_s() {
    let source = r#"
(ns case (:require [workflow.pricing :as pricing] [store :as store]))
(defn run [data]
  (let [priced (pricing/run {:id 1})
        fetched ^{:max-retries 2 :retry-delay-ms 50} (store/get-order {:id 2})]
    [(:price priced) (:total fetched)]))
"#;
    let child = r#"
(ns workflow.pricing (:require [store :as store]))
(defn run [data]
  (let [order (store/get-order {:id (:id data)})]
    {:price (* 2 (:total order))}))
"#;
    let effects = declarations(&["store/get-order"], &[]);
    let mut forms = TestForms::new(&effects);
    forms
        .children
        .insert("workflow.pricing".to_string(), child.to_string());
    let compiled = compile_with(source, &effects, &forms, durable_runtime_bytes()).unwrap();
    let mut host = Host::default();
    host.script("store/get-order", Answer::Value(json!({"total": 3})));
    host.script("store/get-order", Answer::Error(json!({"code": "BUSY"})));
    host.script("store/get-order", Answer::Value(json!({"total": 4})));
    let (ended, host) = run_once(&compiled, host, json!({}));
    assert_eq!(ended, Ended::Value(json!([6, 4])));
    let keys: Vec<String> = host
        .store
        .keys()
        .map(|k| String::from_utf8(k.clone()).unwrap())
        .collect();
    assert_eq!(
        keys,
        [
            "fetched",
            "fetched~0.fetched-attempt",
            // The failed attempt's call, and the delay its handler waited.
            "fetched~0.fetched-attempt_e0",
            "fetched~0.fetched-attempt_e1",
            "fetched~1.fetched-attempt",
            "fetched~1.fetched-attempt_e0",
            "priced",
            "priced.order",
            "priced.order_e0",
        ]
    );
}

#[test]
fn a_recorded_run_replays_without_calling_an_effect() {
    let compiled = compiled(SOURCE, durable_runtime_bytes());
    let mut host = Host::default();
    host.script("store/get-order", Answer::Value(order()));
    let (first, host) = run_once(&compiled, host, json!({"id": "o1"}));
    assert_eq!(first, Ended::Value(json!({"total": 13})));
    assert_eq!(host.calls.len(), 2);
    // Each effect's outcome and each step's.
    let keys: Vec<String> = host
        .store
        .keys()
        .map(|k| String::from_utf8(k.clone()).unwrap())
        .collect();
    assert_eq!(keys, ["log", "log_e0", "order", "order_e0"]);

    let gets = host.gets;
    let (again, host) = run_once(&compiled, host, json!({"id": "o1"}));
    assert_eq!(again, first);
    assert_eq!(host.calls.len(), 2, "an effect was called again on replay");
    assert_eq!(host.puts, 4, "something was recorded again on replay");
    // Each step was skipped on its own record: the effects inside were not looked up. The
    // run looked for a capture to resume from first, and found none: it never suspended.
    assert_eq!(host.gets - gets, 1 + 2);
}

#[test]
fn what_does_not_compile_says_why() {
    let effects = declarations(&[], &[]);
    let error = compile(SOURCE, &effects, runtime_bytes()).unwrap_err();
    match &error {
        CompileError::Lower(LowerError::Undeclared { effect, .. }) => {
            assert_eq!(effect.to_string(), "store/get-order");
        }
        other => panic!("{other}"),
    }
    assert!(error.to_string().contains("`store/get-order`"));

    // An option of a control form that is not the language's does not parse.
    let effects = declarations(&["store/get-order"], &[]);
    let batched = SOURCE.replace(
        "^{:timeout-ms 500} (store/get-order {:id (:id data)})",
        "^{:batch-size 2} (mapv (fn [x] (wf/delay x)) [1 2])",
    );
    let error = compile(&batched, &effects, runtime_bytes()).unwrap_err();
    assert!(matches!(error, CompileError::Parse(_)), "{error}");
    assert!(error.to_string().contains("`:batch-size`"), "{error}");

    // A function where no form takes it.
    let given = SOURCE.replace("{:timeout-ms 500}", "{:on-error (fn [e] 0)}");
    let error = compile(&given, &effects, runtime_bytes()).unwrap_err();
    assert!(matches!(error, CompileError::Lower(_)), "{error}");
    assert!(error.to_string().contains("function"), "{error}");

    // A program in the general kernel with a step whose id is no step ID.
    let misnamed = GExpr::Group {
        step: Some(Step {
            id: "Get/Order".to_string(),
            kind: "Get".to_string(),
            effect: None,
            name: None,
            id_from: IdFrom::Name,
            span: None,
        }),
        handler: None,
        body: Box::new(call("store/get-order", "id", GExpr::string("x"))),
    };
    let error = compile_kernel(&misnamed, "x", &effects, runtime_bytes()).unwrap_err();
    assert!(
        matches!(&error, CompileError::StepId(id) if id == "Get/Order"),
        "{error}"
    );

    // An `:id` that is no step ID, with the nearest one that is.
    let misnamed = SOURCE.replace("{:timeout-ms 500}", "{:id \"Get Order\"}");
    let error = compile(&misnamed, &effects, runtime_bytes()).unwrap_err();
    assert!(
        matches!(&error, CompileError::Lower(LowerError::StepId { nearest, .. }) if nearest == "get-order"),
        "{error}"
    );

    // A program in the general kernel that calls an effect nobody declared.
    let undeclared = call("store/unknown", "id", GExpr::string("x"));
    let error = compile_kernel(&undeclared, "x", &effects, runtime_bytes()).unwrap_err();
    assert!(matches!(error, CompileError::Undeclared(_)), "{error}");

    assert!(matches!(
        compile("(defn run [", &effects, runtime_bytes()),
        Err(CompileError::Parse(_))
    ));
    assert!(matches!(
        compile(SOURCE, &effects, b"not wasm"),
        Err(CompileError::Link(_))
    ));
}

#[test]
fn the_corpus_compiles_where_its_forms_have_a_lowering() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../runtara-lisp/tests/corpus");
    let effects = declarations(
        &[
            "crm/get-order",
            "warehouse/reserve",
            "http/http-request",
            "runtara.core/ai-agent",
            "workflow.child-sync-wf/run",
        ],
        &[],
    );
    let mut compiled = Vec::new();
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    paths.sort();
    for path in paths {
        let source = std::fs::read_to_string(&path).unwrap();
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        for runtime in [runtime_bytes(), durable_runtime_bytes()] {
            match compile(&source, &effects, runtime) {
                Ok(module) => {
                    wasmparser::Validator::new()
                        .validate_all(&module.module)
                        .unwrap_or_else(|e| panic!("{name}: not valid: {e}"));
                    compiled.push(name[..2].to_string());
                }
                Err(CompileError::Lower(_)) => {}
                Err(other) => panic!("{name}: {other}"),
            }
        }
    }
    assert_eq!(
        compiled,
        [
            "01", "01", "02", "02", "03", "03", "04", "04", "05", "05", "06", "06", "07", "07",
            "08", "08", "09", "09", "10", "10", "11", "11", "12", "12"
        ]
    );
}

/// A call of `effect` with one input, `key`.
fn call(effect: &str, key: &'static str, value: GExpr) -> GExpr {
    GExpr::Effect(EffectCall {
        effect: EffectName::parse(effect).unwrap(),
        input: Box::new(GExpr::map([(key, value)])),
        options: None,
        span: None,
    })
}

#[test]
fn a_named_group_records_its_outcome_after_its_handler() {
    // A step that fetches an order and, when that fails, sends a message with the error's
    // code: the message's id is the step's value.
    let handler = GExpr::Call {
        op: runtara_lisp::pure_expr::PureExprOp::Get,
        args: vec![
            call(
                "mail/send",
                "subject",
                GExpr::Call {
                    op: runtara_lisp::pure_expr::PureExprOp::Get,
                    args: vec![
                        GExpr::Local {
                            name: "e".to_string(),
                        },
                        GExpr::Kw {
                            name: "code".to_string(),
                        },
                    ],
                },
            ),
            GExpr::Kw {
                name: "id".to_string(),
            },
        ],
    };
    let body = GExpr::Group {
        step: Some(Step {
            id: "guarded".to_string(),
            kind: "Guarded".to_string(),
            effect: None,
            name: None,
            id_from: IdFrom::Name,
            span: None,
        }),
        handler: Some(Handler {
            error: "e".to_string(),
            body: Box::new(handler),
        }),
        body: Box::new(call("store/get-order", "id", GExpr::string("o1"))),
    };
    let effects = declarations(&["store/get-order", "mail/send"], &[]);
    let script = |host: &mut Host| {
        host.script("store/get-order", Answer::Error(json!({"code": "GONE"})));
        host.script("mail/send", Answer::Value(json!({"id": "m-1"})));
    };
    for runtime in [runtime_bytes(), durable_runtime_bytes()] {
        let compiled = compile_kernel(&body, "guarded", &effects, runtime).unwrap();
        wasmparser::Validator::new()
            .validate_all(&compiled.module)
            .unwrap();
        let mut host = Host::default();
        script(&mut host);
        let (ended, host) = run_once(&compiled, host, json!({}));
        assert_eq!(ended, Ended::Value(json!("m-1")));
        let called: Vec<&str> = host.calls.iter().map(|c| c.effect.as_str()).collect();
        assert_eq!(called, ["store/get-order", "mail/send"]);
        // Both effects belong to the step, the handler's too.
        assert_eq!(
            compiled
                .description
                .sites
                .iter()
                .map(|s| s.group)
                .collect::<Vec<_>>(),
            [Some(0), Some(0)]
        );
        if !compiled.description.has_plug {
            continue;
        }
        // The step's record is the handler's value, not the body's error: on replay the
        // step is skipped whole, and neither effect is looked up.
        assert_eq!(
            &host.store.get(b"guarded".as_slice()).unwrap()[..2],
            &[runtara_plug_durable::RECORD_VERSION, b'v']
        );
        let gets = host.gets;
        let (again, host) = run_once(&compiled, host, json!({}));
        assert_eq!(again, ended);
        assert_eq!(host.calls.len(), 2);
        // The capture looked for, then the step's record.
        assert_eq!(host.gets - gets, 1 + 1);
    }
}

#[test]
fn a_named_group_whose_handler_fails_records_that_error() {
    let body = GExpr::Group {
        step: Some(Step {
            id: "guarded".to_string(),
            kind: "Guarded".to_string(),
            effect: None,
            name: None,
            id_from: IdFrom::Name,
            span: None,
        }),
        handler: Some(Handler {
            error: "e".to_string(),
            body: Box::new(GExpr::Call {
                op: runtara_lisp::pure_expr::PureExprOp::Fail,
                args: vec![GExpr::map([("code", GExpr::string("GAVE_UP"))])],
            }),
        }),
        body: Box::new(call("store/get-order", "id", GExpr::string("o1"))),
    };
    let effects = declarations(&["store/get-order"], &[]);
    let compiled = compile_kernel(&body, "guarded", &effects, durable_runtime_bytes()).unwrap();
    let mut host = Host::default();
    host.script("store/get-order", Answer::Error(json!({"code": "GONE"})));
    let (ended, host) = run_once(&compiled, host, json!({}));
    assert_eq!(ended, Ended::Error(json!({"code": "GAVE_UP"})));
    assert_eq!(
        &host.store.get(b"guarded".as_slice()).unwrap()[..2],
        &[runtara_plug_durable::RECORD_VERSION, b'e']
    );
    let (again, host) = run_once(&compiled, host, json!({}));
    assert_eq!(again, ended);
    assert_eq!(host.calls.len(), 1);
}

#[test]
fn a_module_carries_the_embedders_text_to_its_runtime_module() {
    let effects = declarations(&["store/get-order"], &[]);
    let body = call("store/get-order", "id", GExpr::string("o1"));
    let runtime = durable_runtime_bytes();
    let plain = compile_kernel(&body, "carrying", &effects, runtime).unwrap();
    let carrying = compile_kernel_carrying(
        &body,
        "carrying",
        &effects,
        runtime,
        &[],
        Some("report-steps"),
    )
    .unwrap();

    // The tables the program hands its runtime module have the text, which is where
    // `runtara_lisp_rt::tables::carried` reads it; the description has it too.
    let in_tables = br#""carried":"report-steps""#;
    let has = |module: &[u8]| module.windows(in_tables.len()).any(|at| at == in_tables);
    assert!(has(&carrying.module));
    assert!(!has(&plain.module));
    assert_eq!(
        carrying.description.carried.as_deref(),
        Some("report-steps")
    );
    assert_eq!(carrying.description.to_json()["carried"], "report-steps");
    assert_eq!(plain.description.carried, None);
    assert!(plain.description.to_json().get("carried").is_none());
    // Two modules that carry different texts are different modules.
    assert_ne!(
        carrying.description.fingerprint,
        plain.description.fingerprint
    );

    // It changes nothing of what the program does.
    let mut host = Host::default();
    host.script("store/get-order", Answer::Value(json!({"id": "o1"})));
    let (ended, _) = run_once(&carrying, host, json!({}));
    assert_eq!(ended, Ended::Value(json!({"id": "o1"})));
}

const FUTURES: &str = r#"
(ns orders.both
  (:require [store :as store]
            [mail :as mail]))

(defn run [data]
  (let [order (future (let [o (store/get-order {:id 1})]
                        (:total (store/get-order {:id (:next o)}))))
        sent  (future (:id (mail/send {:to "a"})))]
    [@order @sent]))
"#;

#[test]
fn parallel_bodies_start_their_calls_before_any_is_waited_for() {
    let effects =
        runtara_test_host::declarations_that_start(&["store/get-order", "mail/send"], &[], true);
    let script = |host: &mut Host| {
        host.script("store/get-order", Answer::Value(json!({"next": 2})));
        host.script("store/get-order", Answer::Value(json!({"total": 9})));
        host.script("mail/send", Answer::Value(json!({"id": "m-1"})));
    };
    for runtime in [runtime_bytes(), durable_runtime_bytes()] {
        let compiled = compile(FUTURES, &effects, runtime).unwrap_or_else(|e| panic!("{e}"));
        wasmparser::Validator::new()
            .validate_all(&compiled.module)
            .unwrap();
        let mut host = Host::default();
        script(&mut host);
        let (ended, host) = run_once(&compiled, host, json!({}));
        assert_eq!(ended, Ended::Value(json!([9, "m-1"])), "{:?}", host.events);
        // The first wave starts each body's first call and waits for both; the second starts
        // the one call that is left. Nothing is called in its turn: every answer was taken.
        assert_eq!(
            host.events,
            [
                "start store/get-order",
                "start mail/send",
                "wait 2",
                "take store/get-order",
                "take mail/send",
                "start store/get-order",
                "wait 1",
                "take store/get-order",
            ]
        );
        assert_eq!(host.calls.len(), 3);
    }
}

#[test]
fn parallel_items_overlap_up_to_their_limit() {
    let source = r#"
(ns orders.many (:require [store :as store]))
(defn run [data]
  ^{:parallelism 2} (pmap (fn [id] (:total (store/get-order {:id id}))) (:ids data)))
"#;
    let effects = runtara_test_host::declarations_that_start(&["store/get-order"], &[], true);
    let compiled = compile(source, &effects, durable_runtime_bytes()).unwrap();
    let mut host = Host::default();
    for total in [10, 20, 30] {
        host.script("store/get-order", Answer::Value(json!({"total": total})));
    }
    let (ended, host) = run_once(&compiled, host, json!({"ids": [1, 2, 3]}));
    assert_eq!(ended, Ended::Value(json!([10, 20, 30])));
    // Two at a time: the third is started only once the first two were taken.
    assert_eq!(
        host.events,
        [
            "start store/get-order",
            "start store/get-order",
            "wait 2",
            "take store/get-order",
            "take store/get-order",
            "start store/get-order",
            "wait 1",
            "take store/get-order",
        ]
    );
    // The imports that wait and take are the compiler's own, and are in the description.
    let roles: Vec<(&str, &str)> = compiled
        .description
        .imports
        .iter()
        .filter(|i| i.effects.is_empty() && i.module != "durable")
        .map(|i| (i.module.as_str(), i.name.as_str()))
        .collect();
    assert_eq!(roles, [("runtara", "wait"), ("runtara", "take")]);

    // Replayed, nothing is started: every outcome is the plug's.
    let (again, host) = run_once(&compiled, host, json!({"ids": [1, 2, 3]}));
    assert_eq!(again, ended);
    assert_eq!(host.events.len(), 8);
}

/// What a workflow that calls no effect gives for `data`.
fn pure_result(source: &str, data: Value) -> Value {
    let compiled =
        compile(source, &declarations(&[], &[]), runtime_bytes()).unwrap_or_else(|e| panic!("{e}"));
    match run_once(&compiled, Host::default(), data).0 {
        Ended::Value(value) => value,
        other => panic!("the workflow ended with {other:?}"),
    }
}

#[test]
fn a_helper_is_inlined_without_capturing_the_caller_s_names() {
    // The argument `x` is the caller's, and the helper's own `x` does not take its place.
    assert_eq!(
        pure_result(
            r#"(ns t.hygiene)
               (defn- wrap [y]
                 (let [x "inner"]
                   {:inner x :outer y}))
               (defn run [data]
                 (let [x (:val data)]
                   (wrap x)))"#,
            json!({"val": "caller"}),
        ),
        json!({"inner": "inner", "outer": "caller"})
    );
    // A helper that calls a helper, twice.
    assert_eq!(
        pure_result(
            r#"(ns t)
               (defn- double-x [x] (* x 2))
               (defn- quad-x [x] (+ (double-x x) (double-x x)))
               (defn run [data] (quad-x (:n data)))"#,
            json!({"n": 7}),
        ),
        json!(28)
    );
    // `#(...)` and a local named as its parameter is written.
    assert_eq!(
        pure_result(
            r#"(ns t)
               (defn run [data]
                 (let [p1 (:target data)]
                   (filter #(= (:id %) p1) (:items data))))"#,
            json!({"target": "b", "items": [{"id": "a"}, {"id": "b"}]}),
        ),
        json!([{"id": "b"}])
    );
}

#[test]
fn a_helper_s_parameter_destructures_as_a_let_does() {
    assert_eq!(
        pure_result(
            r#"(ns t)
               (defn- total [{:keys [qty price] :as line} rate]
                 (* qty price rate (count line)))
               (defn- swap [[a b & more]]
                 [b a (count more)])
               (defn- pick [{:keys [n] :or {n 7}} _]
                 n)
               (defn run [data]
                 {:total (total (:line data) 2)
                  :swap (swap [1 2 3 4])
                  :mapped (mapv swap [[1 2] [3 4 5]])
                  :pick [(pick {} 0) (pick {:n 1} 0)]})"#,
            json!({"line": {"qty": 3, "price": 5}}),
        ),
        json!({"total": 60, "swap": [2, 1, 2], "mapped": [[2, 1, 0], [4, 3, 1]], "pick": [7, 1]})
    );
}

#[test]
fn per_group_site_ordinals_stay_stable_when_an_earlier_step_is_inserted() {
    let v1 = r#"
(ns orders.edit
  (:require [store :as store]
            [mail :as mail]))
(defn run [data]
  (let [order (store/get-order {:id (:id data)})
        sent  (mail/send {:to (:email order)})]
    sent))
"#;
    let v2 = r#"
(ns orders.edit
  (:require [runtara.core :as wf]
            [store :as store]
            [mail :as mail]))
(defn run [data]
  (let [_     (wf/log :info "added before")
        order (store/get-order {:id (:id data)})
        sent  (mail/send {:to (:email order)})]
    sent))
"#;
    let effects = declarations(&["store/get-order", "mail/send"], &[]);
    let c1 = compile(v1, &effects, durable_runtime_bytes()).unwrap();
    let c2 = compile(v2, &effects, durable_runtime_bytes()).unwrap();

    // Every single-effect step keeps ordinal 0 even after a new step is inserted before it.
    for site in &c1.description.sites {
        assert_eq!(site.ordinal, 0);
    }
    for site in &c2.description.sites {
        assert_eq!(site.ordinal, 0);
    }

    // Run v1, then replay v2 against the same store: `order` and `sent` replay without calling
    // `store/get-order` or `mail/send`, while the new `wf/log` runs once.
    let mut host = Host::default();
    host.script(
        "store/get-order",
        Answer::Value(json!({"email": "a@example.test"})),
    );
    host.script("mail/send", Answer::Value(json!({"id": "m-1"})));
    let (ended1, host) = run_once(&c1, host, json!({"id": "o1"}));
    assert_eq!(ended1, Ended::Value(json!({"id": "m-1"})));
    assert_eq!(host.calls.len(), 2);

    let (ended2, host) = run_once(&c2, host, json!({"id": "o1"}));
    assert_eq!(ended2, Ended::Value(json!({"id": "m-1"})));
    let new_calls: Vec<&str> = host.calls[2..].iter().map(|c| c.effect.as_str()).collect();
    assert_eq!(new_calls, ["runtara.core/log"]);
}

#[test]
fn parallel_inside_a_loop_keys_by_step_id_and_replays_across_reordering() {
    let v1 = r#"
(ns orders.par-loop
  (:require [store :as store]
            [mail :as mail]))
(defn run [data]
  (let [rows (mapv (fn [id]
                     (let [a (future (store/get-order {:id id}))
                           b (future (mail/send {:to "a"}))]
                       [@a @b]))
                   (:ids data))]
    rows))
"#;
    let v2 = r#"
(ns orders.par-loop
  (:require [store :as store]
            [mail :as mail]))
(defn run [data]
  (let [rows (mapv (fn [id]
                     (let [b (future (mail/send {:to "a"}))
                           a (future (store/get-order {:id id}))]
                       [@a @b]))
                   (:ids data))]
    rows))
"#;
    let effects = declarations(&["store/get-order", "mail/send"], &[]);
    let c1 = compile(v1, &effects, durable_runtime_bytes()).unwrap();
    let c2 = compile(v2, &effects, durable_runtime_bytes()).unwrap();

    let mut host = Host::default();
    host.script("store/get-order", Answer::Value(json!({"id": 1})));
    host.script("mail/send", Answer::Value(json!({"sent": 1})));
    let (ended1, host) = run_once(&c1, host, json!({"ids": [1]}));
    assert_eq!(ended1, Ended::Value(json!([[{"id": 1}, {"sent": 1}]])));

    let keys: Vec<String> = host
        .store
        .keys()
        .map(|k| String::from_utf8(k.clone()).unwrap())
        .collect();
    // Parallel branches inside `rows` carry no branch-index pass (`rows~0.a`, not `rows~0~0.a`).
    assert_eq!(
        keys,
        ["rows", "rows~0.a", "rows~0.a_e0", "rows~0.b", "rows~0.b_e0",]
    );

    // Reordering the parallel branches in v2 replays cleanly without making any new calls.
    let (ended2, host) = run_once(&c2, host, json!({"ids": [1]}));
    assert_eq!(ended2, ended1);
    assert_eq!(host.calls.len(), 2);
}

#[test]
fn duplicate_sibling_step_ids_in_parallel_are_rejected() {
    let effects = declarations(&["store/get-order"], &[]);
    let step = |id: &str| {
        Some(Step {
            id: id.to_string(),
            kind: "store/get-order".to_string(),
            effect: Some("store/get-order".to_string()),
            name: None,
            id_from: IdFrom::Name,
            span: None,
        })
    };

    // Two parallel bodies that are steps of one ID directly inside one group are refused:
    // the tables would give them one key.
    let dup = GExpr::Parallel {
        bodies: vec![
            runtara_lisp_forms::ParallelBody {
                name: "b1".to_string(),
                body: GExpr::Group {
                    step: step("same"),
                    handler: None,
                    body: Box::new(call("store/get-order", "id", GExpr::string("1"))),
                },
                defer_error: false,
            },
            runtara_lisp_forms::ParallelBody {
                name: "b2".to_string(),
                body: GExpr::Group {
                    step: step("same"),
                    handler: None,
                    body: Box::new(call("store/get-order", "id", GExpr::string("2"))),
                },
                defer_error: false,
            },
        ],
    };
    let err = compile_kernel(&dup, "dup", &effects, durable_runtime_bytes()).unwrap_err();
    assert!(
        matches!(&err, CompileError::Tables(why) if why.contains("rule")),
        "{err}"
    );

    // Same inner step ID nested under distinct parent steps in each branch is allowed because
    // the parent step ID disambiguates the keys (`left.inner` vs `right.inner`).
    let scoped = GExpr::Parallel {
        bodies: vec![
            runtara_lisp_forms::ParallelBody {
                name: "b1".to_string(),
                body: GExpr::Group {
                    step: step("left"),
                    handler: None,
                    body: Box::new(GExpr::Group {
                        step: step("inner"),
                        handler: None,
                        body: Box::new(call("store/get-order", "id", GExpr::string("1"))),
                    }),
                },
                defer_error: false,
            },
            runtara_lisp_forms::ParallelBody {
                name: "b2".to_string(),
                body: GExpr::Group {
                    step: step("right"),
                    handler: None,
                    body: Box::new(GExpr::Group {
                        step: step("inner"),
                        handler: None,
                        body: Box::new(call("store/get-order", "id", GExpr::string("2"))),
                    }),
                },
                defer_error: false,
            },
        ],
    };
    assert!(compile_kernel(&scoped, "scoped", &effects, durable_runtime_bytes()).is_ok());
}

#[test]
fn description_carries_step_effect_liveness_and_caught_flags() {
    let source = r#"
(ns orders.liveness
  (:require [runtara.core :as wf]
            [store :as store]
            [mail :as mail]))

(defn run [data]
  (let [_       ^{:id "log-wild"} (wf/log :info "discarded")
        unused  ^{:id "unused-let"} (store/get-order {:id 1})
        deadref ^{:id "dead-pure-ref"} (store/get-order {:id 2})
        _pure   (+ (:total deadref) 1)
        {:keys [id]} ^{:id "destructured"} (store/get-order {:id 3})
        caught  (try
                  (fn [] ^{:id "inside-try"} (mail/send {:to "a"}))
                  (fn [e] ^{:id "in-handler"} (wf/log :warn (:code e))))
        rows    (mapv (fn [x] ^{:id "loop-tail"} (store/get-order {:id x})) [id])]
    {:caught caught :rows rows}))
"#;
    let effects = declarations(&["store/get-order", "mail/send"], &[]);
    let desc = compiled_with(source, &effects, durable_runtime_bytes()).description;
    let step = |id: &str| {
        desc.steps
            .iter()
            .find(|s| s.step_id == id)
            .unwrap_or_else(|| panic!("no step `{id}` in {:?}", desc.steps))
    };

    assert_eq!(step("log-wild").effect.as_deref(), Some("runtara.core/log"));
    assert!(!step("log-wild").result_used);
    assert!(!step("log-wild").caught);

    assert_eq!(
        step("unused-let").effect.as_deref(),
        Some("store/get-order")
    );
    assert!(!step("unused-let").result_used);
    assert!(!step("unused-let").caught);

    // Conservative liveness: referenced by a pure binding whose result is discarded -> true.
    assert!(step("dead-pure-ref").result_used);
    assert!(step("destructured").result_used);

    assert_eq!(step("inside-try").effect.as_deref(), Some("mail/send"));
    assert!(step("inside-try").result_used);
    assert!(step("inside-try").caught);

    // Handler body is outside the try's own catch scope.
    assert!(!step("in-handler").caught);
    assert!(step("in-handler").result_used);

    // Structural container step has `effect: None`; its tail-position body step has `result_used`.
    assert_eq!(step("rows").effect, None);
    assert!(step("rows").result_used);
    assert!(step("loop-tail").result_used);
}

fn compiled_with(
    source: &str,
    effects: &runtara_lisp::EffectDeclarations,
    runtime: &[u8],
) -> Compiled {
    let compiled = compile(source, effects, runtime).unwrap_or_else(|e| panic!("{e}"));
    wasmparser::Validator::new()
        .validate_all(&compiled.module)
        .unwrap_or_else(|e| panic!("the compiled module is not valid: {e}"));
    compiled
}

#[test]
fn a_skipped_record_yields_nil_without_calling_the_effect() {
    let source = r#"
(ns orders.skip
  (:require [store :as store]
            [mail :as mail]))
(defn run [data]
  (let [skipped (mail/send {:to "a"})
        order   (store/get-order {:id 1})]
    {:skipped skipped :total (:total order)}))
"#;
    let effects = declarations(&["store/get-order", "mail/send"], &[]);
    let c = compiled_with(source, &effects, durable_runtime_bytes());
    let mut host = Host::default();
    let skipped_bytes = runtara_plug_durable::encode_skipped("mail/send");
    host.store
        .insert(b"skipped".to_vec(), skipped_bytes.clone());
    host.script("store/get-order", Answer::Value(json!({"total": 42})));

    let (ended, host) = run_once(&c, host, json!({}));
    assert_eq!(ended, Ended::Value(json!({"skipped": null, "total": 42})));
    // `mail/send` was never called, and the skipped record was left intact (not overwritten).
    let called: Vec<&str> = host.calls.iter().map(|c| c.effect.as_str()).collect();
    assert_eq!(called, ["store/get-order"]);
    assert_eq!(host.store.get(b"skipped".as_slice()), Some(&skipped_bytes));
}

#[test]
fn incompatible_and_mismatched_records_abort_past_try_and_halt_parallel_waves() {
    let guarded_source = r#"
(ns orders.abort
  (:require [store :as store]))
(defn run [data]
  (try
    (fn []
      (let [order (store/get-order {:id 1})]
        (:total order)))
    (fn [e] "caught")))
"#;
    let effects = declarations(&["store/get-order", "mail/send"], &[]);
    let c = compiled_with(guarded_source, &effects, durable_runtime_bytes());

    // 1. Legacy v0 / corrupt record aborts with RECORD_FORMAT_INCOMPATIBLE and bypasses `try`.
    for bad in [b"".to_vec(), b"v{\"total\":1}".to_vec()] {
        let mut host = Host::default();
        host.store.insert(b"order".to_vec(), bad);
        let (ended, host) = run_once(&c, host, json!({}));
        match ended {
            Ended::Aborted(val) => {
                assert_eq!(val["code"], "RECORD_FORMAT_INCOMPATIBLE", "{val}");
            }
            other => panic!("expected Aborted, got {other:?}"),
        }
        assert!(host.calls.is_empty());
    }

    // 2. Provenance mismatch aborts with RECORD_PROVENANCE_MISMATCH and bypasses `try`.
    let mut host = Host::default();
    let wrong_meta = runtara_plug_durable::encode_value("mail/send", br#"{"total":1}"#);
    host.store.insert(b"order".to_vec(), wrong_meta);
    let (ended, host) = run_once(&c, host, json!({}));
    match ended {
        Ended::Aborted(val) => {
            assert_eq!(val["code"], "RECORD_PROVENANCE_MISMATCH", "{val}");
        }
        other => panic!("expected Aborted, got {other:?}"),
    }
    assert!(host.calls.is_empty());

    // 3. Abort inside a parallel wave halts immediately without calling sibling effects.
    let par_source = r#"
(ns orders.par-abort
  (:require [store :as store]
            [mail :as mail]))
(defn run [data]
  (let [a (future (store/get-order {:id 1}))
        b (future (mail/send {:to "x"}))]
    [@a @b]))
"#;
    let par_effects =
        runtara_test_host::declarations_that_start(&["store/get-order", "mail/send"], &[], true);
    let par_c = compiled_with(par_source, &par_effects, durable_runtime_bytes());
    let mut host = Host::default();
    host.store.insert(b"a".to_vec(), b"v{\"id\":1}".to_vec());
    host.script("mail/send", Answer::Value(json!({"id": "m-1"})));
    let (ended, host) = run_once(&par_c, host, json!({}));
    match ended {
        Ended::Aborted(val) => {
            assert_eq!(val["code"], "RECORD_FORMAT_INCOMPATIBLE", "{val}");
        }
        other => panic!("expected Aborted, got {other:?}"),
    }
    assert!(
        host.events.is_empty(),
        "sibling effect must not start after abort: {:?}",
        host.events
    );
}

#[test]
fn recorded_effect_replays_before_required_input_check() {
    let source = r#"
(ns orders.required-replay
  (:require [store :as store]))
(defn run [data]
  (let [order (store/get-order {:id (:id data)})]
    (:total order)))
"#;
    let effects = declarations(&["store/get-order"], &[("store/get-order", "id")]);
    let c = compiled_with(source, &effects, durable_runtime_bytes());

    // Without a recorded effect, missing/nil required input fails before calling the import.
    let (ended, host) = run_once(&c, Host::default(), json!({}));
    match ended {
        Ended::Error(val) => assert_eq!(val["code"], "STEP_REQUIRED_INPUT_NULL", "{val}"),
        other => panic!("expected required-input error, got {other:?}"),
    }
    assert!(host.calls.is_empty());

    // With the in-progress effect record `order_e0` already in the store (no group record `order`),
    // replay uses the recorded outcome before `required::check` runs.
    let mut host = Host::default();
    let rec = runtara_plug_durable::encode_value("store/get-order", br#"{"~m":[["total",99]]}"#);
    host.store.insert(b"order_e0".to_vec(), rec);
    let (ended, host) = run_once(&c, host, json!({}));
    assert_eq!(ended, Ended::Value(json!(99)));
    assert!(host.calls.is_empty());

    // A record holds the exact encoding, an effect's as a step's: one in the import's plain
    // JSON does not read, and the run stops.
    let mut host = Host::default();
    let rec = runtara_plug_durable::encode_value("store/get-order", br#"{"total":99}"#);
    host.store.insert(b"order_e0".to_vec(), rec);
    let (ended, _) = run_once(&c, host, json!({}));
    match ended {
        Ended::Aborted(val) => assert_eq!(val["code"], "RECORD_FORMAT_INCOMPATIBLE", "{val}"),
        other => panic!("expected an abort, got {other:?}"),
    }

    // What an import answers is recorded in the exact encoding.
    let mut host = Host::default();
    host.script("store/get-order", Answer::Value(json!({"total": 7})));
    let (ended, host) = run_once(&c, host, json!({"id": 1}));
    assert_eq!(ended, Ended::Value(json!(7)));
    let record = host.store.get(b"order_e0".as_slice()).unwrap();
    let view = runtara_plug_durable::decode_record(record).unwrap();
    assert_eq!(view.payload, br#"{"~m":[["total",7]]}"#);
}

#[test]
fn compile_with_runtime_matches_compile_and_pure_workflows_omit_tables_setup() {
    use runtara_compiler::link::Runtime;
    use runtara_compiler::workflow::compile_with_runtime;
    use runtara_lisp_forms::NoForms;

    let source = r#"
(ns pure.omit-tables)
(defn run [data]
  (let [unused (+ 10 20)
        {:keys [a b]} data]
    (+ a (if false 999 1))))
"#;
    let effects = declarations(&[], &[]);
    let bytes = runtime_bytes();
    let parsed = Runtime::parse(bytes).unwrap();
    let direct = compile(source, &effects, bytes).unwrap();
    let reused = compile_with_runtime(source, &effects, &NoForms, &parsed, &[]).unwrap();
    assert_eq!(direct.module, reused.module);
    assert_eq!(direct.description, reused.description);
    assert!(direct.description.steps.is_empty());
    assert!(direct.description.sites.is_empty());
    let (ended, _) = run_once(&direct, Host::default(), json!({"a": 41, "b": 0}));
    assert_eq!(ended, Ended::Value(json!(42)));
}

#[test]
fn parallel_without_startable_effects_omits_waves_and_wait_imports() {
    let source = r#"
(ns orders.no-start-parallel
  (:require [kv :as kv]))
(defn run [data]
  (let [a (future (kv/get {:k "a"}))
        b (future (kv/get {:k "b"}))]
    [@a @b]))
"#;
    // Declare one startable effect (`net/fetch`) and one non-startable effect (`kv/get`).
    let mut effects = runtara_test_host::declarations_that_start(&["net/fetch"], &[], true);
    let kv_decl = declarations(&["kv/get"], &[])
        .get("kv", "get")
        .unwrap()
        .clone();
    effects.declare(kv_decl).unwrap();
    let compiled = compiled_with(source, &effects, durable_runtime_bytes());

    // Because this `parallel` calls no startable effect, `runtara.wait` and `runtara.take`
    // must not be imported.
    assert!(
        !compiled
            .description
            .imports
            .iter()
            .any(|i| i.module == "runtara" && (i.name == "wait" || i.name == "take")),
        "unexpected wait/take imports: {:?}",
        compiled.description.imports
    );

    let mut host = Host::default();
    host.script("kv/get", Answer::Value(json!(1)));
    host.script("kv/get", Answer::Value(json!(2)));
    let (ended, host) = run_once(&compiled, host, json!({}));
    assert_eq!(ended, Ended::Value(json!([1, 2])));
    let (replayed, _) = run_once(&compiled, host, json!({}));
    assert_eq!(replayed, ended);
}

#[test]
fn ir_dce_preserves_durable_steps_and_sites_in_constant_false_branch() {
    let source = r#"
(ns orders.keep-durable-branch
  (:require [store :as store]))
(defn run [data]
  (if false
    (let [order (store/get-order {:id 1})]
      order)
    :ok))
"#;
    let effects = declarations(&["store/get-order"], &[]);
    let compiled = compiled_with(source, &effects, durable_runtime_bytes());
    assert_eq!(compiled.description.steps.len(), 1);
    assert_eq!(compiled.description.steps[0].step_id, "order");
    assert_eq!(compiled.description.sites.len(), 1);
    assert_eq!(compiled.description.sites[0].effect, "store/get-order");
    let (ended, host) = run_once(&compiled, Host::default(), json!({}));
    assert_eq!(ended, Ended::Value(json!("ok")));
    assert!(host.calls.is_empty());
}

/// Programs whose durability keys could collide are refused, whoever made them: here an
/// embedder's forms, building the general kernel directly.
#[test]
fn shapes_keys_cannot_follow_are_refused() {
    let effects = declarations(&["store/get-order"], &[]);
    let refused = |body: &GExpr, what: &str| {
        let err = compile_kernel(body, "shape", &effects, durable_runtime_bytes()).unwrap_err();
        assert!(
            matches!(&err, CompileError::Tree(w) if w.contains(what)),
            "{err}"
        );
    };
    let effect = || call("store/get-order", "id", GExpr::string("1"));

    // A loop with no step around it: its passes would share one key.
    let bare_loop = GExpr::Loop {
        bindings: Vec::new(),
        body: Box::new(effect()),
        track_path: true,
    };
    refused(&bare_loop, "no step around it");

    // An effect in a pure loop: its passes have no place in a key at all.
    let pure_with_effect = GExpr::Loop {
        bindings: Vec::new(),
        body: Box::new(effect()),
        track_path: false,
    };
    refused(&pure_with_effect, "pure loop");

    // A deadline in a pure loop reads the clock effect with no path entry.
    let pure_with_deadline = GExpr::Loop {
        bindings: Vec::new(),
        body: Box::new(GExpr::Deadline {
            millis: Box::new(GExpr::Lit { value: json!(100) }),
            body: Box::new(GExpr::Lit { value: json!(1) }),
        }),
        track_path: false,
    };
    refused(&pure_with_deadline, "pure loop");

    // A parallel body that is no step: its number is left out of the key, so nothing would
    // tell the bodies apart.
    let unnamed_bodies = GExpr::Parallel {
        bodies: vec![
            runtara_lisp_forms::ParallelBody {
                name: "a".to_string(),
                body: effect(),
                defer_error: false,
            },
            runtara_lisp_forms::ParallelBody {
                name: "b".to_string(),
                body: effect(),
                defer_error: false,
            },
        ],
    };
    refused(&unnamed_bodies, "parallel body");
}

#[test]
fn corrupt_payload_inside_valid_v1_envelope_aborts_past_try() {
    let guarded_source = r#"
(ns orders.corrupt-payload
  (:require [store :as store]))
(defn run [data]
  (try
    (fn []
      (let [order (store/get-order {:id 1})]
        (:total order)))
    (fn [e] "caught")))
"#;
    let effects = declarations(&["store/get-order"], &[]);
    let c = compiled_with(guarded_source, &effects, durable_runtime_bytes());

    // Valid envelope + matching provenance, but corrupt payload on group value,
    // group error, and site value must all fail closed with Abort (bypassing `try`).
    let bad_records = [
        (
            b"order".to_vec(),
            runtara_plug_durable::encode_value("store/get-order", b"{truncated"),
        ),
        (
            b"order".to_vec(),
            runtara_plug_durable::encode_error("store/get-order", b"{truncated"),
        ),
        (
            b"order_e0".to_vec(),
            runtara_plug_durable::encode_value("store/get-order", b"{truncated"),
        ),
    ];
    for (key, record) in bad_records {
        let mut host = Host::default();
        host.store.insert(key.clone(), record);
        let (ended, host) = run_once(&c, host, json!({}));
        match ended {
            Ended::Aborted(val) => {
                assert_eq!(
                    val["code"],
                    "RECORD_FORMAT_INCOMPATIBLE",
                    "key={}: {val}",
                    String::from_utf8_lossy(&key)
                );
            }
            other => panic!(
                "expected Aborted for corrupt payload at {}, got {other:?}",
                String::from_utf8_lossy(&key)
            ),
        }
        assert!(host.calls.is_empty());
    }
}

#[test]
fn parallel_wave_probes_all_branches_before_starting_effects() {
    let par_source = r#"
(ns orders.par-probe
  (:require [store :as store]
            [mail :as mail]))
(defn run [data]
  (let [a (future (store/get-order {:id 1}))
        b (future (mail/send {:to "x"}))]
    [@a @b]))
"#;
    let par_effects =
        runtara_test_host::declarations_that_start(&["store/get-order", "mail/send"], &[], true);
    let par_c = compiled_with(par_source, &par_effects, durable_runtime_bytes());

    // Branch `a` is unrecorded & startable; branch `b` has a corrupt or mismatched record.
    // Probing must detect `b`'s abort BEFORE starting `a`.
    let cases = [
        (
            b"b".to_vec(),
            b"v{\"id\":1}".to_vec(),
            "RECORD_FORMAT_INCOMPATIBLE",
        ),
        (
            b"b".to_vec(),
            runtara_plug_durable::encode_value("store/get-order", br#"{"id":1}"#),
            "RECORD_PROVENANCE_MISMATCH",
        ),
        (
            b"b".to_vec(),
            runtara_plug_durable::encode_value("mail/send", b"{bad-json"),
            "RECORD_FORMAT_INCOMPATIBLE",
        ),
        (
            b"b_e0".to_vec(),
            runtara_plug_durable::encode_value("mail/send", b"{bad-json"),
            "RECORD_FORMAT_INCOMPATIBLE",
        ),
    ];
    for (key, record, expected_code) in cases {
        let mut host = Host::default();
        host.store.insert(key, record);
        host.script("store/get-order", Answer::Value(json!({"id": 1})));
        let (ended, host) = run_once(&par_c, host, json!({}));
        match ended {
            Ended::Aborted(val) => {
                assert_eq!(val["code"], expected_code, "{val}");
            }
            other => panic!("expected Aborted({expected_code}), got {other:?}"),
        }
        assert!(
            host.events.is_empty(),
            "branch `a` must not start before branch `b` is probed: {:?}",
            host.events
        );
    }

    // Multi-wave case: wave 1 completes cleanly on both branches; in wave 2, `a`'s 2nd step
    // is unrecorded & startable while `b`'s 2nd step has a corrupt record. `a`'s 2nd effect
    // must NOT be started.
    let two_wave_source = r#"
(ns orders.par-two-wave-probe
  (:require [store :as store]
            [mail :as mail]))
(defn run [data]
  (let [a (future (let [a1 (store/get-order {:id 1})]
                    ^{:id "a2"} (store/get-order {:id (:next a1)})))
        b (future (let [b1 (mail/send {:to "first"})]
                    ^{:id "b2"} (mail/send {:to (:id b1)})))]
    [@a @b]))
"#;
    let two_wave_c = compiled_with(two_wave_source, &par_effects, durable_runtime_bytes());
    let mut host = Host::default();
    host.store.insert(
        b"b.b2".to_vec(),
        runtara_plug_durable::encode_value("store/get-order", br#"{"wrong":true}"#),
    );
    host.script("store/get-order", Answer::Value(json!({"next": 2})));
    host.script("mail/send", Answer::Value(json!({"id": "m1"})));
    host.script("store/get-order", Answer::Value(json!({"id": 2})));
    let (ended, host) = run_once(&two_wave_c, host, json!({}));
    match ended {
        Ended::Aborted(val) => {
            assert_eq!(val["code"], "RECORD_PROVENANCE_MISMATCH", "{val}");
        }
        other => panic!("expected Aborted on wave 2, got {other:?}"),
    }
    let starts: Vec<&str> = host
        .events
        .iter()
        .filter(|e| e.starts_with("start "))
        .map(String::as_str)
        .collect();
    // Only wave 1 (`a1` and `b1`) started; `a2` was NEVER started!
    assert_eq!(starts, ["start store/get-order", "start mail/send"]);
}

#[test]
fn multi_step_future_branch_names_step_without_clashing_with_tail() {
    let bare_tail = r#"
(ns orders.multi-future
  (:require [store :as store]
            [mail :as mail]))
(defn run [data]
  (let [a (future (let [x (store/get-order {:id 1})]
                    (mail/send {:to (:email x)})))]
    @a))
"#;
    let wrapped_tail = r#"
(ns orders.multi-future
  (:require [store :as store]
            [mail :as mail]))
(defn run [data]
  (let [a (future (let [x (store/get-order {:id 1})]
                    (:id (mail/send {:to (:email x)}))))]
    @a))
"#;
    let effects = declarations(&["store/get-order", "mail/send"], &[]);
    let c1 = compiled_with(bare_tail, &effects, durable_runtime_bytes());
    let c2 = compiled_with(wrapped_tail, &effects, durable_runtime_bytes());

    fn step_ids_of(c: &Compiled) -> Vec<&str> {
        let mut ids: Vec<&str> = c
            .description
            .steps
            .iter()
            .map(|s| s.step_id.as_str())
            .collect();
        ids.sort_unstable();
        ids
    }
    assert_eq!(step_ids_of(&c1), ["a", "send", "x"]);
    assert_eq!(step_ids_of(&c2), ["a", "send", "x"]);

    let mut host = Host::default();
    host.script(
        "store/get-order",
        Answer::Value(json!({"email": "u@example.test"})),
    );
    host.script("mail/send", Answer::Value(json!({"id": "m-7"})));
    let (ended, host) = run_once(&c1, host, json!({}));
    assert_eq!(ended, Ended::Value(json!({"id": "m-7"})));
    let keys: Vec<String> = host
        .store
        .keys()
        .map(|k| String::from_utf8(k.clone()).unwrap())
        .collect();
    assert_eq!(keys, ["a", "a.send", "a.send_e0", "a.x", "a.x_e0"]);
}

#[test]
fn nested_vector_pattern_default_reads_earlier_element() {
    let src = r#"
(ns pure.vec-default)
(defn run [data]
  (let [a 99
        [a {:keys [b] :or {b a}}] [(:val data) {}]]
    b))
"#;
    assert_eq!(pure_result(src, json!({"val": 42})), json!(42));
}

#[test]
fn multiple_futures_groups_with_alongside_bindings_do_not_clash_or_steal_ids() {
    let v1 = r#"
(ns orders.two-futures-main
  (:require [store :as store]
            [mail :as mail]))
(defn run [data]
  (let [a (future (store/get-order {:id 1}))
        x (mail/send {:to "a"})
        r1 [(:id @a) (:id x)]
        b (future (store/get-order {:id 2}))
        y (mail/send {:to "b"})
        z (store/get-order {:id (:id @b)})]
    [r1 (:id y) (:id z)]))
"#;
    // Deleting the first futures group (`a` + `x`) must leave the second group's keys and `z`
    // intact so v2 replays them without calling any effect again.
    let v2 = r#"
(ns orders.two-futures-main
  (:require [store :as store]
            [mail :as mail]))
(defn run [data]
  (let [b (future (store/get-order {:id 2}))
        y (mail/send {:to "b"})
        z (store/get-order {:id (:id @b)})]
    [(:id y) (:id z)]))
"#;
    let effects = declarations(&["store/get-order", "mail/send"], &[]);
    let c1 = compiled_with(v1, &effects, durable_runtime_bytes());
    let c2 = compiled_with(v2, &effects, durable_runtime_bytes());

    let step_ids_of = |c: &Compiled| -> Vec<String> {
        let mut ids: Vec<String> = c
            .description
            .steps
            .iter()
            .map(|s| s.step_id.clone())
            .collect();
        ids.sort();
        ids
    };
    assert_eq!(
        step_ids_of(&c1),
        ["a", "b", "main-x", "main-y", "x", "y", "z"]
    );
    assert_eq!(step_ids_of(&c2), ["b", "main-y", "y", "z"]);

    let mut host = Host::default();
    host.script("store/get-order", Answer::Value(json!({"id": "o1"})));
    host.script("mail/send", Answer::Value(json!({"id": "m1"})));
    host.script("store/get-order", Answer::Value(json!({"id": "o2"})));
    host.script("mail/send", Answer::Value(json!({"id": "m2"})));
    host.script("store/get-order", Answer::Value(json!({"id": "o3"})));
    let (ended1, host) = run_once(&c1, host, json!({}));
    assert_eq!(ended1, Ended::Value(json!([["o1", "m1"], "m2", "o3"])));
    assert_eq!(host.calls.len(), 5);

    let keys: Vec<String> = host
        .store
        .keys()
        .map(|k| String::from_utf8(k.clone()).unwrap())
        .collect();
    assert_eq!(
        keys,
        [
            "a",
            "a_e0",
            "b",
            "b_e0",
            "main-x",
            "main-x.x",
            "main-x.x_e0",
            "main-y",
            "main-y.y",
            "main-y.y_e0",
            "z",
            "z_e0",
        ]
    );

    // Replaying v2 over v1's store makes zero calls and produces the exact expected value.
    let (ended2, host) = run_once(&c2, host, json!({}));
    assert_eq!(ended2, Ended::Value(json!(["m2", "o3"])));
    assert_eq!(host.calls.len(), 5);
}

#[test]
fn recorded_group_error_preserves_exact_lisp_types_across_replay() {
    let source = r#"
(ns orders.exact-group-error
  (:require [runtara.core :as wf]
            [runtara.math :as math]
            [store :as store]))
(defn run [data]
  (let [caught (try
                 (fn []
                   (mapv (fn [x]
                           (let [_ (store/get-order {:id x})]
                             (fail {:small-big 5N
                                    :huge-big 100000000000000000000N
                                    :large-dbl (math/pow 10 20)
                                    :s #{1 2 3}
                                    :m (assoc {} 1 "one" 2 "two")})))
                         [1]))
                 (fn [e]
                   [(pr-str (:small-big e))
                    (str (:huge-big e))
                    (= (:large-dbl e) 1e20)
                    (set? (:s e))
                    (get (:m e) 2)]))
        _ (wf/delay 10)]
    caught))
"#;
    let effects = declarations(&["store/get-order"], &[]);
    let c = compiled_with(source, &effects, durable_runtime_bytes());

    let mut host = Host::default();
    host.script("store/get-order", Answer::Value(json!({"ok": true})));
    host.script("runtara.core/delay", Answer::NotYet(json!({"timer": 10})));
    host.script("runtara.core/delay", Answer::Value(json!(null)));

    // Run 1: `split` group fails with rich Lisp error, `try` catches it, then `wf/delay` suspends.
    let (ended1, host) = run_once(&c, host, json!({}));
    assert_eq!(ended1, Ended::Suspended(json!([{"timer": 10}])));
    assert_eq!(host.calls.len(), 1);
    assert_eq!(host.not_yet, 1);

    // Run 2: replays the recorded `split` group error (in exact encoding!) and finishes after delay.
    let expected = json!(["5N", "100000000000000000000", true, true, "two"]);
    let (ended2, host) = run_once(&c, host, json!({}));
    assert_eq!(ended2, Ended::Value(expected.clone()));
    // `store/get-order` was NOT called again (group `split` replayed from its error record).
    let store_calls = host
        .calls
        .iter()
        .filter(|c| c.effect == "store/get-order")
        .count();
    assert_eq!(store_calls, 1);

    // Run 3: full replay from store produces the exact same value with zero new calls.
    let calls_before = host.calls.len();
    let (ended3, host) = run_once(&c, host, json!({}));
    assert_eq!(ended3, Ended::Value(expected));
    assert_eq!(host.calls.len(), calls_before);
}

#[test]
fn hand_built_recur_arity_mismatch_refuses() {
    let effects = declarations(&[], &[]);
    let bad = GExpr::Loop {
        bindings: vec![runtara_lisp_forms::GBinding {
            pattern: runtara_lisp_forms::GPattern::Ident {
                name: "x".to_string(),
            },
            value: GExpr::Lit { value: json!(0) },
        }],
        body: Box::new(GExpr::Recur {
            args: vec![
                GExpr::Lit { value: json!(1) },
                GExpr::Lit { value: json!(2) },
            ],
        }),
        track_path: false,
    };
    let compiled = compile_kernel(&bad, "bad-recur", &effects, durable_runtime_bytes()).unwrap();
    let (ended, _) = run_once(&compiled, Host::default(), json!({}));
    match ended {
        Ended::Error(err) => {
            let msg = err.to_string();
            assert!(
                msg.contains("expected 1 argument(s), got 2"),
                "unexpected error: {msg}"
            );
        }
        other => panic!("expected refusal error, got {other:?}"),
    }
}

#[test]
fn prefix_metadata_on_effects_and_futures_compiles_and_runs() {
    use runtara_lisp::{
        EffectDeclaration, EffectImports, EffectInput, EffectName, EffectSignature, ImportName,
    };

    let src = r#"
(ns meta.prefix
  (:require [runtara.core :as wf]
            [http :as http]
            [store :as store]))

(defn run [data]
  (let [t    ^{:id "tick"} (wf/now)
        post ^{:id "post-req"} (http/post "https://example.invalid" {:a 1})
        fut  ^{:id "fetch-order" :name "Fetch order" :timeout-ms 100}
             (future (let [o (store/get-order {:id 1})]
                       (:total o)))]
    {:t t :post post :fut @fut}))
"#;

    let mut effects = declarations(&["store/get-order"], &[("store/get-order", "id")]);
    effects
        .declare(EffectDeclaration {
            name: EffectName::parse("http/post").unwrap(),
            imports: EffectImports {
                handed: None,
                call: ImportName::new("effects", "http/post"),
                start: None,
            },
            signature: EffectSignature {
                inputs: vec![
                    EffectInput::new("url", None, true),
                    EffectInput::new("body", None, true),
                ],
                output: Default::default(),
            },
            positional: vec!["url".into(), "body".into()],
            kind: None,
            clock: false,
            starts_run: None,
        })
        .unwrap();

    let compiled = compiled_with(src, &effects, durable_runtime_bytes());
    let mut host = Host::default();
    host.script("runtara.core/now", Answer::Value(json!(1000)));
    host.script("http/post", Answer::Value(json!({"ok": true})));
    host.script("runtara.core/now", Answer::Value(json!(1010)));
    host.script("store/get-order", Answer::Value(json!({"total": 42})));
    host.script("runtara.core/now", Answer::Value(json!(1050)));

    let (ended, host) = run_once(&compiled, host, json!({}));
    assert_eq!(
        ended,
        Ended::Value(json!({"t": 1000, "post": {"ok": true}, "fut": 42}))
    );

    // The trailing map `{:a 1}` was passed as positional `body`, NOT stripped as options!
    let post_call = host
        .calls
        .iter()
        .find(|c| c.effect == "http/post")
        .expect("http/post called");
    assert_eq!(
        post_call.arguments,
        json!({"input": {"url": "https://example.invalid", "body": {"a": 1}}})
    );

    // Durable keys reflect the prefix `:id` on zero-arg effect, multi-arg effect, and future.
    let keys: Vec<String> = host
        .store
        .keys()
        .map(|k| String::from_utf8(k.clone()).unwrap())
        .collect();
    assert!(keys.iter().any(|k| k == "tick"), "keys={keys:?}");
    assert!(keys.iter().any(|k| k == "post-req"), "keys={keys:?}");
    assert!(keys.iter().any(|k| k == "fetch-order"), "keys={keys:?}");
    assert!(
        compiled
            .description
            .steps
            .iter()
            .any(|s| s.step_id == "fetch-order" && s.name.as_deref() == Some("Fetch order")),
        "steps={:?}",
        compiled.description.steps
    );

    // When the host clock advances past the future's `:timeout-ms 100`, the call fails on deref.
    let mut late_host = Host {
        clock: 1000,
        call_takes: 150,
        ..Host::default()
    };
    late_host.script("http/post", Answer::Value(json!({"ok": true})));
    let (late_ended, _) = run_once(&compiled, late_host, json!({}));
    match late_ended {
        Ended::Error(err) => {
            assert_eq!(err["code"], "DEADLINE_EXCEEDED", "{err}");
        }
        other => panic!("expected DEADLINE_EXCEEDED on future deadline, got {other:?}"),
    }
}

#[test]
fn milestone_5_forms_composition_cycle_guard_and_description_metadata() {
    use runtara_lisp::{EffectDeclaration, EffectImports, EffectSignature, ImportName};

    // 1. TestForms composes `:on-error` + `:max-retries` on the same call:
    //    retries run first, and after all attempts fail, `:on-error` catches the last error.
    let composed_src = r#"
(ns m5.composed
  (:require [runtara.core :as wf]
            [store :as store]))
(defn run [data]
  ^{:max-retries 2 :retry-delay-ms 10 :on-error (fn [e] {:recovered (:code e)})}
  (store/get-order {:id 1}))
"#;
    let effects = declarations(&["store/get-order"], &[]);
    let forms = TestForms::new(&effects);
    let compiled = compile_with(composed_src, &effects, &forms, durable_runtime_bytes()).unwrap();
    let mut host = Host::default();
    host.script("store/get-order", Answer::Error(json!({"code": "E1"})));
    host.script("store/get-order", Answer::Error(json!({"code": "E2"})));
    host.script("store/get-order", Answer::Error(json!({"code": "E3"})));
    let (ended, host) = run_once(&compiled, host, json!({}));
    assert_eq!(ended, Ended::Value(json!({"recovered": "E3"})));
    let store_calls = host
        .calls
        .iter()
        .filter(|c| c.effect == "store/get-order")
        .count();
    assert_eq!(store_calls, 3, "expected initial attempt + 2 retries");

    // 2. Non-function `:on-error` returns `LowerError::Arguments`.
    let bad_on_error = r#"
(ns m5.bad (:require [store :as store]))
(defn run [data]
  ^{:on-error 42} (store/get-order {:id 1}))
"#;
    let err = compile_with(bad_on_error, &effects, &forms, runtime_bytes()).unwrap_err();
    assert!(
        matches!(err, CompileError::Lower(LowerError::Arguments { .. })),
        "expected LowerError::Arguments, got {err}"
    );

    // 3. Mutually recursive child workflows return a clean cycle error instead of overflowing.
    let parent_src = r#"
(ns m5.parent (:require [child.a :as a]))
(defn run [data] (a/run {}))
"#;
    let mut cyclic_forms = TestForms::new(&effects);
    cyclic_forms.children.insert(
        "child.a".to_string(),
        "(ns child.a (:require [child.b :as b]))\n(defn run [data] (b/run {}))\n".to_string(),
    );
    cyclic_forms.children.insert(
        "child.b".to_string(),
        "(ns child.b (:require [child.a :as a]))\n(defn run [data] (a/run {}))\n".to_string(),
    );
    let cycle_err = compile_with(parent_src, &effects, &cyclic_forms, runtime_bytes()).unwrap_err();
    assert!(
        matches!(cycle_err, CompileError::Lower(LowerError::Unsupported { ref what, .. }) if what.contains("cyclic")),
        "expected cyclic child error, got {cycle_err}"
    );

    // 4. `Description` marks deadline-synthesized clock sites as `synthetic: true` (with no
    //    source span) while authored sites carry source spans and `synthetic: false`, AND
    //    `note_import` preserves every effect sharing a single Wasm import.
    let shared_src = r#"
(ns m5.desc
  (:require [runtara.core :as wf]
            [svc :as svc]))
(defn run [data]
  (let [t (wf/now)
        xs ^{:timeout-ms 500} (mapv (fn [x] [(svc/a {:x x}) (svc/b {:x x})]) [1])]
    {:t t :xs xs}))
"#;
    let mut shared_effects = declarations(&[], &[]);
    for member in ["a", "b"] {
        shared_effects
            .declare(EffectDeclaration {
                name: EffectName::new("svc", member),
                imports: EffectImports {
                    handed: None,
                    call: ImportName::new("effects", "shared-dispatch"),
                    start: None,
                },
                signature: EffectSignature::default(),
                positional: Vec::new(),
                kind: None,
                clock: false,
                starts_run: None,
            })
            .unwrap();
    }
    let desc = compile(shared_src, &shared_effects, runtime_bytes())
        .unwrap()
        .description;
    let desc_json = desc.to_json();
    // Authored `wf/now` has span + synthetic=false; deadline clock has span=null + synthetic=true.
    let clock_sites: Vec<(usize, bool, bool)> = desc
        .sites
        .iter()
        .enumerate()
        .filter(|(_, s)| s.effect == "runtara.core/now")
        .map(|(i, _)| (i, desc.synthetic_sites[i], desc.site_spans[i].is_some()))
        .collect();
    assert_eq!(clock_sites.len(), 2, "clock_sites={clock_sites:?}");
    assert!(
        clock_sites
            .iter()
            .any(|(_, syn, has_span)| !syn && *has_span),
        "expected authored clock site with span: {clock_sites:?}"
    );
    assert!(
        clock_sites
            .iter()
            .any(|(_, syn, has_span)| *syn && !has_span),
        "expected synthetic deadline clock site without span: {clock_sites:?}"
    );
    let syn_idx = clock_sites.iter().find(|(_, syn, _)| *syn).unwrap().0;
    assert_eq!(desc_json["sites"][syn_idx]["synthetic"], json!(true));
    assert_eq!(desc_json["sites"][syn_idx]["span"], json!(null));
    // Shared import lists BOTH `svc/a` and `svc/b` in `effects`.
    let shared_import = desc
        .imports
        .iter()
        .find(|i| i.module == "effects" && i.name == "shared-dispatch")
        .expect("shared import present");
    let effect_names: Vec<String> = shared_import
        .effects
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(effect_names, vec!["svc/a", "svc/b"]);
}

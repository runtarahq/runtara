// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The lowering over the corpus, and what a call of an effect becomes.

use std::path::Path;

use runtara_lisp::{
    EffectDeclaration, EffectDeclarations, EffectImports, EffectName, EffectSignature, ImportName,
    parse_workflow,
};
use runtara_lisp_forms::{GExpr, IdFrom, LowerError, lower_workflow};

/// Declarations as an embedder would write them: each effect's name, the inputs a call
/// gives by position, and its kind of step.
fn declare(effects: &[(&str, &[&str], Option<&str>)]) -> EffectDeclarations {
    let mut declarations = EffectDeclarations::new();
    for (name, positional, kind) in effects {
        declarations
            .declare(EffectDeclaration {
                name: EffectName::parse(name).unwrap(),
                imports: EffectImports {
                    handed: None,
                    call: ImportName::new("effects", name),
                    start: None,
                },
                signature: EffectSignature::default(),
                positional: positional.iter().map(|p| (*p).to_string()).collect(),
                kind: kind.map(str::to_string),
                clock: false,
                starts_run: None,
            })
            .unwrap();
    }
    declarations
}

fn effects() -> EffectDeclarations {
    declare(&[
        ("store/get-order", &[], None),
        ("store/check", &[], None),
        ("crm/get-order", &[], None),
        ("warehouse/reserve", &[], None),
        ("runtara.core/delay", &["durationMs"], Some("Delay")),
        ("runtara.core/log", &["level", "message"], Some("Log")),
        ("runtara.core/get-state", &[], None),
        ("runtara.core/set-state", &[], None),
        ("runtara.core/wait-for-signal", &[], None),
        ("runtara.core/wait-for-instances", &["instanceIds"], None),
        ("http/http-request", &[], None),
        ("control/start", &[], None),
    ])
}

fn lower(source: &str) -> Result<GExpr, LowerError> {
    lower_workflow(
        &parse_workflow(source).unwrap_or_else(|e| panic!("does not parse: {e:?}")),
        &effects(),
    )
}

/// A workflow whose `run` is `body`, with `data` its parameter.
fn workflow(body: &str) -> String {
    format!(
        "(ns t (:require [runtara.core :as wf] [store :as store]))\n\
         (def config {{:name \"T\"}})\n\
         (defn run [data] {body})"
    )
}

/// Every group in `expr` as its step's kind and id, or `try` and its error's name; and every
/// effect as its name. In order.
fn outline(expr: &GExpr) -> Vec<String> {
    let mut out = Vec::new();
    expr.walk(&mut |e| match e {
        GExpr::Group { step, handler, .. } => {
            if let Some(handler) = handler {
                out.push(format!("try {}", handler.error));
            }
            if let Some(step) = step {
                out.push(format!("{} {}", step.kind, step.id));
            }
        }
        GExpr::Effect(call) => out.push(call.effect.to_string()),
        _ => {}
    });
    out
}

/// The keys of a map expression, in order.
fn keys(expr: &GExpr) -> Vec<String> {
    match expr {
        GExpr::Entries { entries } => entries
            .iter()
            .map(|(key, _)| match key {
                GExpr::Lit { value } => value.as_str().unwrap().to_string(),
                GExpr::Kw { name } => name.clone(),
                other => panic!("{other:?}"),
            })
            .collect(),
        other => panic!("{other:?}"),
    }
}

/// The one effect call of a workflow whose body is a call.
fn only_call(body: &str) -> runtara_lisp_forms::EffectCall {
    match lower(&workflow(body)).unwrap_or_else(|e| panic!("{body}: {e}")) {
        GExpr::Group { body, .. } => match *body {
            GExpr::Effect(call) => call,
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_corpus_lowers_where_its_forms_have_a_lowering() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../runtara-lisp/tests/corpus");
    let mut results = Vec::new();
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    names.sort();
    for path in names {
        let source = std::fs::read_to_string(&path).unwrap();
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        results.push(match lower(&source) {
            Ok(expr) => format!("{name}: {}", outline(&expr).join(", ")),
            Err(LowerError::Undeclared { effect, .. }) => format!("{name}: undeclared, {effect}"),
            Err(other) => format!("{name}: {other}"),
        });
    }
    assert_eq!(
        results,
        [
            "01_linear_agent: crm/get-order customer, crm/get-order",
            "02_branching_if_case_cond: ",
            "03_parallel_fanout_join: crm/get-order order, \
             crm/get-order, warehouse/reserve stock, \
             warehouse/reserve",
            "04_split_nested_and_options: Each batches, Each reserve-lines, warehouse/reserve \
             reserve-sku, warehouse/reserve",
            "05_while_polling_loop: Loop polled, Delay backoff, runtara.core/delay, \
             http/http-request check-job, http/http-request",
            "06_filter_and_group_by: ",
            "07_wait_for_signal: runtara.core/wait-for-signal approval, \
             runtara.core/wait-for-signal, http/http-request notify-approver, http/http-request",
            "08_wait_for_instances: runtara.core/wait-for-instances settled, \
             runtara.core/wait-for-instances",
            "09_try_catch_error_routing: try err, http/http-request resp, http/http-request, \
             Log warn-transient, runtara.core/log",
            "10_ai_agent_full: undeclared, runtara.core/ai-agent",
            "11_state_and_label_concurrency: runtara.core/get-state prev, \
             runtara.core/get-state, runtara.core/set-state mark-done, runtara.core/set-state",
            "12_embed_delay_log_error: undeclared, workflow.child-sync-wf/run",
        ]
    );
}

#[test]
fn positional_arguments_are_the_inputs_the_declaration_names() {
    let delay = only_call("(wf/delay 5)");
    assert_eq!(delay.effect.to_string(), "runtara.core/delay");
    assert_eq!(keys(&delay.input), ["durationMs"]);
    assert_eq!(delay.options, None);

    let log = only_call("^{:context {:k 1}} (wf/log :info \"hi\")");
    assert_eq!(keys(&log.input), ["level", "message"]);
    assert_eq!(keys(&log.options.unwrap()), ["context"]);
    // Fewer arguments than names: the rest are not given.
    assert_eq!(keys(&only_call("(wf/log :info)").input), ["level"]);

    let error = lower(&workflow("(wf/delay 5 6 7)")).unwrap_err();
    assert!(matches!(error, LowerError::Arguments { .. }), "{error}");
    assert!(error.to_string().contains("durationMs"), "{error}");
}

#[test]
fn with_no_positional_inputs_the_one_argument_is_the_inputs() {
    let call =
        only_call("^{:connection (:c data) :timeout-ms 500} (store/get-order {:id (:id data)})");
    assert_eq!(keys(&call.input), ["id"]);
    // Options are passed on as written.
    assert_eq!(keys(&call.options.unwrap()), ["connection", "timeout-ms"]);
    // One map is the inputs, even when it holds `:id`.
    assert_eq!(keys(&only_call("(store/get-order {:id 1})").input), ["id"]);
    // No argument: no inputs.
    assert_eq!(keys(&only_call("(wf/get-state)").input), [] as [&str; 0]);

    let error = lower(&workflow("(store/get-order 1 2 3)")).unwrap_err();
    assert!(matches!(error, LowerError::Arguments { .. }), "{error}");
}

#[test]
fn a_step_takes_its_id_and_name_from_the_options_or_its_binding() {
    for (body, expected) in [
        ("^{:id \"nap\"} (wf/delay 5)", "Delay nap"),
        ("(wf/delay 5)", "Delay delay"),
        (
            "^{:id \"before\"} (wf/get-state)",
            "runtara.core/get-state before",
        ),
        (
            "(let [o (store/get-order {:id 1})] (:total o))",
            "store/get-order o",
        ),
        (
            "(let [o ^{:id \"fetch\"} (store/get-order {:id 1})] (:total o))",
            "store/get-order fetch",
        ),
    ] {
        let lowered = lower(&workflow(body)).unwrap_or_else(|e| panic!("{body}: {e}"));
        assert_eq!(outline(&lowered)[0], expected, "{body}");
    }
    let GExpr::Group { step, .. } = lower(&workflow(
        "^{:id \"nap\" :name \"A short nap\"} (wf/delay 5)",
    ))
    .unwrap() else {
        panic!("not a group");
    };
    let step = step.unwrap();
    assert_eq!(
        (step.id.as_str(), step.name.as_deref(), step.id_from),
        ("nap", Some("A short nap"), IdFrom::Name)
    );
    // A step with no name is named after its effect, and says its ID was derived.
    let GExpr::Group { step, .. } = lower(&workflow("(wf/delay 5)")).unwrap() else {
        panic!("not a group");
    };
    assert_eq!(step.unwrap().id_from, IdFrom::Derived);
    // An `:id` that is no step ID is refused, with the nearest one that is.
    let error = lower(&workflow("^{:id \"Long Nap!\"} (wf/delay 5)")).unwrap_err();
    assert!(
        matches!(&error, LowerError::StepId { id, nearest, .. }
            if id == "Long Nap!" && nearest == "long-nap"),
        "{error}"
    );
    assert!(error.to_string().contains("`long-nap`"), "{error}");
}

/// A call that is the whole of a `try`'s handler is at the `try`'s place once expanded. It is
/// named as a step all the same, and never as the `try` or a branching form around it is.
#[test]
fn a_step_is_never_named_as_a_construct_that_is_no_step() {
    for (body, expected) in [
        (
            "(try (fn [] ^{:id \"try-it\"} (wf/delay 1)) (fn [e] ^{:id \"recover\"} (wf/delay 2)))",
            vec!["try e", "Delay try-it", "Delay recover"],
        ),
        (
            "(let [kept (try (fn [] ^{:id \"try-it\"} (wf/delay 1)) (fn [e] ^{:id \"recover\"} (wf/delay 2)))] kept)",
            vec!["try e", "Delay try-it", "Delay recover"],
        ),
        (
            "(if (:a data) (try (fn [] ^{:id \"try-it\"} (wf/delay 1)) (fn [e] ^{:id \"recover\"} (wf/delay 2))) (wf/delay 3))",
            vec!["try e", "Delay try-it", "Delay recover", "Delay delay"],
        ),
    ] {
        let lowered = lower(&workflow(body)).unwrap_or_else(|e| panic!("{body}: {e}"));
        let steps: Vec<String> = outline(&lowered)
            .into_iter()
            .filter(|line| !line.starts_with("runtara.core/"))
            .collect();
        assert_eq!(steps, expected, "{body}");
        // The ids are those the construct ids give the same calls.
        let source = workflow(body);
        let parsed = parse_workflow(&source).unwrap();
        let ids = runtara_lisp::node_ids::NodeIdMap::build(&parsed);
        for step in steps.iter().filter_map(|line| line.strip_prefix("Delay ")) {
            let span = ids
                .span(step)
                .unwrap_or_else(|| panic!("{body}: no `{step}`"));
            assert!(
                source[span.start..span.end].contains("(wf/delay"),
                "{body}: `{step}` is not a call"
            );
        }
    }
}

#[test]
fn try_is_a_group_with_a_handler_and_fail_is_an_operator() {
    let lowered = lower(&workflow(
        "(try (fn [] (store/get-order {:id 1})) (fn [e] (fail {:code (:code e)})))",
    ))
    .unwrap();
    assert_eq!(
        outline(&lowered),
        ["try e", "store/get-order get-order", "store/get-order"]
    );
    let mut fails = 0;
    lowered.walk(&mut |e| {
        if matches!(
            e,
            GExpr::Call {
                op: runtara_lisp::pure_expr::PureExprOp::Fail,
                ..
            }
        ) {
            fails += 1;
        }
    });
    assert_eq!(fails, 1);
}

#[test]
fn an_effect_nobody_declared_is_refused_by_name() {
    let error = lower(&workflow("(store/delete-everything {})")).unwrap_err();
    match &error {
        LowerError::Undeclared { effect, .. } => {
            assert_eq!(effect.to_string(), "store/delete-everything")
        }
        other => panic!("{other}"),
    }
}

#[test]
fn the_run_s_parameters_read_the_input() {
    let source = "(ns t (:require [runtara.core :as wf]))\n(def config {:name \"T\"})\n\
                  (defn run [{:keys [a b] :or {b 2}} {:keys [variables]}] \
                    (let [_ (wf/log :info \"x\")] [a b (:env variables)]))";
    let lowered = lower(source).unwrap();
    let mut refs = Vec::new();
    lowered.walk(&mut |e| {
        if let GExpr::Ref { path } = e {
            refs.push(path.clone());
        }
    });
    assert_eq!(refs, ["data", "variables"]);
}

#[test]
fn an_effect_in_a_collection_form_s_function_is_refused() {
    let error = lower(&workflow("(filter (fn [x] (store/check {:x x})) [1 2])"));
    match error {
        // The kernel reads a mapping form over an effect as a split; a filter stays a
        // collection form.
        Err(LowerError::Unsupported { what, .. }) => assert!(what.contains("collection form")),
        other => panic!("{other:?}"),
    }
}

/// A form as an embedder writes one: `(flow/twice (fn [n] body))` runs its function twice,
/// with 0 and then 1, and gives both values. No effect of that name exists.
struct Twice;

impl runtara_lisp_forms::Forms for Twice {
    fn expand(&self, call: &runtara_lisp_forms::FormCall<'_>) -> Option<Result<GExpr, LowerError>> {
        if call.effect.to_string() != "flow/twice" {
            return None;
        }
        let [runtara_lisp_forms::Arg::Function { params, body }] = call.args.as_slice() else {
            return Some(Err(LowerError::Arguments {
                effect: call.effect.clone(),
                what: "takes one function".to_string(),
                at: call.at,
            }));
        };
        let run = |n: i64| GExpr::Let {
            bindings: vec![runtara_lisp_forms::GBinding {
                pattern: runtara_lisp_forms::GPattern::Ident {
                    name: params[0].clone(),
                },
                value: GExpr::Lit { value: n.into() },
            }],
            body: Box::new(body.clone()),
        };
        Some(Ok(call.as_step(GExpr::Vector {
            items: vec![run(0), run(1)],
        })))
    }
}

fn lower_with_twice(body: &str) -> Result<GExpr, LowerError> {
    let source =
        format!("(ns t (:require [flow :as flow] [store :as store]))\n(defn run [data] {body})");
    runtara_lisp_forms::lower_workflow_with(&parse_workflow(&source).unwrap(), &effects(), &Twice)
}

#[test]
fn an_embedder_s_form_takes_a_call_no_effect_is_declared_for() {
    let lowered =
        lower_with_twice("^{:id \"both\"} (flow/twice (fn [n] (store/get-order {:id n})))")
            .unwrap();
    // The form's step, and its function's body in it twice: the same step, two sites.
    assert_eq!(
        outline(&lowered),
        [
            "flow/twice both",
            "store/get-order get-order",
            "store/get-order",
            "store/get-order get-order",
            "store/get-order",
        ]
    );
    // What the form does not take is lowered as ever.
    let plain = lower_with_twice("(store/get-order {:id 1})").unwrap();
    assert_eq!(
        outline(&plain),
        ["store/get-order get-order", "store/get-order"]
    );
    // A form refuses what it cannot make sense of.
    let error = lower_with_twice("(flow/twice 5)").unwrap_err();
    assert!(error.to_string().contains("takes one function"), "{error}");
}

#[test]
fn with_no_form_to_take_it_a_function_is_refused_and_so_is_an_unknown_call() {
    let error = lower(&workflow(
        "^{:on-error (fn [e] 0)} (store/get-order {:id 1})",
    ))
    .unwrap_err();
    assert!(matches!(error, LowerError::Arguments { .. }), "{error}");
    assert!(error.to_string().contains("function"), "{error}");
    let error = lower_with_twice("(flow/thrice (fn [n] n))").unwrap_err();
    assert!(matches!(error, LowerError::Undeclared { .. }), "{error}");
}

#[test]
fn a_program_brought_into_another_keeps_its_steps_apart_and_reads_the_other_s_values() {
    let mut child = lower(&workflow(
        "(let [o (store/get-order {:id (:id data)})] (:total o))",
    ))
    .unwrap();
    child.rename_steps(&|id| format!("parent-{id}"));
    child.replace_refs(&|path| {
        (path == "data").then(|| GExpr::Local {
            name: "given".to_string(),
        })
    });
    assert_eq!(outline(&child)[0], "store/get-order parent-o");
    let mut refs = 0;
    let mut locals = Vec::new();
    child.walk(&mut |e| match e {
        GExpr::Ref { .. } => refs += 1,
        GExpr::Local { name } => locals.push(name.clone()),
        _ => {}
    });
    assert_eq!(refs, 0);
    assert!(locals.contains(&"given".to_string()), "{locals:?}");
}

#[test]
fn replace_refs_does_not_recurse_into_its_own_replacement() {
    let mut expr = lower(&workflow("(:id data)")).unwrap();
    expr.replace_refs(&|path| {
        (path == "data").then(|| GExpr::Call {
            op: runtara_lisp::pure_expr::PureExprOp::Get,
            args: vec![
                GExpr::Ref {
                    path: "data".to_string(),
                },
                GExpr::Kw {
                    name: "sub".to_string(),
                },
            ],
        })
    });
    let mut ref_count = 0;
    expr.walk(&mut |e| {
        if matches!(e, GExpr::Ref { path } if path == "data") {
            ref_count += 1;
        }
    });
    assert_eq!(ref_count, 1);
}

/// `start` and `finish` are the canvas's own nodes. A call with no name to an effect that
/// has one of those names is named with its namespace too, as nothing else is; a step named
/// so by its author is refused, and the message says why.
#[test]
fn a_reserved_id_is_never_a_step_s() {
    let source = |body: &str| {
        format!(
            "(ns t (:require [runtara.core :as wf] [control :as control]))\n\
             (def config {{:name \"T\"}})\n\
             (defn run [data] {body})"
        )
    };
    let unnamed = lower(&source("(control/start {:workflowId \"w\"})")).unwrap();
    assert_eq!(
        outline(&unnamed),
        ["control/start control-start", "control/start"]
    );
    for named in [
        "(let [start (control/start {:workflowId \"w\"})] start)",
        "^{:id \"finish\"} (wf/log :info \"a\")",
    ] {
        let refused = lower(&source(named)).unwrap_err();
        assert!(
            matches!(&refused, LowerError::StepClash { id, .. } if id == "start" || id == "finish"),
            "{refused:?}"
        );
        assert!(
            refused
                .to_string()
                .contains("node: give this step another name"),
            "{refused}"
        );
    }
}

#[test]
fn future_binding_names_normalize_to_step_ids_and_unwrap_try() {
    let source = workflow(
        "(let [order_info (future (store/get-order {:id 1}))\n\
               safe_order (future (try (fn [] (store/get-order {:id 2})) (fn [e] {:err e})))]\n\
           [@order_info @safe_order])",
    );
    let lowered = lower(&source).unwrap();
    assert_eq!(
        outline(&lowered),
        [
            "store/get-order order-info",
            "store/get-order",
            "try e",
            "store/get-order safe-order",
            "store/get-order",
        ]
    );
}

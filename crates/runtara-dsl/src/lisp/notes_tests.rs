// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Comments as notes, and UI edits as splices.

use serde_json::json;

use super::lexer::tokenize_with_comments;
use super::splice::SpliceOutcome;
use super::ui_edits::{apply_ui_edit_with_outcome, edit_tree};
use super::*;

/// A comment in every position one may stand.
const NOTED: &str = r#";; The workflow: loads an order and summarises it.
(ns demo.notes
  ;; inside ns: part of the workflow note
  (:require [runtara.core :as wf]
            [orders :as orders]))

;; Config note.
(def config
  {:name "Notes"
   ;; inside config: the config's note
   :inputs {:id {:type :string :required true}}})

;; Helper note.
(defn- total [items]
  ;; helper body note
  (reduce + 0 items))

;; Run note.
(defn run [data]
  ;; The let.
  (let [;; Fetch the order.
        order (orders/get-order {:id (:id data)})
        ;; Destructure lines,
        ;; two lines of note.

        ;; Second run, same binding.
        {:keys [lines]} order
        _ (wf/log :info "fetched") ; belongs to n
        n (count lines)
        payload {;; entry note
                 :count n
                 :total (total lines)}
        ;; trailing in the vector: the let's
        ]
    ;; Body note.
    (case n
      ;; Empty arm.
      0 {:empty true}
      ;; Default.
      payload)))
;; After the last form: the workflow's.
"#;

/// One of every step kind and container, each with a note.
const RICH: &str = r#";; Inspector workflow.
(ns demo.inspector
  (:require [runtara.core :as wf]
            [http :as http]
            [workflow.child-a :as child-a]))

;; Config.
(def config
  {:name "Inspector"
   :durable true
   :state {:stage {:type :string}}
   :variables {:v0 {:type :string :value "a"}}})

;; Adds one.
(defn- add-one [n]
  (+ n 1))

;; Entry point.
(defn run [data]
  (let [;; x note
        x 10
        ;; ag note
        ag (http/http-request {:url (:url data)} {:timeout-ms 1000})
        ;; ai note
        ai (wf/ai-agent {:id "ai-1" :system "sys" :user "usr"})
        ;; emb note
        emb (child-a/run {:v 1} {:id "emb-1"})
        ;; dl note
        dl (wf/delay 100 {:id "dl-1"})
        ;; lg note
        lg (wf/log :info "hi" {:id "lg-1"})
        ;; st note
        st (wf/set-state {:stage "a"} {:id "st-1"})
        ;; ws note
        ws (wf/wait-for-signal {:id "ws-1"})
        ;; wi note
        wi (wf/wait-for-instances [(:id data)] {:id "wi-1"})
        ;; sp note
        sp (mapv (fn [item]
                   ;; sp body note
                   (http/http-request {:url item} {:id "sp-http"}))
                 (:items data))
        ;; wh note
        wh ^{:id "wh-1"} (loop [p nil i 0] (if (and (< i 10) (< i 2)) (recur (wf/delay 10 {:id "wh-dl"}) (inc i)) p))
        ;; if-v note
        if-v (if (:flag data)
               ;; then note
               (wf/delay 1 {:id "if-then"})
               ;; else note
               (wf/delay 2 {:id "if-else"}))
        ;; case-v note
        case-v (case (:k data)
                 ;; arm a note
                 :a (wf/delay 3 {:id "case-a"})
                 (wf/delay 4 {:id "case-e"}))
        ;; cd-v note
        cd-v (cond (:a data) (wf/delay 5 {:id "cd-a"}) :else (wf/delay 6 {:id "cd-e"}))
        ;; tr-v note
        tr-v (wf/try (fn [] (wf/delay 7 {:id "tr-body"})) (fn [err] (cond (= (:code err) "X") 2 :else 3)))
        ;; par-v note
        par-v (let [b1 (future (wf/delay 8 {:id "p1"})) b2 (future 2)] {:b1 @b1 :b2 @b2})]
    ;; Result note.
    {:x x :ag ag}))"#;

/// Every comment's text, sorted.
fn comment_texts(src: &str) -> Vec<String> {
    let (_, comments) = tokenize_with_comments(src).unwrap();
    let mut out: Vec<String> = comments.into_iter().map(|c| c.text).collect();
    out.sort();
    out
}

/// Every non-blank line of every note, sorted.
fn note_lines(wf: &LispWorkflow) -> Vec<String> {
    let mut out: Vec<String> = wf
        .note
        .iter()
        .chain(wf.notes.values())
        .flat_map(|n| n.split('\n').map(str::to_string).collect::<Vec<_>>())
        .filter(|l| !l.is_empty())
        .collect();
    out.sort();
    out
}

fn parse(src: &str) -> LispWorkflow {
    parse_workflow(src).unwrap_or_else(|d| panic!("parse failed: {d}\n{src}"))
}

fn node_note(src: &str, id: &str) -> Option<String> {
    let wf = parse(src);
    let view = project_flow_graph_with_options(&wf, Some(src), None, &Default::default());
    view.nodes
        .into_iter()
        .find(|n| n.id == id)
        .unwrap_or_else(|| panic!("no node {id}"))
        .note
}

#[test]
fn every_comment_is_in_exactly_one_note() {
    for src in [NOTED, RICH] {
        assert_eq!(comment_texts(src), note_lines(&parse(src)), "{src}");
    }
}

#[test]
fn notes_attach_to_the_construct_below() {
    let wf = parse(NOTED);
    assert_eq!(
        wf.note.as_deref(),
        Some(
            "The workflow: loads an order and summarises it.\n\n\
             inside ns: part of the workflow note\n\n\
             After the last form: the workflow's."
        )
    );
    let at = |needle: &str| wf.note_at(NOTED.find(needle).unwrap()).map(str::to_string);
    assert_eq!(
        at("(def config").as_deref(),
        Some("Config note.\n\ninside config: the config's note")
    );
    assert_eq!(at("(defn- total").as_deref(), Some("Helper note."));
    assert_eq!(at("(reduce + 0").as_deref(), Some("helper body note"));
    assert_eq!(at("(defn run").as_deref(), Some("Run note."));
    assert_eq!(
        at("(let [").as_deref(),
        Some("The let.\n\ntrailing in the vector: the let's")
    );
    assert_eq!(at(":count n").as_deref(), Some("entry note"));
    assert_eq!(at("0 {:empty").as_deref(), Some("Empty arm."));
    assert_eq!(at("payload)))").as_deref(), Some("Default."));

    assert_eq!(
        node_note(NOTED, "order").as_deref(),
        Some("Fetch the order.")
    );
    assert_eq!(
        node_note(NOTED, "bind:1").as_deref(),
        Some("Destructure lines,\ntwo lines of note.\n\nSecond run, same binding.")
    );
    // A comment after code on a line is the note of the construct below it.
    assert_eq!(node_note(NOTED, "n").as_deref(), Some("belongs to n"));
    assert_eq!(node_note(NOTED, "case:3").as_deref(), Some("Body note."));
    // The output node stands for the same construct: the note shows once.
    assert_eq!(node_note(NOTED, "finish"), None);

    let view = project_flow_graph_with_options(&wf, Some(NOTED), None, &Default::default());
    assert_eq!(view.note, wf.note);
    assert_eq!(view.helpers[0].note.as_deref(), Some("Helper note."));
}

#[test]
fn format_keeps_every_note_and_is_idempotent() {
    for src in [NOTED, RICH] {
        let wf = parse(src);
        let once = format_workflow(&wf);
        let reparsed = parse(&once);
        assert_eq!(note_lines(&wf), note_lines(&reparsed), "{once}");
        assert_eq!(wf.note, reparsed.note);
        assert_eq!(
            wf.notes.values().collect::<Vec<_>>(),
            reparsed.notes.values().collect::<Vec<_>>()
        );
        assert_eq!(once, format_workflow(&reparsed), "format not idempotent");
    }
}

/// `[start, end)` of `old` that differs from `new` (common prefix and suffix removed).
fn changed_region(old: &str, new: &str) -> (usize, usize) {
    let prefix = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let suffix = old
        .bytes()
        .rev()
        .zip(new.bytes().rev())
        .take_while(|(a, b)| a == b)
        .count()
        .min(old.len() - prefix)
        .min(new.len() - prefix);
    (prefix, old.len() - suffix)
}

struct Case {
    edit: serde_json::Value,
    /// The text of the source the edit may change (it must occur in the source once).
    within: String,
    /// Note lines the edit removes with their constructs.
    removed: &'static [&'static str],
    /// Note lines the edit adds.
    added: &'static [&'static str],
}

fn check(src: &str, case: &Case) {
    let edit: UiEdit = serde_json::from_value(case.edit.clone())
        .unwrap_or_else(|e| panic!("bad edit {}: {e}", case.edit));
    let label = case.edit.to_string();
    let (out, outcome) =
        apply_ui_edit_with_outcome(src, edit.clone()).unwrap_or_else(|d| panic!("{label}: {d}"));
    assert_eq!(
        outcome,
        SpliceOutcome::Spliced,
        "{label} did not splice:\n{out}"
    );

    // The result reads as the edited tree.
    let tree = edit_tree(src, edit).unwrap();
    let reparsed = parse(&out);
    assert_eq!(
        format_workflow(&reparsed),
        format_workflow(&tree.new),
        "{label}: result is not the edited tree:\n{out}"
    );

    // Every note survives except those removed with their constructs.
    let mut expected = note_lines(&parse(src));
    for gone in case.removed {
        let i = expected
            .iter()
            .position(|l| l == gone)
            .unwrap_or_else(|| panic!("{label}: {gone} is not a note"));
        expected.remove(i);
    }
    expected.extend(case.added.iter().map(|s| s.to_string()));
    expected.sort();
    assert_eq!(note_lines(&reparsed), expected, "{label}:\n{out}");

    // Text outside the edited form is unchanged.
    assert_eq!(
        src.matches(&case.within).count(),
        1,
        "{label}: `within` not unique"
    );
    let at = src.find(&case.within).unwrap();
    let (start, end) = changed_region(src, &out);
    assert!(
        at <= start && end <= at + case.within.len(),
        "{label}: changed {:?}, outside {:?}\n{out}",
        &src[start..end],
        case.within
    );
}

/// The lines of the binding named `name` in RICH, from the note above it.
fn binding(name: &str) -> String {
    let start = RICH.find(&format!(";; {name} note\n")).unwrap();
    let rest = &RICH[start..];
    let end = rest[1..]
        .find("\n        ;; ")
        .map(|i| i + 1)
        .unwrap_or_else(|| rest.find("]\n").unwrap());
    rest[..end].to_string()
}

/// RICH from the first `a` through the next `b`.
fn from(a: &str, b: &str) -> String {
    let start = RICH.find(a).unwrap();
    let end = RICH[start..].find(b).unwrap() + start + b.len();
    RICH[start..end].to_string()
}

fn case(
    edit: serde_json::Value,
    within: String,
    removed: &'static [&'static str],
    added: &'static [&'static str],
) -> Case {
    Case {
        edit,
        within,
        removed,
        added,
    }
}

#[test]
fn every_ui_edit_splices_and_keeps_notes() {
    let config = from("(def config", "\"a\"}}})");
    let cases = vec![
        case(
            json!({"op": "insertAt", "anchor": {"kind": "afterNode", "afterNodeId": "x"},
                   "bindingName": "y", "exprSource": "(+ x 1)", "ensureRequires": []}),
            from("x 10", ";; ag note"),
            &[],
            &[],
        ),
        case(
            json!({"op": "deleteNode", "nodeId": "dl-1"}),
            from("(:url data)} {:timeout-ms 1000})", ";; lg note"),
            &["dl note"],
            &[],
        ),
        case(
            json!({"op": "moveBinding", "nodeId": "dl-1", "direction": "up"}),
            from(";; emb note", ";; lg note"),
            &[],
            &[],
        ),
        case(
            json!({"op": "updateStepConfig", "nodeId": "dl-1", "durationMs": "200"}),
            binding("dl"),
            &[],
            &[],
        ),
        case(
            json!({"op": "updateAgentStep", "nodeId": "ag", "timeoutMs": "2000"}),
            binding("ag"),
            &[],
            &[],
        ),
        case(
            json!({"op": "updateAiAgentStep", "nodeId": "ai-1", "system": "\"new\""}),
            binding("ai"),
            &[],
            &[],
        ),
        case(
            json!({"op": "updateEmbedStep", "nodeId": "emb-1", "inputs": {"v": "2"}}),
            binding("emb"),
            &[],
            &[],
        ),
        case(
            json!({"op": "updateControlExpr", "nodeId": "if-v", "condExpr": "(:other data)"}),
            binding("if-v"),
            &[],
            &[],
        ),
        case(
            json!({"op": "updateBindingExpr", "nodeId": "x", "exprSource": "11"}),
            binding("x"),
            &[],
            &[],
        ),
        case(
            json!({"op": "updateReturnExpr", "exprSource": "{:x x}"}),
            "{:x x :ag ag}".to_string(),
            &[],
            &[],
        ),
        case(
            json!({"op": "wrapInIf", "nodeId": "ag", "condSource": "(:flag data)"}),
            binding("ag"),
            &[],
            &[],
        ),
        case(
            json!({"op": "wrapInTry", "nodeId": "ag"}),
            binding("ag"),
            &[],
            &[],
        ),
        case(
            json!({"op": "wrapInSplit", "nodeId": "ag", "collectionSource": "(:items data)"}),
            binding("ag"),
            &[],
            &[],
        ),
        case(
            json!({"op": "wrapInWhile", "nodeId": "ag", "conditionSource": "(< i 3)"}),
            binding("ag"),
            &[],
            &[],
        ),
        case(
            json!({"op": "wrapInParallel", "nodeId": "ag"}),
            binding("ag"),
            &[],
            &[],
        ),
        case(
            json!({"op": "unwrapContainer", "nodeId": "if-v"}),
            binding("if-v"),
            &["else note"],
            &[],
        ),
        case(
            json!({"op": "addParallelBranch", "nodeId": "par-v", "branchName": "b3",
                   "exprSource": "3"}),
            binding("par-v"),
            &[],
            &[],
        ),
        case(
            json!({"op": "removeParallelBranch", "nodeId": "par-v", "branchName": "b2"}),
            binding("par-v"),
            &[],
            &[],
        ),
        case(
            json!({"op": "addCondArm", "nodeId": "cd-v", "testSource": "(:b data)",
                   "bodySource": "(wf/delay 9 {:id \"cd-b\"})"}),
            binding("cd-v"),
            &[],
            &[],
        ),
        case(
            json!({"op": "addCaseArm", "nodeId": "case-v", "matchValue": "b",
                   "bodySource": "(wf/delay 9 {:id \"case-b\"})"}),
            binding("case-v"),
            &[],
            &[],
        ),
        case(
            json!({"op": "addTryCatchArm", "nodeId": "tr-v", "condSource": "true",
                   "handlerSource": "4"}),
            binding("tr-v"),
            &[],
            &[],
        ),
        case(
            json!({"op": "updateWorkflowConfig", "description": "Desc"}),
            config.clone(),
            &[],
            &[],
        ),
        case(
            json!({"op": "upsertSchemaField", "target": "inputs", "fieldName": "url",
                   "field": {"type": "string"}}),
            config.clone(),
            &[],
            &[],
        ),
        case(
            json!({"op": "deleteSchemaField", "target": "state", "fieldName": "stage"}),
            config.clone(),
            &[],
            &[],
        ),
        case(
            json!({"op": "upsertVariable", "name": "v1",
                   "variable": {"type": "string", "value": "b"}}),
            config.clone(),
            &[],
            &[],
        ),
        case(
            json!({"op": "deleteVariable", "name": "v0"}),
            config.clone(),
            &[],
            &[],
        ),
        case(
            json!({"op": "upsertHelper", "name": "add-two", "params": ["n"],
                   "bodySource": "(+ n 2)"}),
            from("(+ n 1))", ";; Entry point."),
            &[],
            &[],
        ),
        case(
            json!({"op": "deleteHelper", "name": "add-one"}),
            from("\"a\"}}})", ";; Entry point."),
            &["Adds one."],
            &[],
        ),
        case(
            json!({"op": "setStepName", "stepId": "ag", "name": "Call"}),
            binding("ag"),
            &[],
            &[],
        ),
        case(
            json!({"op": "setBreakpoint", "stepId": "ag", "breakpoint": true}),
            binding("ag"),
            &[],
            &[],
        ),
        case(
            json!({"op": "setTimeoutMs", "stepId": "ag", "timeoutMs": 5000}),
            binding("ag"),
            &[],
            &[],
        ),
        case(
            json!({"op": "insertAfter", "afterStepId": "x", "bindingName": "z",
                   "exprSource": "2"}),
            from("x 10", ";; ag note"),
            &[],
            &[],
        ),
        case(
            json!({"op": "deleteStep", "stepId": "lg-1"}),
            from("(wf/delay 100 {:id \"dl-1\"})", ";; st note"),
            &["lg note"],
            &[],
        ),
        case(
            json!({"op": "setNote", "nodeId": "ag", "text": "Calls the URL.\nTwice."}),
            binding("ag"),
            &["ag note"],
            &["Calls the URL.", "Twice."],
        ),
        case(
            json!({"op": "setNote", "nodeId": "x", "text": null}),
            binding("x"),
            &["x note"],
            &[],
        ),
        case(
            json!({"op": "setNote", "nodeId": "start", "text": "Rewritten."}),
            "Inspector workflow.".to_string(),
            &["Inspector workflow."],
            &["Rewritten."],
        ),
        case(
            json!({"op": "setNote", "nodeId": "helper:add-one", "text": "Plus one."}),
            "Adds one.".to_string(),
            &["Adds one."],
            &["Plus one."],
        ),
        case(
            json!({"op": "setNote", "nodeId": "wh-dl", "text": "Waits."}),
            binding("wh"),
            &[],
            &["Waits."],
        ),
    ];
    for c in &cases {
        check(RICH, c);
    }
}

#[test]
fn unwrap_moves_the_container_note_onto_what_takes_its_place() {
    let src = r#"(ns demo.unwrap
  (:require [runtara.core :as wf]))

(defn run [data]
  (let [r ;; The branch.
          (if (:flag data)
            ;; The delay.
            (wf/delay 1 {:id "d1"})
            (wf/delay 2 {:id "d2"}))]
    r))"#;
    let wf = parse(src);
    let if_node = project_flow_graph(&wf, None)
        .nodes
        .into_iter()
        .find(|n| n.kind == FlowNodeKind::If)
        .unwrap();
    let (out, _) = apply_ui_edit_with_outcome(
        src,
        UiEdit::UnwrapContainer {
            node_id: if_node.id,
            keep_slot: None,
        },
    )
    .unwrap();
    let wf = parse(&out);
    assert_eq!(
        wf.note_at(out.find("(wf/delay 1").unwrap()),
        Some("The branch.\n\nThe delay."),
        "{out}"
    );
}

#[test]
fn a_splice_leaves_layout_and_comments_outside_the_edit_alone() {
    // Hand layout the formatter would change, everywhere but the edited step.
    let src = r#"(ns demo.layout (:require [runtara.core :as wf]))

(defn run [data]
  (let [a   1     ; spaced out
        b (wf/delay   5 {:id "b"})
        c 3]
    {:a a,  :c c}))"#;
    let edit: UiEdit =
        serde_json::from_value(json!({"op": "updateStepConfig", "nodeId": "b", "durationMs": "6"}))
            .unwrap();
    let (out, outcome) = apply_ui_edit_with_outcome(src, edit).unwrap();
    assert_eq!(outcome, SpliceOutcome::Spliced);
    assert_eq!(
        out,
        src.replace("(wf/delay   5 {:id \"b\"})", "(wf/delay 6 {:id \"b\"})"),
    );
}

/// `src` with a numbered comment line above every line, at that line's indent.
fn comment_every_line(src: &str) -> String {
    let mut out = String::new();
    for (i, line) in src.lines().enumerate() {
        if !line.trim().is_empty() {
            let indent = line.len() - line.trim_start().len();
            out.push_str(&" ".repeat(indent));
            out.push_str(&format!(";; c{i}\n"));
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

#[test]
fn corpus_with_a_comment_above_every_line_keeps_them_all() {
    for entry in super::tests::CORPUS {
        let src = comment_every_line(entry.lisp);
        let wf = parse_workflow(&src).unwrap_or_else(|d| panic!("{}: {d}\n{src}", entry.name));
        assert_eq!(comment_texts(&src), note_lines(&wf), "{}", entry.name);

        let once = format_workflow(&wf);
        let reparsed = parse(&once);
        assert_eq!(
            note_lines(&wf),
            note_lines(&reparsed),
            "{}:\n{once}",
            entry.name
        );
        assert_eq!(
            once,
            format_workflow(&reparsed),
            "{}: not idempotent",
            entry.name
        );

        // The commented source and the plain one are the same workflow.
        let plain = parse(entry.lisp);
        let mut stripped = reparsed.clone();
        stripped.note = None;
        stripped.notes.clear();
        assert_eq!(
            format_workflow(&stripped),
            format_workflow(&plain),
            "{}",
            entry.name
        );
    }
}

#[test]
fn wrap_in_split_writes_mapv_or_map_indexed() {
    let wrap = |extra: serde_json::Value| {
        let mut edit = serde_json::json!({
            "op": "wrapInSplit", "nodeId": "ag", "collectionSource": "(:items data)"
        });
        edit.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let edit: UiEdit = serde_json::from_value(edit).unwrap();
        apply_ui_edit_with_outcome(RICH, edit).unwrap().0
    };
    let out = wrap(serde_json::json!({}));
    assert!(out.contains("ag (mapv (fn [item]"), "{out}");
    assert!(!out.contains("wf/split"), "{out}");
    let out = wrap(serde_json::json!({"indexVar": "i"}));
    assert!(out.contains("ag (map-indexed (fn [i item]"), "{out}");
}

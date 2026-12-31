// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Comments as notes.
//!
//! Brought from `lisp/notes_tests.rs` in Runtara, without the tests of visual edits.

use runtara_lisp::lexer::tokenize_with_comments;

use crate::format::format_workflow;
use crate::parse_workflow;
use runtara_lisp::ast::LispWorkflow;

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
        _ (wf/log :info "fetched") ; logged fetch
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
        ag ^{:timeout-ms 1000} (http/http-request {:url (:url data)})
        ;; ai note
        ai (wf/ai-agent {:id "ai-1" :system "sys" :user "usr"})
        ;; emb note
        emb ^{:id "emb-1"} (child-a/run {:v 1})
        ;; dl note
        dl ^{:id "dl-1"} (wf/delay 100)
        ;; lg note
        lg ^{:id "lg-1"} (wf/log :info "hi")
        ;; st note
        st ^{:id "st-1"} (wf/set-state {:stage "a"})
        ;; ws note
        ws ^{:id "ws-1"} (wf/wait-for-signal)
        ;; wi note
        wi ^{:id "wi-1"} (wf/wait-for-instances [(:id data)])
        ;; sp note
        sp (mapv (fn [item]
                   ;; sp body note
                   ^{:id "sp-http"} (http/http-request {:url item}))
                 (:items data))
        ;; wh note
        wh ^{:id "wh-1"} (loop [p nil i 0] (if (and (< i 10) (< i 2)) (recur ^{:id "wh-dl"} (wf/delay 10) (inc i)) p))
        ;; if-v note
        if-v (if (:flag data)
               ;; then note
               ^{:id "if-then"} (wf/delay 1)
               ;; else note
               ^{:id "if-else"} (wf/delay 2))
        ;; case-v note
        case-v (case (:k data)
                 ;; arm a note
                 :a ^{:id "case-a"} (wf/delay 3)
                 ^{:id "case-e"} (wf/delay 4))
        ;; cd-v note
        cd-v (cond (:a data) ^{:id "cd-a"} (wf/delay 5) :else ^{:id "cd-e"} (wf/delay 6))
        ;; tr-v note
        tr-v (try (fn [] ^{:id "tr-body"} (wf/delay 7)) (fn [err] (cond (= (:code err) "X") 2 :else 3)))
        ;; par-v note
        par-v (let [b1 (future ^{:id "p1"} (wf/delay 8)) b2 (future 2)] {:b1 @b1 :b2 @b2})]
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
    for entry in crate::corpus::CORPUS {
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
fn group_d_notes_for_loop_futures_config_and_inline_comments() {
    // Trailing inline comment does not merge with a line-start comment on the next line.
    let src = r#"(ns workflow.inline-notes)

(defn run [data]
  (let [a 1 ; about a
        ;; about b
        b 2]
    (+ a b)))
"#;
    let (_, comments) = runtara_lisp::lexer::tokenize_with_comments(src).unwrap();
    let runs = crate::notes::group_runs(&comments);
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert_eq!(runs[0].text, "about a");
    assert_eq!(runs[1].text, "about b");

    // Notes above loop bindings and future bindings stay attached above their binding.
    let src = r#"(ns workflow.loop-future-notes
  (:require [store :as store]))

(defn run [data]
  (let [;; fetch order
        a (future (store/get {:id 1}))
        ;; loop counter
        res (loop [;; starting index
                   i 0]
              (if (< i 1)
                (recur (inc i))
                @a))]
    res))
"#;
    let wf = parse(src);
    let formatted = format_workflow(&wf);
    assert!(
        formatted.contains(";; fetch order\n        a (future"),
        "{formatted}"
    );
    assert!(
        formatted.contains(";; starting index\n                   i 0"),
        "{formatted}"
    );
    assert_eq!(format_workflow(&parse(&formatted)), formatted);

    // Comment inside `(def config ...)` is not hijacked into `:visible-when`.
    let src = r#"(ns workflow.config-notes)

(def config
  {;; input section
   :inputs {:a {:type :string}
            :b {:type :string :visible-when (fn [f] (= (:a f) "x"))}}})

(defn run [data] data)
"#;
    let wf = parse(src);
    let formatted = format_workflow(&wf);
    assert!(
        !formatted.contains(":visible-when (fn [f] ;;"),
        "{formatted}"
    );
    assert!(formatted.contains(";; input section"), "{formatted}");

    // Comments inside sugar forms stay attached to their inner bindings rather than hoisting
    // above the outer sugar form, and remain stable across re-formatting.
    let src = r#"(ns workflow.sugar-notes
  (:require [store :as store]))

(defn run [data]
  (when (:ok data)
    (let [;; fetch order
          a (store/get {:id 1})
          ;; reserve stock
          b (store/reserve {:sku (:sku a)})]
      b)))
"#;
    let wf = parse(src);
    let formatted = format_workflow(&wf);
    assert!(
        formatted.contains(";; fetch order\n          a (store/get {:id 1})"),
        "{formatted}"
    );
    assert!(
        formatted.contains(";; reserve stock\n          b (store/reserve {:sku (:sku a)})"),
        "{formatted}"
    );
    assert_eq!(format_workflow(&parse(&formatted)), formatted);
}

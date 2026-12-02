// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runtime step id → source position.
//!
//! Built from the flow projection, whose `runtime_step_id`s come from the
//! same assignment the lowering uses, so the map cannot drift from the step
//! ids a run reports.

use std::collections::BTreeMap;

use super::flow_projection::{FlowProjectionOptions, StepNaming, project_flow_graph_with_options};
use runtara_lisp::ast::LispWorkflow;
use runtara_lisp::span::SourceSpanView;

/// Map every runtime step id of `wf` (parsed from `source`) to the span of
/// the construct it runs, with 1-based start and end lines and columns.
/// Alternate ids a construct may run under map to the same span.
pub fn step_source_map(source: &str, wf: &LispWorkflow) -> BTreeMap<String, SourceSpanView> {
    step_source_map_named(source, wf, StepNaming::Manifest)
}

/// The projection whose nodes name their steps as `naming` says.
fn named(naming: StepNaming) -> FlowProjectionOptions {
    FlowProjectionOptions {
        step_naming: naming,
        ..FlowProjectionOptions::default()
    }
}

/// [`step_source_map`] for a run whose steps are named as `naming` says:
/// those of the lowering that compiled it.
pub fn step_source_map_named(
    source: &str,
    wf: &LispWorkflow,
    naming: StepNaming,
) -> BTreeMap<String, SourceSpanView> {
    let view = project_flow_graph_with_options(wf, Some(source), None, &named(naming));
    let mut map = BTreeMap::new();
    for node in view.nodes {
        if node.span.start == node.span.end {
            continue;
        }
        if let Some(id) = node.runtime_step_id {
            map.entry(id).or_insert(node.span);
        }
        for id in node.alt_runtime_step_ids {
            map.entry(id).or_insert(node.span);
        }
    }
    map
}

/// The author's note (the comment above it) of every runtime step id of
/// `wf` that has one.
pub fn step_notes(source: &str, wf: &LispWorkflow) -> BTreeMap<String, String> {
    step_notes_named(source, wf, StepNaming::Manifest)
}

/// [`step_notes`] for a run whose steps are named as `naming` says.
pub fn step_notes_named(
    source: &str,
    wf: &LispWorkflow,
    naming: StepNaming,
) -> BTreeMap<String, String> {
    let view = project_flow_graph_with_options(wf, Some(source), None, &named(naming));
    let mut map = BTreeMap::new();
    for node in view.nodes {
        let Some(note) = node.note else { continue };
        if let Some(id) = node.runtime_step_id {
            map.entry(id).or_insert_with(|| note.clone());
        }
        for id in node.alt_runtime_step_ids {
            map.entry(id).or_insert_with(|| note.clone());
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_lisp_analysis::parse_workflow;

    #[test]
    fn steps_map_to_the_lines_of_their_bindings() {
        let src = "(ns demo.map\n  (:require [runtara.core :as wf]))\n\n(defn run [data]\n  (let [a (wf/delay 10)\n        b (wf/delay 20)]\n    {:ok true}))\n";
        let wf = parse_workflow(src).expect("parses");
        let map = step_source_map(src, &wf);
        assert!(!map.is_empty(), "{map:?}");
        let lines: Vec<usize> = map.values().map(|s| s.start_line).collect();
        assert!(lines.contains(&5), "{map:?}");
        assert!(lines.contains(&6), "{map:?}");
        for span in map.values() {
            assert!(span.end_line >= span.start_line);
        }
    }

    /// Compiled to a module a step is named as the compiler names it: a
    /// call with no name of its own is `Call:<n>`, and a conditional is no
    /// step.
    #[test]
    fn steps_of_a_module_are_named_as_the_compiler_names_them() {
        let src = "(ns demo.map\n  (:require [runtara.core :as wf]))\n\n(defn run [data]\n  (let [a (wf/delay 10)]\n    (if (:loud data)\n      (wf/log :info \"loud\")\n      (wf/log :info \"quiet\"))))\n";
        let wf = parse_workflow(src).expect("parses");
        let manifest = step_source_map(src, &wf);
        let module = step_source_map_named(src, &wf, StepNaming::Module);
        let lines = |map: &BTreeMap<String, SourceSpanView>| -> Vec<(String, usize)> {
            map.iter()
                .map(|(id, span)| (id.clone(), span.start_line))
                .collect()
        };
        assert_eq!(
            lines(&module),
            [
                ("Call:2".to_string(), 7),
                ("Call:3".to_string(), 8),
                ("a".to_string(), 5)
            ],
        );
        // The way in use names the same lines otherwise, and the conditional too.
        assert_eq!(manifest.get("a").map(|s| s.start_line), Some(5));
        assert!(
            manifest.keys().any(|id| id.starts_with("cond_")),
            "{manifest:?}"
        );
        assert!(!manifest.contains_key("Call:2"), "{manifest:?}");
        let noted = "(ns demo.notes\n  (:require [runtara.core :as wf]))\n\n(defn run [data]\n  (do\n    ;; Say so.\n    (wf/log :info \"hello\")\n    {:ok true}))\n";
        let wf = parse_workflow(noted).expect("parses");
        let notes = step_notes_named(noted, &wf, StepNaming::Module);
        assert_eq!(
            notes.get("Call:1").map(String::as_str),
            Some("Say so."),
            "{notes:?}"
        );
    }

    #[test]
    fn a_step_s_note_is_the_comment_above_it() {
        let src = "(ns demo.notes\n  (:require [runtara.core :as wf]))\n\n(defn run [data]\n  (let [;; Give the upstream a moment.\n        a (wf/delay 10)]\n    {:ok true}))\n";
        let wf = parse_workflow(src).expect("parses");
        let notes = step_notes(src, &wf);
        assert_eq!(
            notes.get("a").map(String::as_str),
            Some("Give the upstream a moment."),
            "{notes:?}"
        );
    }
}

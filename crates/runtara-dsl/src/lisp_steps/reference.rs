// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The reference an author of a workflow is given: what is Runtara's, then
//! the Runtara Lisp language's own.
//!
//! The language says what a file is, what a call is, and what is pure. What
//! there is to call, which settings a workflow has, and which tools work on a
//! source are Runtara's, and are said here.

/// What `:doc wf` shows: the steps the engine does itself.
pub fn core_namespace_doc() -> String {
    [
        "runtara.core — durable workflow primitives (bind each call in `let`, or give it `^{:id \"...\"}`).",
        "  Name every step before a long wait (a signal, a wait for instances, a delay of an hour or more): a parked run finds its steps' records by those names, and an unnamed step's changes when a step is added or removed above it (W083).",
        "  (wf/delay ms) — durable sleep",
        "  (wf/now) — epoch ms; (wf/rand) — double in [0,1); (wf/rand-int n) — long in [0,n); (wf/random-uuid) — recorded once, replayed on resume",
        "  ^{:id \"...\" :on-wait (fn [request] ...) :on-timeout (fn [] value)} (wf/wait-for-signal {:message \"...\" :response-schema {...} :timeout-ms ms}) — waits for an answer; with no answer by :timeout-ms it gives :on-timeout's value (without one it fails with WAIT_TIMEOUT)",
        "    :message (any expression, e.g. (str \"Number is \" n)) is what whoever answers is shown; :action {:key \"queue\" :correlation {...} :context {...}} files it in a queue with data for the answerer",
        "  ^{...} (wf/wait-for-instances ids)",
        "  (wf/get-state) / (wf/set-state {...}) — needs a :state schema in (def config ...)",
        "  (wf/log :info msg)",
        "  errors are the language's: (try (fn [] body) (fn [err] handler)) / (fail {:category :permanent :code \"...\" :message \"...\"})",
        "  see also `:doc time` (runtara.time) and `:doc math` (runtara.math)",
    ]
    .join("\n")
}

/// A namespace's description, by its name or the alias it usually has:
/// Runtara's own, or one of the language's.
pub fn namespace_doc(ns_or_alias: &str) -> Option<String> {
    if matches!(ns_or_alias, "wf" | super::CORE_NAMESPACE) {
        return Some(core_namespace_doc());
    }
    runtara_lisp::ast::builtin_namespace_doc(ns_or_alias)
}

/// The reference as Markdown.
pub fn language_reference() -> String {
    let mut out = String::from(
        "# Runtara workflows\n\n\
         A workflow is one source file in Runtara Lisp. Read it with read_source, change it \
         with edit_source (exact text replacement) or write_source, check it with check_only, \
         try an expression or a workflow's helpers with eval_repl, run it without effects with \
         dry_run, deploy it with \
         deploy_latest.\n\n\
         ## Settings\n\n\
         Beside the language's own keys, `(def config {...})` takes: `:execution-timeout-ms` \
         (time spent working, at most the server's limit, 1 hour by default; time parked in a \
         wait or a delay does not count), `:max-lifetime` (how long a run may last, waits \
         included, e.g. `\"3d\"`), `:durable`, `:on-upgrade` (`:skip`, `:run`, or `:pin`, \
         controlling how bulk run upgrades handle new side-effecting steps), and a `:state` \
         schema, written as `:inputs` is.\n\n\
         ## Steps\n\n\
         Every call is a durable step: an agent call `^{opts} (alias/capability {args})`, and \
         the `wf/` steps below, from `(:require [runtara.core :as wf])`. Agent options: \
         `:connection` (a connection id, or an input of type `:connection` such as \
         `(:api data)`), `:timeout-ms`, `:max-retries`, `:retry-delay-ms`, `:id`.\n\n\
         ## Agents\n\n\
         Require an agent by its id: `(:require [<agent-id> :as <alias>])`, then call \
         `(<alias>/<capability-id> {inputs} {opts})`. list_agents and get_capability give ids, \
         inputs and outputs; list_connections gives connection ids. A child workflow is \
         `(:require [workflow.<workflow-id> :as child])` and `(child/run {inputs})`.\n\n\
         A run is bounded by `:max-lifetime` (`\"30d\"`). State that outlives a loop's pass is \
         `wf/set-state`.\n\n\
         ## wf\n\n```\n",
    );
    out.push_str(&core_namespace_doc());
    out.push_str("\n```\n\n");
    out.push_str(&runtara_lisp_analysis::language_reference());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reference_has_runtara_s_part_and_the_language_s() {
        let text = language_reference();
        assert!(text.contains("edit_source"));
        assert!(text.contains("runtara.core — durable workflow primitives"));
        assert!(text.contains(":max-lifetime"));
        assert!(text.ends_with(&runtara_lisp_analysis::language_reference()));
        assert!(text.contains("runtara.time"));
    }

    #[test]
    fn a_namespace_is_described_whoever_s_it_is() {
        assert!(namespace_doc("wf").unwrap().contains("wf/delay"));
        assert!(namespace_doc("runtara.core").is_some());
        assert!(namespace_doc("time").unwrap().contains("runtara.time"));
        assert!(namespace_doc("nowhere").is_none());
    }
}

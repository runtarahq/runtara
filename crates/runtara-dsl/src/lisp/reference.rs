// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The language reference given to workflow authors (the MCP server's
//! `get_workflow_authoring_schema`): the shape of a workflow file, the pure
//! core, the built-in namespaces (the same text as the REPL's `:doc`), and
//! the agent `require` convention.

use super::ast::builtin_namespace_doc;

/// Pure core functions callable without a namespace.
pub const CORE_FUNCTIONS: &[&str] = &[
    "not",
    "=",
    "not=",
    "<",
    "<=",
    ">",
    ">=",
    "str",
    "contains?",
    "empty?",
    "count",
    "some?",
    "nil?",
    "get",
    "get-in",
    "parse-long",
    "parse-double",
    "parse-boolean",
    "boolean",
    "string?",
    "number?",
    "boolean?",
    "map?",
    "vector?",
    "assoc",
    "assoc-in",
    "dissoc",
    "merge",
    "select-keys",
    "conj",
    "concat",
    "keys",
    "vals",
    "last",
    "rest",
    "nth",
    "take",
    "drop",
    "distinct",
    "reverse",
    "flatten",
    "range",
    "subs",
    "compare",
    "==",
    "pr-str",
    "set?",
    "coll?",
    "integer?",
    "int?",
    "double?",
    "+",
    "-",
    "*",
    "/",
    "quot",
    "mod",
    "rem",
    "inc",
    "dec",
    "min",
    "max",
    "abs",
    "zero?",
    "pos?",
    "neg?",
    "even?",
    "odd?",
    "int",
    "double",
];

/// `runtara.string` functions (alias `str`).
pub const STRING_FUNCTIONS: &[&str] = &[
    "starts-with?",
    "ends-with?",
    "includes?",
    "trim",
    "lower-case",
    "upper-case",
    "join",
    "split",
    "replace",
    "blank?",
];

/// Special forms and higher-order pure forms.
pub const SPECIAL_FORMS: &[&str] = &[
    "let",
    "do",
    "if",
    "and",
    "or",
    "when",
    "if-let",
    "when-let",
    "first",
    "second",
    "update",
    "update-in",
    "->",
    "->>",
    "some->",
    "some->>",
    "cond->",
    "cond->>",
    "case",
    "cond",
    "filter",
    "group-by",
    "mapv",
    "map-indexed",
    "mapcat",
    "some",
    "every?",
    "sort-by",
    "reduce",
    "vec",
    "map",
    "remove",
    "keep",
    "sort",
    "into",
    "set",
    "zipmap",
    "frequencies",
    "merge-with",
    "reduce-kv",
    "identity",
    "name",
    "keyword",
    "when-not",
    "if-not",
    "not-empty",
    "pmap",
    "loop",
    "recur",
    "future",
    "deref",
];

/// A complete workflow, valid against an empty agent catalog except for the
/// agent it calls.
pub const EXAMPLE_WORKFLOW: &str = r#";; Fetch an order and report how many lines it has.
(ns workflow.order-lines
  (:require [runtara.core :as wf]
            [http :as http]))

(def config
  {:name "Order lines"
   :description "Fetch an order and count its lines"
   :execution-timeout-ms 60000
   :inputs {:orderId {:type :string :required true}
            :api {:type :connection :required true}}
   :outputs {:count {:type :integer}}})

(defn- line-count [order]
  (count (get order :lines [])))

(defn run [data]
  (let [;; One agent call is one durable step; its id is the binding name.
        order (http/http-request
                {:url (str "/orders/" (:orderId data)) :method "GET"}
                {:connection (:api data) :timeout-ms 10000})
        fetched-at (wf/now)]
    (wf/log :info (str "fetched at " fetched-at))
    {:count (line-count (:body order))}))
"#;

/// The reference as Markdown.
pub fn language_reference() -> String {
    let mut out = String::new();
    out.push_str(
        "# Runtara workflow language (DSL 4.0)\n\n\
         A workflow is one source file in Runtara Lisp. Read it with read_source, change it \
         with edit_source (exact text replacement) or write_source, check it with check_only, \
         try expressions with eval_repl, run it without effects with dry_run, deploy it with \
         deploy_latest.\n\n\
         ## File shape\n\n\
         - `(ns workflow.<name> (:require [runtara.core :as wf] [<agent> :as <alias>] ...))`\n\
         - `(def config {...})`: `:name`, `:description`, `:execution-timeout-ms` (time spent \
         working, at most the server's limit, 1 hour by default; time parked in a wait or a \
         delay does not count), `:max-lifetime` (how long a run may last, waits included, e.g. \
         `\"3d\"`), `:durable`, \
         `:inputs`/`:outputs`/`:state` schemas (`{:field {:type :string|:number|:integer|:boolean|:array|:object|:file|:connection :required true}}`), `:variables`.\n\
         - `(defn- helper [args] ...)`: pure file-local helpers.\n\
         - `(defn run [data] ...)` or `(defn run [data {:keys [variables]}] ...)`: the body; its value is the output.\n\
         - A comment (`;` to the end of the line) is a note on the construct below it.\n\n\
         ## Steps\n\n\
         Every effectful call is a durable step: an agent call `(alias/capability {args} {opts})`, \
         and the `wf/` primitives below. Bind each in a `let` (the binding name is the step id) or \
         give it `{:id \"...\"}`. Agent options: `:connection` (a connection id, or an input of \
         type `:connection` such as `(:api data)`), `:timeout-ms`, `:max-retries`, `:retry-delay-ms`, `:id`.\n\
         Effectful calls are not allowed in pure positions (conditions, `defn-` helpers, schema \
         predicates).\n\n\
         ## Agents\n\n\
         Require an agent by its id: `(:require [<agent-id> :as <alias>])`, then call \
         `(<alias>/<capability-id> {inputs} {opts})`. list_agents and get_capability give ids, \
         inputs and outputs; list_connections gives connection ids. A child workflow is \
         `(:require [workflow.<workflow-id> :as child])` and `(child/run {inputs})`.\n\n",
    );
    for ns in ["wf", "time", "math"] {
        if let Some(doc) = builtin_namespace_doc(ns) {
            out.push_str("## ");
            out.push_str(ns);
            out.push_str("\n\n```\n");
            out.push_str(&doc);
            out.push_str("\n```\n\n");
        }
    }
    out.push_str("## Pure core\n\n");
    out.push_str(&format!("Functions: {}\n\n", code_list(CORE_FUNCTIONS)));
    out.push_str(&format!(
        "`runtara.string` (`str/`): {}\n\n",
        code_list(STRING_FUNCTIONS)
    ));
    out.push_str(&format!("Forms: {}\n\n", code_list(SPECIAL_FORMS)));
    out.push_str(
        "Inline `(fn [...] ...)` is allowed only as a direct callback (`filter`, `map`, `mapv`, \
         `reduce`, `pmap`, `wf/try`, ...); its parameters may \
         destructure like `let` (`(fn [{:keys [id]}] ...)`, `:as`). `map` takes one collection \
         and gives a vector, as every sequence function does. There is no `atom`: use `reduce` or \
         `loop`/`recur`, and `wf/set-state`.\n\n\
         A step per item is `mapv`, `map-indexed` or `pmap` over an `fn` that calls an agent, \
         with options as reader metadata (`^{:parallelism 4} (pmap (fn [x] ...) xs)`). A \
         `loop` must call an agent or wait in its body, and `recur` only in tail position; a \
         run is bounded by `:max-lifetime` in `config` (`\"30d\"`). Parallel work is \
         `(let [a (future ...) b (future ...)] {:a @a :b @b})`: the futures of one `let` run \
         together, each read with `@`.\n\n\
         Some expressions are \
         refused: NaN, sequence functions on strings. `/` gives a decimal when it does not come out even (`(/ 10 4)` is `2.5`). Every sequence is a vector: `map`, `filter`, `range`, `keys` and the rest give vectors. A keyword is its string: \
         `:paid` is `\"paid\"`, so `(= (:status x) :paid)` and `(get x \"id\")` both work on \
         input, step results and state. Numbers compare by value (`(= 1 1.0)` is true), and `contains?` on a vector checks an index: \
         use a set `#{...}` for membership.\n\n",
    );
    out.push_str("## Example\n\n```lisp\n");
    out.push_str(EXAMPLE_WORKFLOW);
    out.push_str("```\n");
    out
}

fn code_list(items: &[&str]) -> String {
    items
        .iter()
        .map(|s| format!("`{s}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lisp::ast::PureOp;
    use crate::lisp::{parse_workflow, validate_workflow};

    #[test]
    fn every_listed_function_is_one_the_language_has() {
        for sym in CORE_FUNCTIONS {
            assert!(PureOp::parse_core_symbol(sym).is_some(), "{sym}");
        }
        for member in STRING_FUNCTIONS {
            assert!(PureOp::parse_string_op(member).is_some(), "str/{member}");
        }
    }

    #[test]
    fn the_example_parses_and_its_only_complaint_is_the_unknown_agent() {
        let wf = parse_workflow(EXAMPLE_WORKFLOW).expect("the example parses");
        let diags = validate_workflow(&wf, None);
        assert!(
            diags
                .iter()
                .all(|d| d.severity != crate::lisp::DiagnosticSeverity::Error),
            "{diags:?}"
        );
    }

    #[test]
    fn the_reference_carries_the_builtin_docs() {
        let text = language_reference();
        assert!(text.contains("runtara.core — durable workflow primitives"));
        assert!(text.contains("runtara.time"));
        assert!(text.contains("runtara.math"));
    }
}

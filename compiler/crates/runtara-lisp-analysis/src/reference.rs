// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The language reference given to workflow authors: the shape of a workflow file, the pure
//! core, and the built-in namespaces (the same text as `:doc`).

use runtara_lisp::ast::builtin_namespace_doc;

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
    "first",
    "second",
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
    "name",
    "keyword",
    "set",
    "vec",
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
    "fail",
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
    "chars",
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
    "map",
    "remove",
    "keep",
    "sort",
    "into",
    "zipmap",
    "frequencies",
    "merge-with",
    "reduce-kv",
    "identity",
    "when-not",
    "if-not",
    "not-empty",
    "pmap",
    "loop",
    "recur",
    "future",
    "deref",
    "try",
];

/// A complete workflow. Its two effects, `store/get-order` and `clock/now`, are an
/// embedder's to declare.
pub const EXAMPLE_WORKFLOW: &str = r#";; Fetch an order and report how many lines it has.
(ns workflow.order-lines
  (:require [store :as store]
            [clock :as clock]))

(def config
  {:name "Order lines"
   :description "Fetch an order and count its lines"
   :inputs {:orderId {:type :string :required true}}
   :outputs {:count {:type :integer}}})

(defn- line-count [order]
  (count (get order :lines [])))

(defn run [data]
  (let [;; One call of an effect is one step; its id is the binding's name.
        order (try
                (fn [] ^{:timeout-ms 10000} (store/get-order {:id (:orderId data)}))
                (fn [err] (fail {:code "NO_ORDER" :message (:message err)})))
        fetched-at (clock/now)]
    {:count (line-count order)
     :fetchedAt fetched-at}))
"#;

/// The reference as Markdown.
pub fn language_reference() -> String {
    let mut out = String::new();
    out.push_str(
        "# Runtara Lisp\n\n\
         A workflow is one source file.\n\n\
         ## File shape\n\n\
         - `(ns <name> (:require [<namespace> :as <alias>] ...))` (must be the first form). \
         Built-in pure namespaces (`runtara.string`, `runtara.math`, `runtara.time`) may be \
         required under an alias (e.g. `[runtara.string :as str]`) or called by their full \
         `runtara.*` name.\n\
         - `(def config {...})`: `:name`, `:description`, `:inputs` and `:outputs` schemas \
         (`{:field {:type :string|:number|:integer|:boolean|:array|:object|:file|:connection :required true}}`, \
         with optional pure `:visible-when` and `:required-when` `(fn [form] ...)` predicates), \
         `:variables`. Any other key is a setting of whatever runs the workflow, kept as written.\n\
         - `(defn- helper [args] ...)`: pure file-local helpers. A parameter may destructure \
         as a `let` binding does.\n\
         - `(defn run [data] ...)` (with `_`, an identifier, or `{:keys [...] :or {...}}` for input, \
         and an optional second context parameter `ctx` or `{:keys [variables run]}`): the body; \
         its value is the output.\n\
         - A comment (`;` to the end of the line) is a note on the construct below it.\n\n\
         ## Effects\n\n\
         A program reaches the outside world only by calling an effect: \
         `^{options}? (<alias>/<member> args...)`, from a namespace the file requires. Which \
         effects exist, and what each takes, is declared by whatever runs the workflow; the \
         language itself has none.\n\n\
         - Each call is a step. Its id is the name it is bound to in a `let`, or `:id` in its `^{...}` metadata.\n\
         - Step options are always written as prefix reader metadata `^{...}` before the call: \
         `:id` and `:name` name the step, and every other option (`:timeout-ms`, embedder form \
         options) is passed on. Every argument inside `(<alias>/<member> args...)` is an argument \
         to the effect, including zero-argument calls (`^{:id \"t\"} (clock/now)`) and positional \
         calls whose last argument is a map (`^{:id \"post\"} (http/post url {:a 1})`).\n\
         - An effect that declares positional inputs takes them in order, `(ns/member a b)`; one \
         that declares none takes one map of inputs, `(ns/member {:k v})`. An embedder's form \
         may also take `(fn [...] ...)` as an argument or option.\n\
         - A call may stand wherever a value does, a condition included, except in a pure \
         position: a `defn-` helper, a schema predicate, an `:or` default, and the function of \
         a collection form that is no step (`filter`, `reduce`, ...).\n\
         - Metadata may be written on a step inside a threading form: \
         `(-> order ^{:id \"save\"} (store/put))`.\n\n\
         ## Errors\n\n\
         `(try (fn [] body) (fn [err] handler))` gives the body's value, or the handler's when \
         the body fails, with the error bound (optionally destructured). `(fail error)` raises \
         `error`, any value; a handler passes an error on by calling it. Both `try` and `fail` \
         work in effectful and pure positions alike (including `defn-` helpers, callbacks, and \
         `:or` defaults).\n\n",
    );
    for ns in ["str", "time", "math"] {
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
    out.push_str(&format!("Forms: {}\n\n", code_list(SPECIAL_FORMS)));
    out.push_str(
        "Inline `(fn [...] ...)` and anonymous `#(...)` (`%`, `%1`, `%2`, ...) are allowed as \
         direct callbacks (`filter`, `map`, `mapv`, `reduce`, `pmap`, `try`, ...), as schema \
         `:visible-when`/`:required-when` predicates, and as arguments or options to an \
         embedder's forms; `fn` parameters may destructure like `let` (`(fn [{:keys [id]}] ...)`, \
         `:as`). Point-free callbacks are also accepted: keywords (`:id`), set literals \
         (`#{\"a\" \"b\"}`), `defn-` helper names, and unary or binary core and built-in \
         operators. `map` takes one collection and gives a vector, as every sequence function \
         does. `sort` and `sort-by` take a comparator: `<`, `>`, `compare`, a helper's name or \
         `(fn [a b] ...)`, which gives a number, negative when `a` goes first, or a truth value, \
         true when it does; the sort is stable. A key of a map literal may be computed, \
         `{(:id x) x}`; one written as a constant is a keyword or a string. `case` matches \
         literal constants and takes an optional bare trailing default (never `:else`); `cond` \
         evaluates boolean tests in order with an optional `:else` arm. There is no `atom`: use \
         `reduce` or `loop`/`recur`.\n\n\
         A step per item is `mapv`, `map-indexed` or `pmap` over an `fn` that calls an effect, \
         with options as prefix reader metadata (`^{:id \"...\" :name \"...\" :parallelism 4 :timeout-ms 5000} (pmap (fn [x] ...) xs)`). \
         `(loop [pattern init ...] body)` runs its body until a tail of it is not a `recur`; \
         loop bindings may destructure (including `:as` and `:or`), and `recur` gives each binding its next \
         value in tail position only. A `loop` that calls an effect is a step and takes metadata \
         options (`:id`, `:name`, `:timeout-ms`); one that calls none is a pure expression, \
         allowed in a helper and in a callback, and takes no metadata: a `loop` or mapping form \
         that calls no effect is no step. Nothing limits how long \
         a loop runs. There is no recursion. Parallel work is \
         `(let [a ^{:id \"...\"} (future ...) b (future ...)] {:a @a :b @b})`: the futures of one `let` run \
         together, each read with `@`, where its failure is raised. A failure no `@` raised \
         fails its `let` when the `let` ends. A future that is one step is that step, and takes one \
         `:id`: on the `future` or on the step, not both.\n\n\
         Literals include arbitrary-precision integers (`1N`) and regex literals (`#\"...\"`, \
         accepted only as the delimiter of `str/split`). Some expressions are refused: NaN, \
         sequence functions on strings (use `str/chars` to iterate characters). `/` gives a \
         decimal when it does not come out even (`(/ 10 4)` is `2.5`). Every sequence is a \
         vector: `map`, `filter`, `range`, `keys` and the rest give vectors. A keyword is its \
         string: `:paid` is `\"paid\"`, so `(= (:status x) :paid)` and `(get x \"id\")` both \
         work on input and step results. Numbers compare by value (`(= 1 1.0)` is true), and \
         `contains?` on a vector checks an index: use a set `#{...}` for membership.\n\n",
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
    use crate::{parse_workflow, validate_workflow};
    use runtara_lisp::ast::PureOp;

    #[test]
    fn every_listed_function_is_one_the_language_has() {
        for sym in CORE_FUNCTIONS {
            assert!(PureOp::parse_core_symbol(sym).is_some(), "{sym}");
        }
        for member in STRING_FUNCTIONS {
            assert!(PureOp::parse_string_op(member).is_some(), "str/{member}");
        }
        // Reverse direction: every core and built-in PureOp must appear in the reference lists.
        for &pure_op in PureOp::ALL {
            if let Some((kind, member)) = pure_op.namespaced_member() {
                let alias = match kind {
                    runtara_lisp::ast::RequireKind::RuntaraString => {
                        assert!(
                            STRING_FUNCTIONS.contains(&member),
                            "str/{member} missing from STRING_FUNCTIONS"
                        );
                        "str"
                    }
                    runtara_lisp::ast::RequireKind::RuntaraMath => "math",
                    runtara_lisp::ast::RequireKind::RuntaraTime => "time",
                    runtara_lisp::ast::RequireKind::Effects => continue,
                };
                let doc = builtin_namespace_doc(alias).expect("builtin doc");
                let call = format!("{alias}/{member}");
                assert!(doc.contains(&call), "{call} missing from builtin doc");
            } else if PureOp::parse_core_symbol(pure_op.as_symbol()).is_some() {
                assert!(
                    CORE_FUNCTIONS.contains(&pure_op.as_symbol()),
                    "{} missing from CORE_FUNCTIONS",
                    pure_op.as_symbol()
                );
            }
        }
    }

    #[test]
    fn the_example_parses_and_validates_with_no_declarations() {
        let wf = parse_workflow(EXAMPLE_WORKFLOW).expect("the example parses");
        let diags = validate_workflow(&wf, None);
        assert!(
            diags
                .iter()
                .all(|d| d.severity != runtara_lisp::DiagnosticSeverity::Error),
            "{diags:?}"
        );
    }

    #[test]
    fn the_reference_carries_the_builtin_docs() {
        let text = language_reference();
        assert!(text.contains("`(fail error)` raises"));
        assert!(text.contains("runtara.string"));
        assert!(text.contains("(str/split"));
        assert!(text.contains("runtara.time"));
        assert!(text.contains("runtara.math"));
        assert!(text.contains("`try`"));
        assert!(text.contains("`fail`"));
        assert!(text.contains("#(...)"));
        assert!(text.contains("1N"));
        assert!(!text.contains("Java"));
        let str_doc = builtin_namespace_doc("str").unwrap();
        assert_eq!(
            builtin_namespace_doc("runtara.string"),
            Some(str_doc.clone())
        );
        for member in STRING_FUNCTIONS {
            assert!(
                str_doc.contains(&format!("str/{member}")),
                "{member}: {str_doc}"
            );
        }
    }
}

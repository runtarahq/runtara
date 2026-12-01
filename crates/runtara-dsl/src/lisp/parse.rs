// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Typed parser lowering standard S-expressions into the Runtara AST.
//!
//! Accepts `.rt` workflows:
//! ```lisp
//! (ns orders.process
//!   (:require [runtara.core :as wf]
//!             [common.utils :as utils]))
//!
//! (def config {:name "Process Order" :inputs {:orderId {:type :string :required true}}})
//!
//! (defn run [{:keys [data]}]
//!   {:id (utils/uuid) :orderId (:orderId data)})
//! ```

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::num::{NonZeroU32, NonZeroU64};

use serde_json::Value;

use crate::{ErrorCategory, ErrorSeverity, LabelConcurrency, WaitForInstancesMode};

use super::ast::*;
use super::sexpr::{SExpr, parse_many_sexprs, parse_many_sexprs_with_comments, parse_single_sexpr};
use super::span::{Diagnostic, Span, Spanned};

const DEFAULT_RATE_LIMIT_BUDGET_MS: u64 = 60_000;

thread_local! {
    static ACTIVE_REQUIRES: RefCell<Vec<RequireSpec>> = const { RefCell::new(Vec::new()) };
    static ACTIVE_HELPERS: RefCell<Vec<LispHelper>> = const { RefCell::new(Vec::new()) };
    static CURRENT_HELPER: RefCell<Option<String>> = const { RefCell::new(None) };
    /// Sugar forms recorded while a workflow is parsed (`None` when not recording).
    static SURFACE: RefCell<Option<SurfaceForms>> = const { RefCell::new(None) };
    /// The binding counts of the `loop`s whose bodies are being parsed, innermost last.
    static LOOP_ARITIES: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    /// The futures of the `let`s being parsed, innermost last: each one's name and the
    /// binding of the group it belongs to.
    static FUTURES: RefCell<Vec<BTreeMap<String, String>>> = const { RefCell::new(Vec::new()) };

}

/// Run `f` recording every sugar form it lowers; returns them with `f`'s result.
pub(crate) fn recording_surface<T>(f: impl FnOnce() -> T) -> (T, SurfaceForms) {
    let prev = SURFACE.with(|c| c.replace(Some(SurfaceForms::default())));
    let out = f();
    let recorded = SURFACE.with(|c| c.replace(prev)).unwrap_or_default();
    (out, recorded)
}

/// List heads that are sugar: forms parsing rewrites into other forms. Callback combinators are
/// included because a point-free callback (`odd?`, `:k`, `#{..}`) is expanded into a `fn`.
pub(crate) const SUGAR_HEADS: &[&str] = &[
    "and",
    "or",
    "when",
    "when-not",
    "if-not",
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
    "vec",
    "map",
    "remove",
    "keep",
    "filter",
    "group-by",
    "mapv",
    "pmap",
    "map-indexed",
    "mapcat",
    "some",
    "every?",
    "sort-by",
    "sort",
    "reduce",
    "not-empty",
    "identity",
    "zipmap",
    "frequencies",
    "into",
    "set",
    "name",
    "keyword",
    "merge-with",
    "reduce-kv",
];

fn record_surface(sexpr: &Spanned<SExpr>, lowered: &Spanned<Expr>) {
    let SExpr::List(items) = &sexpr.node else {
        return;
    };
    let Some(SExpr::Symbol(head)) = items.first().map(|i| &i.node) else {
        return;
    };
    if !SUGAR_HEADS.contains(&head.as_str()) {
        return;
    }
    // A `mapv`/`pmap`/`map-indexed` over an effectful function is a split, which prints from
    // its fields (options as metadata), so one an edit made prints the same as one parsed.
    if matches!(lowered.node, Expr::Split(_)) {
        return;
    }
    SURFACE.with(|c| {
        if let Some(table) = c.borrow_mut().as_mut() {
            table
                .0
                .entry((lowered.span.start, lowered.span.end))
                .or_default()
                .push(SurfaceForm {
                    sexpr: sexpr.clone(),
                    expanded: lowered.node.clone(),
                });
        }
    });
}

fn with_helpers_and_current<T>(
    helpers: &[LispHelper],
    current_helper: Option<&str>,
    f: impl FnOnce() -> T,
) -> T {
    struct Guard(Vec<LispHelper>, Option<String>);
    impl Drop for Guard {
        fn drop(&mut self) {
            ACTIVE_HELPERS.with(|cell| {
                *cell.borrow_mut() = std::mem::take(&mut self.0);
            });
            CURRENT_HELPER.with(|cell| {
                *cell.borrow_mut() = self.1.take();
            });
        }
    }
    let prev_helpers = ACTIVE_HELPERS.with(|cell| cell.replace(helpers.to_vec()));
    let prev_cur = CURRENT_HELPER.with(|cell| cell.replace(current_helper.map(str::to_string)));
    let _guard = Guard(prev_helpers, prev_cur);
    f()
}

fn with_helpers<T>(f: impl FnOnce() -> T) -> T {
    with_helpers_and_current(&[], None, f)
}

fn lookup_helper(name: &str) -> Option<LispHelper> {
    ACTIVE_HELPERS.with(|cell| cell.borrow().iter().find(|h| h.name.node == name).cloned())
}

fn is_current_helper(name: &str) -> bool {
    CURRENT_HELPER.with(|cell| cell.borrow().as_deref() == Some(name))
}

fn default_expr_requires() -> Vec<RequireSpec> {
    RequireKind::BUILTINS
        .iter()
        .map(|(kind, namespace, alias)| RequireSpec {
            namespace: (*namespace).to_string(),
            alias: Some((*alias).to_string()),
            kind: *kind,
            span: Span::default(),
        })
        .collect()
}

fn with_requires<T>(requires: &[RequireSpec], f: impl FnOnce() -> T) -> T {
    struct Guard(Vec<RequireSpec>);
    impl Drop for Guard {
        fn drop(&mut self) {
            ACTIVE_REQUIRES.with(|cell| {
                *cell.borrow_mut() = std::mem::take(&mut self.0);
            });
        }
    }
    let prev = ACTIVE_REQUIRES.with(|cell| cell.replace(requires.to_vec()));
    let _guard = Guard(prev);
    f()
}

fn is_core_ns(ns_or_alias: &str) -> bool {
    if ns_or_alias == "runtara.core" {
        return true;
    }
    ACTIVE_REQUIRES.with(|cell| {
        cell.borrow()
            .iter()
            .any(|r| matches!(r.kind, RequireKind::Core) && r.alias.as_deref() == Some(ns_or_alias))
    })
}

/// The built-in pure namespace (`runtara.string`, `runtara.math`,
/// `runtara.time`) a call prefix refers to: its full name, or an alias it was
/// required under.
fn pure_ns_of(ns_or_alias: &str) -> Option<RequireKind> {
    let kind = RequireKind::for_namespace(ns_or_alias);
    if matches!(
        kind,
        RequireKind::RuntaraString | RequireKind::RuntaraMath | RequireKind::RuntaraTime
    ) {
        return Some(kind);
    }
    ACTIVE_REQUIRES.with(|cell| {
        cell.borrow()
            .iter()
            .find(|r| {
                matches!(
                    r.kind,
                    RequireKind::RuntaraString
                        | RequireKind::RuntaraMath
                        | RequireKind::RuntaraTime
                ) && r.alias.as_deref() == Some(ns_or_alias)
            })
            .map(|r| r.kind)
    })
}

/// The `runtara.time` / `runtara.math` spelling of a name models reach for
/// from `java.time`, `tick` or other math libraries.
fn pure_ns_member_hint(kind: RequireKind, member: &str) -> Option<&'static str> {
    Some(match (kind, member) {
        (RequireKind::RuntaraTime, "now" | "instant" | "today" | "current") => {
            "read the clock with `(wf/now)` (epoch milliseconds, recorded once and replayed)"
        }
        (
            RequireKind::RuntaraTime,
            "truncate" | "truncated-to" | "floor" | "start-of" | "beginning",
        ) => "use `(time/round ms unit :floor)`, e.g. `(time/round t :days :floor \"UTC\")`",
        (RequireKind::RuntaraTime, "ceil" | "end-of") => "use `(time/round ms unit :ceil)`",
        (RequireKind::RuntaraTime, "minus" | "subtract" | "add" | ">>" | "<<") => {
            "use `(time/plus ms n unit)` with a negative `n` to subtract"
        }
        (RequireKind::RuntaraTime, "diff" | "duration" | "until" | "since") => {
            "use `(time/between a b unit)`"
        }
        (
            RequireKind::RuntaraTime,
            "year" | "month" | "day" | "hour" | "minute" | "second" | "day-of-week" | "weekday"
            | "day-of-year",
        ) => "use `(time/field ms :<field>)`, e.g. `(time/field t :day-of-week)`",
        (RequireKind::RuntaraTime, "to-iso" | "iso" | "to-string" | "str") => {
            "use `(time/format-iso ms)` or `(time/format ms pattern zone)`"
        }
        (RequireKind::RuntaraTime, "from-iso" | "parse-iso" | "instant-of") => {
            "use `(time/parse s)`"
        }
        (RequireKind::RuntaraMath, "abs") => "`abs` is a core function: write `(abs x)`",
        (RequireKind::RuntaraMath, "max" | "min") => {
            "`max`/`min` are core functions: write `(max a b)`"
        }
        _ => return None,
    })
}

fn pure_ns_functions_hint(kind: RequireKind) -> &'static str {
    match kind {
        RequireKind::RuntaraString => {
            "supported `runtara.string` functions are `starts-with?`, `ends-with?`, `includes?`, `trim`, `lower-case`, `upper-case`, `join`, `split`, `replace`, and `blank?`"
        }
        RequireKind::RuntaraMath => {
            "supported `runtara.math` functions are `round`, `floor`, `ceil`, `pow`, and `sqrt`"
        }
        _ => {
            "supported `runtara.time` functions are `parse`, `format-iso`, `format`, `plus`, `between`, `round`, and `field` (instants are epoch milliseconds; read the clock with `(wf/now)`)"
        }
    }
}

fn lookup_required_agent(ns_or_alias: &str) -> Option<RequireSpec> {
    ACTIVE_REQUIRES.with(|cell| {
        cell.borrow()
            .iter()
            .find(|r| {
                matches!(r.kind, RequireKind::Agent)
                    && (r.alias.as_deref() == Some(ns_or_alias) || r.namespace == ns_or_alias)
            })
            .cloned()
    })
}

fn lookup_required_workflow(alias: &str) -> Option<RequireSpec> {
    ACTIVE_REQUIRES.with(|cell| {
        cell.borrow()
            .iter()
            .find(|r| {
                matches!(r.kind, RequireKind::Workflow { .. })
                    && (r.alias.as_deref() == Some(alias) || r.namespace == alias)
            })
            .cloned()
    })
}

/// Parse a complete workflow file (`(ns ...)`, optional `(def config ...)`, `(defn run ...)`).
pub fn parse_workflow(src: &str) -> Result<LispWorkflow, Diagnostic> {
    parse_workflow_with_notes(src).map(|(wf, _)| wf)
}

/// [`parse_workflow`], also returning where each note's comments are in `src` and what they
/// were attached to (for edits that splice text).
pub(crate) fn parse_workflow_with_notes(
    src: &str,
) -> Result<(LispWorkflow, Vec<super::notes::ResolvedRun>), Diagnostic> {
    let (forms, comments) = parse_many_sexprs_with_comments(src)?;
    let mut wf = parse_workflow_forms(&forms)?;
    if let Some(span) =
        super::kernel::future_read_under_a_condition(&super::kernel::expand(&wf.body))
    {
        return Err(Diagnostic::error(
            "L010",
            "a future read under a condition inside a value computed at once (a call's \
             argument, a map): Runtara would raise its error even when the condition does not \
             read it",
            span,
        )
        .with_hint("read it in a `let` under the condition: `(if c (let [v @f] (str v)) ...)`"));
    }
    let runs = super::notes::attach(&mut wf, &forms, &comments);
    Ok((wf, runs))
}

/// Parse a standalone pure/effectful expression (used by tests, UI edits, and form conditions).
/// Pre-binds `[runtara.core :as wf]` and `[runtara.string :as str]`.
pub fn parse_expr(src: &str) -> Result<Spanned<Expr>, Diagnostic> {
    let sexpr = parse_single_sexpr(src)?;
    let defaults = default_expr_requires();
    with_requires(&defaults, || lower_expr(&sexpr))
}

/// Parse a standalone expression with an active `:require` table (used by the REPL).
pub fn parse_expr_with_requires(
    src: &str,
    requires: &[RequireSpec],
) -> Result<Spanned<Expr>, Diagnostic> {
    let sexpr = parse_single_sexpr(src)?;
    with_requires(requires, || with_helpers(|| lower_expr(&sexpr)))
}

/// Parse an expression with active `:require` specs, `(defn- ...)` helpers, and optional current helper name.
pub(crate) fn parse_expr_with_requires_and_helpers(
    src: &str,
    requires: &[RequireSpec],
    helpers: &[LispHelper],
    current_helper: Option<&str>,
) -> Result<Spanned<Expr>, Diagnostic> {
    let sexpr = parse_single_sexpr(src)?;
    with_requires(requires, || {
        with_helpers_and_current(helpers, current_helper, || lower_expr(&sexpr))
    })
}

/// Parse one or more expressions (implicit `do`) with active `:require` specs,
/// `(defn- ...)` helpers, and optional current helper name.
pub(crate) fn parse_body_with_requires_and_helpers(
    src: &str,
    requires: &[RequireSpec],
    helpers: &[LispHelper],
    current_helper: Option<&str>,
) -> Result<Spanned<Expr>, Diagnostic> {
    let sexprs = parse_many_sexprs(src)?;
    if sexprs.is_empty() {
        return Err(Diagnostic::error(
            "L005",
            "expected at least one top-level form, found empty input",
            Span::new(0, 0, 1, 1),
        ));
    }
    with_requires(requires, || {
        with_helpers_and_current(helpers, current_helper, || lower_implicit_do(&sexprs))
    })
}

pub(crate) fn parse_let_pattern_str(
    src: &str,
    requires: &[RequireSpec],
    helpers: &[LispHelper],
) -> Result<LetPattern, Diagnostic> {
    let sexpr = parse_single_sexpr(src)?;
    with_requires(requires, || {
        with_helpers_and_current(helpers, None, || parse_let_pattern(&sexpr, "let"))
    })
}

pub(crate) fn parse_parallelism_str(src: &str) -> Result<Parallelism, Diagnostic> {
    let sexpr = parse_single_sexpr(src)?;
    parse_parallelism(&sexpr)
}

pub(crate) fn parse_child_version_str(src: &str) -> Result<LispChildVersion, Diagnostic> {
    let sexpr = parse_single_sexpr(src)?;
    parse_child_version(&sexpr)
}

pub(crate) fn parse_ident_str(src: &str, role: &str) -> Result<Spanned<String>, Diagnostic> {
    let sexpr = parse_single_sexpr(src)?;
    expect_ident(&sexpr, role)
}

pub(crate) fn parse_namespace_str(src: &str) -> Result<String, Diagnostic> {
    let sexpr = parse_single_sexpr(src)?;
    match &sexpr.node {
        SExpr::Symbol(s)
            if !s.is_empty()
                && !s.contains('/')
                && !s.starts_with('.')
                && !s.ends_with('.')
                && !s.contains("..") =>
        {
            Ok(s.clone())
        }
        _ => Err(Diagnostic::error(
            "L020",
            format!("expected a valid namespace symbol, got `{src}`"),
            sexpr.span,
        )),
    }
}

pub(crate) fn parse_run_data_param_str(
    src: &str,
    requires: &[RequireSpec],
    helpers: &[LispHelper],
) -> Result<DataParam, Diagnostic> {
    let sexpr = parse_single_sexpr(src)?;
    with_requires(requires, || {
        with_helpers_and_current(helpers, None, || match &sexpr.node {
            SExpr::Symbol(s) => {
                let ident = expect_ident(&sexpr, "run data parameter")?;
                if s == "_" {
                    Ok(DataParam::Wildcard)
                } else {
                    Ok(DataParam::Ident(ident.node))
                }
            }
            SExpr::Map(entries) => {
                let (keys, defaults) = parse_keys_destructuring(entries, sexpr.span)?;
                Ok(DataParam::Destructured {
                    keys: keys.into_iter().map(|k| k.node).collect(),
                    defaults,
                })
            }
            other => Err(Diagnostic::error(
                "L020",
                format!(
                    "`defn run` first parameter must be a symbol (e.g. `data`), `_`, or `{{:keys [...]}}`, got {}",
                    other.kind_name()
                ),
                sexpr.span,
            )),
        })
    })
}

pub(crate) fn parse_run_ctx_param_str(src: &str) -> Result<Option<CtxParam>, Diagnostic> {
    if src.trim().is_empty() {
        return Ok(None);
    }
    let sexpr = parse_single_sexpr(src)?;
    match &sexpr.node {
        SExpr::Symbol(s) => {
            let ident = expect_ident(&sexpr, "run context parameter")?;
            if s == "_" {
                Ok(None)
            } else {
                Ok(Some(CtxParam::Ident(ident.node)))
            }
        }
        SExpr::Map(entries) => {
            let (keys, defaults) = parse_keys_destructuring(entries, sexpr.span)?;
            if !defaults.is_empty() {
                return Err(Diagnostic::error(
                    "L023",
                    "`:or` defaults are not supported on the second context parameter of `defn run`",
                    sexpr.span,
                ));
            }
            for k in &keys {
                if !matches!(k.node.as_str(), "variables" | "run") {
                    return Err(Diagnostic::error(
                        "L020",
                        format!(
                            "unknown context key `{}` in `(defn run [data {{:keys [...]}}])`",
                            k.node
                        ),
                        k.span,
                    ));
                }
            }
            Ok(Some(CtxParam::Destructured(
                keys.into_iter().map(|k| k.node).collect(),
            )))
        }
        other => Err(Diagnostic::error(
            "L020",
            format!(
                "`defn run` second parameter must be `{{:keys [variables run]}}` or a symbol like `ctx`, got {}",
                other.kind_name()
            ),
            sexpr.span,
        )),
    }
}

pub(crate) fn parse_schema_condition_str(
    src: &str,
    requires: &[RequireSpec],
    helpers: &[LispHelper],
) -> Result<SchemaCondition, Diagnostic> {
    let sexpr = parse_single_sexpr(src)?;
    with_requires(requires, || {
        with_helpers_and_current(helpers, None, || {
            let is_fn_form = matches!(
                &sexpr.node,
                SExpr::List(items)
                    if matches!(items.first().map(|s| &s.node), Some(SExpr::Symbol(s)) if s == "fn")
            );
            if is_fn_form {
                let (mut params, body) =
                    parse_callback_fn(&sexpr, 1, 1, true, true, "schema condition")?;
                Ok(SchemaCondition {
                    param: params.remove(0),
                    body: Box::new(body),
                })
            } else {
                let body = lower_expr(&sexpr)?;
                if body.node.is_effectful() {
                    return Err(Diagnostic::error(
                        "L030",
                        "schema condition must be pure",
                        body.span,
                    ));
                }
                Ok(SchemaCondition {
                    param: Spanned::new("form".to_string(), Span::default()),
                    body: Box::new(body),
                })
            }
        })
    })
}

/// Parse a REPL `(require '[common.utils :as utils] ...)` or vector `[[common.utils :as utils]]`
/// into [`RequireSpec`] entries.
pub fn parse_require_specs(src: &str) -> Result<Vec<RequireSpec>, Diagnostic> {
    let sexpr = parse_single_sexpr(src)?;
    match &sexpr.node {
        SExpr::Vector(_) => parse_require_list(&sexpr),
        SExpr::List(items) => {
            if items.is_empty() || !matches!(&items[0].node, SExpr::Symbol(s) if s == "require") {
                return Err(Diagnostic::error(
                    "L023",
                    "expected `(require '[namespace :as alias] ...)`",
                    sexpr.span,
                ));
            }
            if items.len() < 2 {
                return Err(Diagnostic::error(
                    "L023",
                    "`require` expects at least one module spec vector `'[namespace :as alias]`",
                    sexpr.span,
                ));
            }
            let mut specs = Vec::with_capacity(items.len() - 1);
            let mut seen_names = HashSet::new();
            for item in &items[1..] {
                let unwrapped = match &item.node {
                    SExpr::Quote(inner) => inner.as_ref(),
                    _ => item,
                };
                let spec = parse_single_require_spec(unwrapped)?;
                if !seen_names.insert(spec.call_name().to_string()) {
                    return Err(Diagnostic::error(
                        "L012",
                        format!(
                            "duplicate require alias or namespace `{}`",
                            spec.call_name()
                        ),
                        spec.span,
                    ));
                }
                specs.push(spec);
            }
            Ok(specs)
        }
        _ => Err(Diagnostic::error(
            "L023",
            "expected `(require '[namespace :as alias] ...)`",
            sexpr.span,
        )),
    }
}

fn parse_workflow_forms(forms: &[Spanned<SExpr>]) -> Result<LispWorkflow, Diagnostic> {
    let full_span = forms
        .first()
        .map(|f| f.span.merge(forms.last().unwrap().span))
        .unwrap_or_default();

    let mut namespace: Option<String> = None;
    let mut ns_span = Span::default();
    let mut config_span: Option<Span> = None;
    let mut requires: Vec<RequireSpec> = Vec::new();
    let mut config_sexpr: Option<&Spanned<SExpr>> = None;
    let mut helper_forms: Vec<&Spanned<SExpr>> = Vec::new();
    let mut seen_helpers: HashSet<String> = HashSet::new();
    let mut run_form: Option<&Spanned<SExpr>> = None;

    for form in forms {
        let SExpr::List(items) = &form.node else {
            return Err(Diagnostic::error(
                "L020",
                format!(
                    "top-level workflow form must be a list (`ns`, `def config`, `defn-`, or `defn run`), got {}",
                    form.node.kind_name()
                ),
                form.span,
            ));
        };
        let Some(head) = items.first() else {
            return Err(Diagnostic::error(
                "L020",
                "empty top-level list `()`",
                form.span,
            ));
        };
        let SExpr::Symbol(sym) = &head.node else {
            return Err(Diagnostic::error(
                "L020",
                "expected top-level symbol (`ns`, `def`, `defn-`, or `defn`)",
                head.span,
            ));
        };

        match sym.as_str() {
            "ns" => {
                if namespace.is_some() {
                    return Err(Diagnostic::error(
                        "L020",
                        "duplicate `(ns ...)` declaration in workflow file",
                        form.span,
                    ));
                }
                let (ns_name, reqs) = parse_ns_form(items, form.span)?;
                ns_span = form.span;
                namespace = Some(ns_name);
                requires = reqs;
            }
            "def" => {
                if items.len() != 3 {
                    return Err(Diagnostic::error(
                        "L020",
                        "top-level `def` must be `(def config {...})`",
                        form.span,
                    ));
                }
                let var_name = expect_ident(&items[1], "config var name")?;
                if var_name.node != "config" {
                    return Err(Diagnostic::error(
                        "L010",
                        format!("unsupported top-level `(def {} ...)`", var_name.node),
                        var_name.span,
                    )
                    .with_hint("use `(def config {...})` for workflow metadata or `(let [...])` inside `(defn run ...)` for local bindings"));
                }
                if config_sexpr.is_some() {
                    return Err(Diagnostic::error(
                        "L020",
                        "duplicate `(def config ...)` declaration",
                        form.span,
                    ));
                }
                config_sexpr = Some(&items[2]);
                config_span = Some(form.span);
            }
            "defn-" => {
                if run_form.is_some() {
                    return Err(Diagnostic::error(
                        "L020",
                        "`(defn- ...)` helper must be defined before `(defn run ...)`",
                        form.span,
                    )
                    .with_hint("move `(defn- ...)` above `(defn run ...)`"));
                }
                if items.len() < 4 {
                    return Err(Diagnostic::error(
                        "L020",
                        "`defn-` expects `(defn- helper-name [params...] body)`",
                        form.span,
                    ));
                }
                let fn_name = expect_ident(&items[1], "helper name")?;
                if fn_name.node == "run" || fn_name.node == "config" {
                    return Err(Diagnostic::error(
                        "L020",
                        format!("helper name `{}` is reserved", fn_name.node),
                        fn_name.span,
                    ));
                }
                if !seen_helpers.insert(fn_name.node.clone()) {
                    return Err(Diagnostic::error(
                        "L012",
                        format!("duplicate helper `(defn- {} ...)`", fn_name.node),
                        fn_name.span,
                    ));
                }
                helper_forms.push(form);
            }
            "defn" => {
                if items.len() < 4 {
                    return Err(Diagnostic::error(
                        "L020",
                        "`defn` expects `(defn run [data] body)`",
                        form.span,
                    ));
                }
                let fn_name = expect_ident(&items[1], "function name")?;
                if fn_name.node != "run" {
                    return Err(Diagnostic::error(
                        "L010",
                        format!("public `(defn {} ...)` is not supported in the language", fn_name.node),
                        fn_name.span,
                    )
                    .with_hint("use `(defn- helper [x] ...)` for non-recursive pure file-local helpers, or `(:require [workflow.<id> :as ...])` for reusable effectful sub-workflows"));
                }
                if run_form.is_some() {
                    return Err(Diagnostic::error(
                        "L020",
                        "duplicate `(defn run ...)` declaration",
                        form.span,
                    ));
                }
                run_form = Some(form);
            }
            "workflow" => {
                return Err(Diagnostic::error(
                    "L020",
                    "legacy `(workflow ...)` form was replaced by standard `(ns ...)` + `(def config {...})` + `(defn run [data] ...)`",
                    form.span,
                )
                .with_hint("start the file with `(ns my.workflow (:require [runtara.core :as wf]))` and `(defn run [data] ...)`"));
            }
            other => {
                return Err(Diagnostic::error(
                    "L020",
                    format!("unexpected top-level form `({other} ...)`"),
                    form.span,
                )
                .with_hint("a workflow file contains `(ns ...)`, optional `(def config {...})`, optional pure `(defn- ...)` helpers, and `(defn run [data] ...)`"));
            }
        }
    }

    let ns_name = namespace.ok_or_else(|| {
        Diagnostic::error(
            "L020",
            "workflow file must start with `(ns <namespace> (:require ...))`",
            full_span,
        )
    })?;

    let run_sexpr = run_form.ok_or_else(|| {
        Diagnostic::error(
            "L020",
            "workflow file must define entrypoint `(defn run [data] ...)`",
            full_span,
        )
    })?;

    let (parsed, surface) = recording_surface(|| {
        with_requires(&requires, || {
            with_helpers(|| {
                let mut wf = LispWorkflow {
                    namespace: Some(ns_name.clone()),
                    name: ns_name,
                    description: None,
                    requires: requires.clone(),
                    helpers: Vec::new(),
                    run_params: RunParams::default(),
                    inputs: BTreeMap::new(),
                    outputs: BTreeMap::new(),
                    state: BTreeMap::new(),
                    variables: BTreeMap::new(),
                    durable: None,
                    rate_limit_budget_ms: DEFAULT_RATE_LIMIT_BUDGET_MS,
                    execution_timeout_ms: None,
                    max_lifetime: None,
                    label_concurrency: None,
                    label_required: None,
                    keep_latest_per_label: None,
                    carry_state_forward: None,
                    body: Spanned::new(Expr::Nil, full_span),
                    span: full_span,
                    ns_span,
                    config_span,
                    run_span: run_sexpr.span,
                    note: None,
                    notes: BTreeMap::new(),
                    surface: SurfaceForms::default(),
                };

                for hform in &helper_forms {
                    let SExpr::List(hitems) = &hform.node else {
                        unreachable!();
                    };
                    let helper = parse_helper_defn(hitems, hform.span)?;
                    ACTIVE_HELPERS.with(|cell| cell.borrow_mut().push(helper.clone()));
                    wf.helpers.push(helper);
                }

                if let Some(cfg) = config_sexpr {
                    apply_workflow_config(&mut wf, cfg)?;
                }

                let SExpr::List(run_items) = &run_sexpr.node else {
                    unreachable!();
                };
                let (run_params, body) = parse_run_defn(run_items, run_sexpr.span)?;
                wf.run_params = run_params;
                wf.body = body;
                Ok(wf)
            })
        })
    });
    let mut wf = parsed?;
    wf.surface = surface;
    Ok(wf)
}

fn parse_ns_form(
    items: &[Spanned<SExpr>],
    span: Span,
) -> Result<(String, Vec<RequireSpec>), Diagnostic> {
    if items.len() < 2 {
        return Err(Diagnostic::error(
            "L020",
            "`ns` expects a namespace symbol, e.g. `(ns orders.process (:require [runtara.core :as wf]))`",
            span,
        ));
    }
    let ns_sym = match &items[1].node {
        SExpr::Symbol(s) if !s.is_empty() && !s.contains('/') => s.clone(),
        _ => {
            return Err(Diagnostic::error(
                "L020",
                "expected a namespace symbol after `ns` (e.g. `orders.process`)",
                items[1].span,
            ));
        }
    };

    let mut requires = Vec::new();
    let mut seen_names = HashSet::new();
    let mut idx = 2;
    // Allow an optional ns docstring: `(ns orders.process "Doc" (:require ...))`
    if let Some(doc) = items.get(idx)
        && matches!(doc.node, SExpr::Str(_))
    {
        idx += 1;
    }

    while idx < items.len() {
        let clause = &items[idx];
        let SExpr::List(citems) = &clause.node else {
            return Err(Diagnostic::error(
                "L023",
                "expected a `(:require ...)` clause inside `(ns ...)`",
                clause.span,
            ));
        };
        let Some(first) = citems.first() else {
            return Err(Diagnostic::error(
                "L023",
                "empty clause inside `(ns ...)`",
                clause.span,
            ));
        };
        if !matches!(&first.node, SExpr::Keyword(k) if k == "require") {
            return Err(Diagnostic::error(
                "L023",
                "only `(:require ...)` clauses are supported inside `(ns ...)`",
                first.span,
            ));
        }
        for spec_sexpr in &citems[1..] {
            let spec = parse_single_require_spec(spec_sexpr)?;
            if !seen_names.insert(spec.call_name().to_string()) {
                return Err(Diagnostic::error(
                    "L012",
                    format!(
                        "duplicate `:require` alias or namespace `{}`",
                        spec.call_name()
                    ),
                    spec.span,
                ));
            }
            requires.push(spec);
        }
        idx += 1;
    }

    Ok((ns_sym, requires))
}

fn parse_require_list(sexpr: &Spanned<SExpr>) -> Result<Vec<RequireSpec>, Diagnostic> {
    let SExpr::Vector(items) = &sexpr.node else {
        return Err(Diagnostic::error(
            "L023",
            "expected a vector of require specs like `[[common.utils :as utils]]`",
            sexpr.span,
        ));
    };
    let mut specs = Vec::with_capacity(items.len());
    let mut seen_names = HashSet::new();
    for item in items {
        let spec = parse_single_require_spec(item)?;
        if !seen_names.insert(spec.call_name().to_string()) {
            return Err(Diagnostic::error(
                "L012",
                format!(
                    "duplicate `:require` alias or namespace `{}`",
                    spec.call_name()
                ),
                spec.span,
            ));
        }
        specs.push(spec);
    }
    Ok(specs)
}

fn parse_single_require_spec(sexpr: &Spanned<SExpr>) -> Result<RequireSpec, Diagnostic> {
    let (ns_sym, rest, span) = match &sexpr.node {
        SExpr::Symbol(s) => (Spanned::new(s.clone(), sexpr.span), &[][..], sexpr.span),
        SExpr::Vector(items) => {
            if items.is_empty() {
                return Err(Diagnostic::error(
                    "L023",
                    "empty module spec `[]` in `:require`",
                    sexpr.span,
                ));
            }
            let SExpr::Symbol(ns) = &items[0].node else {
                return Err(Diagnostic::error(
                    "L023",
                    format!(
                        "expected module namespace symbol in `:require` spec, got {}",
                        items[0].node.kind_name()
                    ),
                    items[0].span,
                ));
            };
            (
                Spanned::new(ns.clone(), items[0].span),
                &items[1..],
                sexpr.span,
            )
        }
        other => {
            return Err(Diagnostic::error(
                "L023",
                format!(
                    "expected `[namespace :as alias]` in `:require`, got {}",
                    other.kind_name()
                ),
                sexpr.span,
            ));
        }
    };

    if ns_sym.node.contains('/') {
        return Err(Diagnostic::error(
            "L013",
            format!(
                "module namespace `{}` must use dots instead of `/`",
                ns_sym.node
            ),
            ns_sym.span,
        )
        .with_hint(format!(
            "write `[{}]` (directories map to dot-separated namespaces)",
            ns_sym.node.replace('/', ".")
        )));
    }
    if ns_sym.node.starts_with('.') || ns_sym.node.ends_with('.') || ns_sym.node.contains("..") {
        return Err(Diagnostic::error(
            "L013",
            format!("malformed module namespace `{}`", ns_sym.node),
            ns_sym.span,
        ));
    }

    if !rest.len().is_multiple_of(2) {
        return Err(Diagnostic::error(
            "L023",
            "`:require` options must be keyword/value pairs (e.g. `[common.utils :as utils]`)",
            span,
        ));
    }

    let mut alias: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        let kw = expect_keyword(&rest[i], "require option")?;
        let val = &rest[i + 1];
        match kw.as_str() {
            "as" => {
                let ident = expect_ident(val, "require alias")?;
                alias = Some(ident.node);
            }
            "version" | "kind" => {
                return Err(Diagnostic::error(
                    "L023",
                    format!("`:{kw}` is not valid inside `(:require ...)`"),
                    rest[i].span,
                )
                .with_hint(
                    "use `[workflow.<id> :as alias]` in `(:require ...)` and pass `{:version N}` in the 2nd options map when calling `(alias/run input {:version N})`",
                ));
            }
            other => {
                return Err(Diagnostic::error(
                    "L023",
                    format!("unknown `:require` option `:{other}`"),
                    rest[i].span,
                )
                .with_hint("supported `:require` option is `:as <alias>`"));
            }
        }
        i += 2;
    }

    let kind = RequireKind::for_namespace(&ns_sym.node);

    Ok(RequireSpec {
        namespace: ns_sym.node,
        alias,
        kind,
        span,
    })
}

fn apply_workflow_config(wf: &mut LispWorkflow, cfg: &Spanned<SExpr>) -> Result<(), Diagnostic> {
    let SExpr::Map(entries) = &cfg.node else {
        return Err(Diagnostic::error(
            "L020",
            "`(def config ...)` value must be a map literal `{...}`",
            cfg.span,
        ));
    };
    let mut seen_opts = HashSet::new();
    for (k, val) in entries {
        let kw = expect_keyword(k, "config option")?;
        if !seen_opts.insert(kw.clone()) {
            return Err(Diagnostic::error(
                "L012",
                format!("duplicate config option `:{kw}`"),
                k.span,
            ));
        }
        match kw.as_str() {
            "name" => wf.name = expect_string(val, ":name")?,
            "description" => wf.description = Some(expect_string(val, ":description")?),
            "inputs" => wf.inputs = parse_schema_map(val)?,
            "outputs" => wf.outputs = parse_schema_map(val)?,
            "state" => wf.state = parse_schema_map(val)?,
            "variables" => wf.variables = parse_variable_map(val)?,
            "durable" => wf.durable = Some(expect_bool(val, ":durable")?),
            "rate-limit-budget-ms" => {
                let n = expect_nonneg_int(val, ":rate-limit-budget-ms")?;
                wf.rate_limit_budget_ms = n;
            }
            "execution-timeout-ms" => {
                wf.execution_timeout_ms = Some(expect_pos_u64(val, ":execution-timeout-ms")?);
            }
            "max-lifetime" => {
                let text = expect_string(val, ":max-lifetime")?;
                if parse_lifetime_secs(&text).is_none() {
                    return Err(Diagnostic::error(
                        "L023",
                        "`:max-lifetime` is a positive duration: a whole number and `s`, `m`, `h`, `d`, `w` or `y`",
                        val.span,
                    )
                    .with_hint("e.g. `:max-lifetime \"30d\"`"));
                }
                wf.max_lifetime = Some(text);
            }
            "label-concurrency" => {
                wf.label_concurrency = Some(parse_label_concurrency(val)?);
            }
            "label-required" => wf.label_required = Some(expect_bool(val, ":label-required")?),
            "keep-latest-per-label" => {
                wf.keep_latest_per_label = Some(expect_bool(val, ":keep-latest-per-label")?);
            }
            "carry-state-forward" => {
                wf.carry_state_forward = Some(expect_bool(val, ":carry-state-forward")?);
            }
            other => {
                return Err(Diagnostic::error(
                    "L021",
                    format!("unknown workflow config key `:{other}`"),
                    k.span,
                )
                .with_hint(accepted_options(&[
                    "name",
                    "description",
                    "inputs",
                    "outputs",
                    "state",
                    "variables",
                    "durable",
                    "rate-limit-budget-ms",
                    "execution-timeout-ms",
                    "max-lifetime",
                    "label-concurrency",
                    "label-required",
                    "keep-latest-per-label",
                    "carry-state-forward",
                ])));
            }
        }
    }
    Ok(())
}

fn parse_helper_defn(items: &[Spanned<SExpr>], span: Span) -> Result<LispHelper, Diagnostic> {
    let name = expect_ident(&items[1], "helper name")?;
    let mut idx = 2;
    if let Some(doc) = items.get(idx)
        && matches!(doc.node, SExpr::Str(_))
    {
        idx += 1;
    }
    if idx + 1 >= items.len() {
        return Err(Diagnostic::error(
            "L020",
            format!(
                "`defn- {}` expects a parameter vector `[...]` and at least one body expression",
                name.node
            ),
            span,
        ));
    }
    let SExpr::Vector(param_sexprs) = &items[idx].node else {
        return Err(Diagnostic::error(
            "L020",
            format!(
                "`defn- {}` parameter list must be a vector `[...]`",
                name.node
            ),
            items[idx].span,
        ));
    };
    let mut params = Vec::with_capacity(param_sexprs.len());
    let mut seen_params = HashSet::new();
    for p in param_sexprs {
        let ident = expect_ident(p, "helper parameter")?;
        if ident.node != "_" && !seen_params.insert(ident.node.clone()) {
            return Err(Diagnostic::error(
                "L012",
                format!(
                    "duplicate parameter `{}` in `(defn- {} ...)`",
                    ident.node, name.node
                ),
                ident.span,
            ));
        }
        params.push(ident);
    }

    CURRENT_HELPER.with(|cell| *cell.borrow_mut() = Some(name.node.clone()));
    let body_res = lower_implicit_do(&items[idx + 1..]);
    CURRENT_HELPER.with(|cell| *cell.borrow_mut() = None);
    let body = body_res?;

    if body.node.is_effectful() {
        return Err(Diagnostic::error(
            "L030",
            format!("helper `(defn- {} ...)` must be pure", name.node),
            body.span,
        )
        .with_hint(
            "extract reusable effectful steps into a child workflow via `(:require [workflow.<id> :as ...])`",
        ));
    }

    Ok(LispHelper {
        name,
        params,
        body,
        span,
    })
}

fn parse_run_defn(
    items: &[Spanned<SExpr>],
    span: Span,
) -> Result<(RunParams, Spanned<Expr>), Diagnostic> {
    // Allow optional docstring: `(defn run "Doc" [data] body...)`
    let mut idx = 2;
    if let Some(doc) = items.get(idx)
        && matches!(doc.node, SExpr::Str(_))
    {
        idx += 1;
    }
    if idx + 1 >= items.len() {
        return Err(Diagnostic::error(
            "L020",
            "`defn run` expects a parameter vector and at least one body expression",
            span,
        ));
    }

    let params_sexpr = &items[idx];
    let SExpr::Vector(params) = &params_sexpr.node else {
        return Err(Diagnostic::error(
            "L020",
            "`defn run` parameter list must be a vector `[data]`, `[{:keys [...]}]`, or `[data {:keys [variables run]}]`",
            params_sexpr.span,
        ));
    };
    if params.is_empty() || params.len() > 2 {
        return Err(Diagnostic::error(
            "L020",
            "`defn run` expects 1 or 2 parameters (`[data]` or `[data {:keys [variables run]}]`)",
            params_sexpr.span,
        ));
    }

    let data_param = match &params[0].node {
        SExpr::Symbol(s) => {
            let ident = expect_ident(&params[0], "run data parameter")?;
            if s == "_" {
                DataParam::Wildcard
            } else {
                DataParam::Ident(ident.node)
            }
        }
        SExpr::Map(entries) => {
            let (keys, defaults) = parse_keys_destructuring(entries, params[0].span)?;
            DataParam::Destructured {
                keys: keys.into_iter().map(|k| k.node).collect(),
                defaults,
            }
        }
        other => {
            return Err(Diagnostic::error(
                "L020",
                format!(
                    "`defn run` first parameter must be a symbol (e.g. `data`), `_`, or `{{:keys [...]}}`, got {}",
                    other.kind_name()
                ),
                params[0].span,
            ));
        }
    };

    let ctx_param = if let Some(p2) = params.get(1) {
        match &p2.node {
            SExpr::Symbol(s) => {
                let ident = expect_ident(p2, "run context parameter")?;
                if s == "_" {
                    None
                } else {
                    Some(CtxParam::Ident(ident.node))
                }
            }
            SExpr::Map(entries) => {
                let (keys, defaults) = parse_keys_destructuring(entries, p2.span)?;
                if !defaults.is_empty() {
                    return Err(Diagnostic::error(
                        "L023",
                        "`:or` defaults are not supported on the second context parameter of `defn run`",
                        p2.span,
                    ));
                }
                for k in &keys {
                    if !matches!(k.node.as_str(), "variables" | "run") {
                        return Err(Diagnostic::error(
                            "L020",
                            format!(
                                "unknown context key `{}` in `(defn run [data {{:keys [...]}}])`",
                                k.node
                            ),
                            k.span,
                        )
                        .with_hint(
                            "valid second-parameter context keys are `variables` and `run`",
                        ));
                    }
                }
                Some(CtxParam::Destructured(
                    keys.into_iter().map(|k| k.node).collect(),
                ))
            }
            other => {
                return Err(Diagnostic::error(
                    "L020",
                    format!(
                        "`defn run` second parameter must be `{{:keys [variables run]}}` or a symbol like `ctx`, got {}",
                        other.kind_name()
                    ),
                    p2.span,
                ));
            }
        }
    } else {
        None
    };

    let run_params = RunParams {
        data: data_param,
        ctx: ctx_param,
        span: params_sexpr.span,
    };

    let body_forms = &items[idx + 1..];
    let body = lower_implicit_do(body_forms)?;
    Ok((run_params, body))
}

fn lower_implicit_do(forms: &[Spanned<SExpr>]) -> Result<Spanned<Expr>, Diagnostic> {
    debug_assert!(!forms.is_empty());
    if forms.len() == 1 {
        return lower_expr(&forms[0]);
    }
    let span = forms
        .first()
        .unwrap()
        .span
        .merge(forms.last().unwrap().span);
    let mut out = Vec::with_capacity(forms.len());
    for f in forms {
        out.push(lower_expr(f)?);
    }
    Ok(Spanned::new(Expr::Do(out), span))
}

fn lower_expr(sexpr: &Spanned<SExpr>) -> Result<Spanned<Expr>, Diagnostic> {
    let span = sexpr.span;
    match &sexpr.node {
        SExpr::Nil => Ok(Spanned::new(Expr::Nil, span)),
        SExpr::Bool(b) => Ok(Spanned::new(Expr::Bool(*b), span)),
        SExpr::Int(n) => Ok(Spanned::new(Expr::Int(*n), span)),
        SExpr::BigInt(s) => Ok(Spanned::new(Expr::BigInt(s.clone()), span)),
        SExpr::Float(f) => Ok(Spanned::new(Expr::Float(*f), span)),
        SExpr::Str(s) => Ok(Spanned::new(Expr::Str(s.clone()), span)),
        SExpr::Regex(_) => Err(Diagnostic::error(
            "L010",
            "regex literal `#\"...\"` is only supported as the delimiter argument to `str/split`",
            span,
        )
        .with_hint(
            "use `(str/split s #\",\")` for simple splitting, or invoke the `common.text` agent for full regexes",
        )),
        SExpr::Keyword(k) => Ok(Spanned::new(Expr::Keyword(k.clone()), span)),
        SExpr::Quote(_) => Err(Diagnostic::error(
            "L010",
            "quoted form `'` is not supported inside expressions",
            span,
        )
        .with_hint(
            "write data literals directly; quotes are only used in REPL `(require '[...])`",
        )),
        SExpr::Symbol(s) => {
            if s.contains('/') {
                return Err(Diagnostic::error(
                    "L013",
                    format!("unexpected namespaced symbol `{s}` in value position"),
                    span,
                )
                .with_hint(
                    "invoke a required agent capability as `(alias/capability {:key val})`",
                ));
            }
            if s.contains('.') {
                let parts: Vec<&str> = s.split('.').collect();
                let suggestion = if parts.len() == 2 {
                    format!("`(:{} {})`", parts[1], parts[0])
                } else {
                    let keys: Vec<String> = parts[1..].iter().map(|p| format!(":{p}")).collect();
                    format!("`(get-in {} [{}])`", parts[0], keys.join(" "))
                };
                return Err(Diagnostic::error(
                    "L013",
                    format!("dotted path `{s}` is not valid field access"),
                    span,
                )
                .with_hint(format!("write {suggestion}")));
            }
            // A future's name stands for the future, which is never passed around: its value
            // is read with `@`.
            if FUTURES.with(|f| f.borrow().iter().any(|frame| frame.contains_key(s))) {
                return Err(Diagnostic::error(
                    "L010",
                    format!("`{s}` is a future: read its value with `@{s}`"),
                    span,
                )
                .with_hint("a future is only ever dereferenced; it is not passed around or returned"));
            }
            Ok(Spanned::new(
                Expr::Path(PathExpr {
                    root: s.clone(),
                    segments: Vec::new(),
                }),
                span,
            ))
        }
        SExpr::Vector(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(lower_expr(item)?);
            }
            Ok(Spanned::new(Expr::Vector(out), span))
        }
        SExpr::Set(items) => {
            reject_duplicate_set_literals(items)?;
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(lower_expr(item)?);
            }
            Ok(Spanned::new(Expr::Set(out), span))
        }
        SExpr::Map(entries) => {
            let mut out = Vec::with_capacity(entries.len());
            let mut seen = HashSet::new();
            for (k, v) in entries {
                let key = match &k.node {
                    SExpr::Keyword(kw) => Spanned::new(MapKey::Keyword(kw.clone()), k.span),
                    SExpr::Str(s) => Spanned::new(MapKey::Str(s.clone()), k.span),
                    other => {
                        return Err(Diagnostic::error(
                            "L014",
                            format!(
                                "map key must be a keyword or string, got {}",
                                other.kind_name()
                            ),
                            k.span,
                        ));
                    }
                };
                if !seen.insert(key.node.as_str().to_string()) {
                    return Err(Diagnostic::error(
                        "L012",
                        format!("duplicate map key `{}`", key.node.as_str()),
                        k.span,
                    ));
                }
                out.push((key, lower_expr(v)?));
            }
            Ok(Spanned::new(Expr::Map(out), span))
        }
        SExpr::List(items) => {
            let lowered = lower_list(items, span)?;
            record_surface(sexpr, &lowered);
            Ok(lowered)
        }
    }
}

/// A set literal may not name the same constant twice (the reader refuses it).
fn reject_duplicate_set_literals(items: &[Spanned<SExpr>]) -> Result<(), Diagnostic> {
    let is_const = |s: &SExpr| {
        matches!(
            s,
            SExpr::Nil
                | SExpr::Bool(_)
                | SExpr::Int(_)
                | SExpr::BigInt(_)
                | SExpr::Float(_)
                | SExpr::Str(_)
                | SExpr::Keyword(_)
        )
    };
    for (i, item) in items.iter().enumerate() {
        if is_const(&item.node) && items[..i].iter().any(|prev| prev.node == item.node) {
            return Err(Diagnostic::error(
                "L012",
                "duplicate element in set literal `#{...}`",
                item.span,
            ));
        }
    }
    Ok(())
}

fn lower_list(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    let Some(first) = items.first() else {
        return Err(Diagnostic::error(
            "L011",
            "empty list `()` is not a valid expression",
            span,
        ));
    };

    // Keyword-as-function lookup: `(:orderId data)` or `(:orderId data "fallback")`
    if let SExpr::Keyword(kw) = &first.node {
        if items.len() < 2 || items.len() > 3 {
            return Err(Diagnostic::error(
                "L022",
                format!(
                    "keyword lookup `(:{kw} ...)` expects 1 or 2 arguments (map and optional default)"
                ),
                span,
            ));
        }
        let target = Box::new(lower_expr(&items[1])?);
        let default = items.get(2).map(lower_expr).transpose()?.map(Box::new);
        return Ok(Spanned::new(
            Expr::KeywordLookup {
                key: kw.clone(),
                target,
                default,
            },
            span,
        ));
    }

    let SExpr::Symbol(head) = &first.node else {
        return Err(Diagnostic::error(
            "L011",
            format!(
                "list head must be a symbol or keyword, got {}",
                first.node.kind_name()
            ),
            first.span,
        ));
    };

    // Check forbidden forms and legacy PoC forms with actionable fix-it hints.
    if let Some(hint) = forbidden_form_hint(head) {
        return Err(Diagnostic::error(
            "L010",
            format!("`{head}` is not supported in the language"),
            first.span,
        )
        .with_hint(hint));
    }

    match head.as_str() {
        "let" => lower_let(items, span),
        "loop" => lower_loop(items, span),
        "deref" => lower_deref(items, span),
        "future" => Err(Diagnostic::error(
            "L010",
            "`future` is only allowed as a `let` binding's value, dereferenced with `@` in the same `let`",
            span,
        )
        .with_hint("`(let [a (future (agent/call ...)) b (future ...)] {:a @a :b @b})`")),
        "recur" => lower_recur(items, span),
        "and" => lower_and_or(items, true, span),
        "or" => lower_and_or(items, false, span),
        "do" => lower_do(items, span),
        "if" => lower_if(items, span),
        "when" => lower_when(items, span),
        "if-let" => lower_if_let(items, span),
        "when-let" => lower_when_let(items, span),
        "first" => lower_first_or_second(items, 0, "first", span),
        "second" => lower_first_or_second(items, 1, "second", span),
        "update" => lower_update(items, span),
        "update-in" => lower_update_in(items, span),
        "->" => lower_thread_first(items, span),
        "->>" => lower_thread_last(items, span),
        "some->" => lower_some_thread(items, true, span),
        "some->>" => lower_some_thread(items, false, span),
        "cond->" => lower_cond_thread(items, true, span),
        "cond->>" => lower_cond_thread(items, false, span),
        "case" => lower_case(items, span),
        "cond" => lower_cond(items, span),
        "filter" => lower_filter(items, span),
        "group-by" => lower_core_group_by(items, span),
        "mapv" => lower_mapv(items, span),
        "map-indexed" => lower_map_indexed(items, span, SplitSyntax::MapIndexed),
        "pmap" => lower_pmap(items, span),
        "^" => lower_meta(items, span),
        "mapcat" => lower_mapcat(items, span),
        "some" => lower_some(items, span),
        "every?" => lower_every(items, span),
        "sort-by" => lower_sort_by(items, span),
        "reduce" => lower_reduce(items, span),
        "vec" => lower_vec(items, span),
        "map" => lower_map(items, span),
        "remove" => lower_remove(items, span),
        "keep" => lower_keep(items, span),
        "sort" => lower_sort(items, span),
        "into" => lower_into(items, span),
        "set" => lower_set(items, span),
        "zipmap" => lower_zipmap(items, span),
        "frequencies" => lower_frequencies(items, span),
        "merge-with" => lower_merge_with(items, span),
        "reduce-kv" => lower_reduce_kv(items, span),
        "identity" => lower_identity(items, span),
        "name" | "keyword" => lower_name(items, span),
        "when-not" => lower_when_not(items, span),
        "if-not" => lower_if_not(items, span),
        "not-empty" => lower_not_empty(items, span),
        _ => {
            if let Some(op) = PureOp::parse_core_symbol(head) {
                return lower_pure_call(op, &items[1..], span);
            }
            if is_current_helper(head) {
                return Err(Diagnostic::error(
                    "L010",
                    format!("recursive helper `{head}` is not supported in the language"),
                    first.span,
                )
                .with_hint(
                    "helpers declared with `defn-` must be non-recursive; use `loop`/`recur` around an effect, or `reduce` over a collection, to repeat work",
                ));
            }
            if let Some(helper) = lookup_helper(head) {
                return inline_helper_call(&helper, &items[1..], span);
            }
            if let Some((ns_prefix, member)) = head.split_once('/') {
                if member.contains('/') || ns_prefix.is_empty() || member.is_empty() {
                    return Err(Diagnostic::error(
                        "L013",
                        format!("invalid qualified symbol `{head}` (EDN allows at most one `/` separating namespace and capability)"),
                        first.span,
                    )
                    .with_hint("use dots for nested namespaces and one `/` for the member, e.g. `(common.utils/uuid)` or `(utils/uuid)`"));
                }
                if is_core_ns(ns_prefix) {
                    return lower_core_primitive(member, items, span);
                }
                if let Some(kind) = pure_ns_of(ns_prefix) {
                    let Some(op) = PureOp::parse_namespaced_op(&kind, member) else {
                        let ns = kind.builtin_names().map_or(ns_prefix, |(ns, _)| ns);
                        let hint = pure_ns_member_hint(kind, member)
                            .map(str::to_string)
                            .unwrap_or_else(|| pure_ns_functions_hint(kind).to_string());
                        return Err(Diagnostic::error(
                            "L015",
                            format!("unsupported `{ns}` function `{head}`"),
                            first.span,
                        )
                        .with_hint(hint));
                    };
                    if op == PureOp::StrSplit {
                        return lower_str_split(&items[1..], span);
                    }
                    return lower_pure_call(op, &items[1..], span);
                }
                if let Some(wf_req) = lookup_required_workflow(ns_prefix) {
                    if member != "run" {
                        return Err(Diagnostic::error(
                            "L015",
                            format!("child workflow namespace `{ns_prefix}` only exposes `run`, not `{member}`"),
                            first.span,
                        )
                        .with_hint(format!("call the child workflow as `({ns_prefix}/run {{...}})`")));
                    }
                    return lower_workflow_alias_call(&wf_req, ns_prefix, items, span);
                }
                return lower_qualified_agent_call(ns_prefix, member, items, span);
            }
            if lookup_required_workflow(head).is_some() {
                return Err(Diagnostic::error(
                    "L015",
                    format!("`{head}` is a required workflow namespace alias and cannot be invoked directly"),
                    first.span,
                )
                .with_hint(format!("invoke its entrypoint as `({head}/run {{...}})`")));
            }
            Err(Diagnostic::error(
                "L015",
                format!("unknown function or special form `{head}`"),
                first.span,
            )
            .with_hint("use core ops, `wf/*` primitives from `[runtara.core :as wf]`, or a required `alias/capability`"))
        }
    }
}

fn forbidden_form_hint(sym: &str) -> Option<&'static str> {
    Some(match sym {
        "defn" | "defn-" | "def" => {
            "define pure file-local helpers at top level with `(defn- helper [x] ...)`, local bindings with `(let [...])`, or reusable effectful sub-workflows via `(:require [workflow.<id> :as ...])`"
        }
        "fn" => {
            "inline `(fn [...] ...)` / `#(...)` is only allowed as a direct callback argument (`filter`, `remove`, `keep`, `map`, `mapv`, `map-indexed`, `mapcat`, `some`, `every?`, `sort-by`, `group-by`, `reduce`, `reduce-kv`, `merge-with`, `update`, `pmap`, `wf/try`, `:on-wait`, `:visible-when`, or `:required-when`)"
        }
        "for" => {
            "use `(mapv (fn [item] body) coll)`, `(pmap ...)` for parallel work, or `(vec (map-indexed (fn [idx item] body) coll))`"
        }
        "atom" | "reset!" | "swap!" | "set!" => {
            "use `(wf/set-state {...})` and `(wf/get-state)` with a `:state` schema in `(def config ...)`"
        }
        "defmacro" | "eval" | "require" => {
            "macros, dynamic eval, and runtime require are disallowed; declare imports in `(ns ... (:require ...))`"
        }
        "try" | "catch" | "throw" => {
            "use host-agnostic `(wf/try (fn [] body) (fn [err] (cond ...)))` and `(wf/fail {:category :permanent :code \"...\" :message \"...\"})`"
        }
        "workflow" => "use `(ns ...)` + `(def config {...})` + `(defn run [{:keys [data]}] ...)`",
        "agent" => {
            "require the agent in `(ns ... (:require [common.utils :as utils]))` and call `(utils/cap input opts)`"
        }
        "ai-agent" => "use `(wf/ai-agent {:system ... :user ...})` from `[runtara.core :as wf]`",
        "embed-workflow" => {
            "require `[workflow.<id> :as alias]` in `ns` and call `(alias/run input {:version 2})`"
        }
        "split" => {
            "use `(mapv (fn [item] body) coll)`, `(pmap ...)` for parallel items, or `(map-indexed (fn [idx item] body) coll)`; options go in metadata, `^{:parallelism 4} (pmap ...)`"
        }
        "while" => {
            "loop with `(loop [x init] ... (recur next))`; to repeat while a condition holds, `(loop [prev nil i 0] (if cond (recur step (inc i)) prev))`"
        }
        "parallel" => {
            "run work in parallel with futures: `(let [a (future expr1) b (future expr2)] {:a @a :b @b})`"
        }
        "delay" => "use `(wf/delay ms)` from `[runtara.core :as wf]`",
        "wait-for-signal" => "use `(wf/wait-for-signal {...})` from `[runtara.core :as wf]`",
        "wait-for-instances" => {
            "use `(wf/wait-for-instances ids {...})` from `[runtara.core :as wf]`"
        }
        "set-state" => "use `(wf/set-state {...})` from `[runtara.core :as wf]`",
        "get-state" => "use `(wf/get-state)` from `[runtara.core :as wf]`",
        "log" => "use `(wf/log :info msg)` from `[runtara.core :as wf]`",
        "error" => {
            "use `(wf/fail {:category :permanent :code \"...\" :message \"...\"})` from `[runtara.core :as wf]`"
        }
        "!=" => "use `not=`",
        "length" => "use `count`",
        "defined?" => "use `some?`",
        "in?" => "use `(contains? #{\"a\" \"b\"} x)`",
        "range?" => "use multi-arity comparisons like `(<= 1 x 10)` or `(>= x 100)`",
        "starts-with?" => {
            "require `[runtara.string :as str]` and use `(str/starts-with? s prefix)`"
        }
        "ends-with?" => "require `[runtara.string :as str]` and use `(str/ends-with? s suffix)`",
        "coalesce" => "use `(or a b)` (or `(if (nil? a) b a)` when preserving `false`)",
        "as" => {
            "use `(parse-long s)`, `(parse-double s)`, `(parse-boolean s)`, `(boolean x)`, `(int x)`, `(double x)`, or `(str x)`"
        }
        "rand" => {
            "use `(wf/rand)` from `[runtara.core :as wf]`: a random value is recorded once and replayed, so a resumed run sees the same value"
        }
        "rand-int" => {
            "use `(wf/rand-int n)` from `[runtara.core :as wf]`: a random value is recorded once and replayed"
        }
        "random-uuid" => {
            "use `(wf/random-uuid)` from `[runtara.core :as wf]`: the UUID is recorded once and replayed"
        }
        "rand-nth" | "shuffle" => {
            "draw with `(wf/rand-int (count coll))` and pick with `nth`; randomness must come from a recorded `wf/` primitive"
        }
        "loop-indices" => {
            "use the explicit index parameter `(fn [item idx] ...)` on `map-indexed`, or a `loop` binding"
        }
        _ => return None,
    })
}

fn lower_core_primitive(
    member: &str,
    items: &[Spanned<SExpr>],
    span: Span,
) -> Result<Spanned<Expr>, Diagnostic> {
    match member {
        "parallel" => Err(Diagnostic::error(
            "L010",
            "`wf/parallel` is not part of the language: parallel work is `future` and `@`",
            span,
        )
        .with_hint(
            "`(wf/parallel {:a (fn [] x) :b (fn [] y)})` is `(let [a (future x) b (future y)] {:a @a :b @b})`",
        )),
        "try" => lower_wf_try(items, span),
        "split" => Err(Diagnostic::error(
            "L010",
            "`wf/split` is not part of the language: a split is a `mapv`, `pmap` or `map-indexed` over an effectful function",
            span,
        )
        .with_hint(
            "`(wf/split coll {:parallelism 4} (fn [item idx] body))` is `^{:parallelism 4} (map-indexed (fn [idx item] body) coll)`; without an index, `(mapv (fn [item] body) coll)`, or `(pmap ...)` for parallel items",
        )),
        "while" => Err(Diagnostic::error(
            "L010",
            "`wf/while` is not part of the language: a durable loop is `loop` and `recur`",
            span,
        )
        .with_hint(
            "`(wf/while {:max-iterations N} (fn [prev i] cond) (fn [prev i] step))` is `(loop [prev nil i 0] (if (and (< i N) cond) (recur step (inc i)) prev))`",
        )),
        "delay" => lower_wf_delay(items, span),
        "now" | "rand" | "rand-int" | "random-uuid" => lower_wf_journal(member, items, span),
        "wait-for-signal" => lower_wf_wait_for_signal(items, span),
        "wait-for-instances" => lower_wf_wait_for_instances(items, span),
        "get-state" => lower_wf_get_state(items, span),
        "set-state" => lower_wf_set_state(items, span),
        "log" => lower_wf_log(items, span),
        "fail" => lower_wf_fail(items, span),
        "ai-agent" => lower_wf_ai_agent(items, span),
        "as" => Err(Diagnostic::error(
            "L015",
            "`wf/as` is not supported; use conversion functions and predicates",
            items[0].span,
        )
        .with_hint("use `(parse-long s)`, `(parse-double s)`, `(parse-boolean s)`, `(boolean x)`, `(int x)`, `(double x)`, `(str x)`, or `(or (parse-long s) 0)`")),
        "variables" | "run-info" => Err(Diagnostic::error(
            "L015",
            format!("`wf/{member}` is not supported; destructure the 2nd parameter of `(defn run ...)` instead"),
            items[0].span,
        )
        .with_hint("write `(defn run [data {:keys [variables run]}] ...)`")),
        "loop-indices" => Err(Diagnostic::error(
            "L015",
            "`wf/loop-indices` is not supported; use the explicit index parameter in loop callbacks",
            items[0].span,
        )
        .with_hint("accept `idx` in `(wf/split coll (fn [item idx] ...))`, `(map-indexed (fn [idx item] ...) coll)`, or `(wf/while opts (fn [prev idx] ...) (fn [prev idx] ...))`")),
        "call" => Err(Diagnostic::error(
            "L015",
            "`wf/call` is not supported; require the agent namespace in `(ns ... (:require ...))` instead",
            items[0].span,
        )
        .with_hint("add `[common.utils :as utils]` to `(:require ...)` and call `(utils/cap input opts)`")),
        "embed" => Err(Diagnostic::error(
            "L015",
            "`wf/embed` is not supported; require `[workflow.<id> :as alias]` in `(ns ... (:require ...))` instead",
            items[0].span,
        )
        .with_hint("add `[workflow.<id> :as child]` to `(:require ...)` and call `(child/run input opts)`")),
        other => {
            let hint = match other {
                "uuid" | "random-uid" | "uuid4" => {
                    "use `(wf/random-uuid)`: the UUID is recorded once and replayed".to_string()
                }
                "random" | "rand-double" => "use `(wf/rand)` or `(wf/rand-int n)`".to_string(),
                "time" | "current-time" | "timestamp" | "now-ms" | "today" => {
                    "use `(wf/now)` (epoch milliseconds); format it with `[runtara.time :as time]`"
                        .to_string()
                }
                _ => "`runtara.core` provides `split`, `while`, `parallel`, `try`, `delay`, `now`, `rand`, `rand-int`, `random-uuid`, `wait-for-signal`, `wait-for-instances`, `get-state`, `set-state`, `log`, `fail`, and `ai-agent`".to_string(),
            };
            Err(Diagnostic::error(
                "L015",
                format!("unknown `runtara.core` function `{other}`"),
                items[0].span,
            )
            .with_hint(hint))
        }
    }
}

fn lower_pure_call(
    op: PureOp,
    args: &[Spanned<SExpr>],
    span: Span,
) -> Result<Spanned<Expr>, Diagnostic> {
    let valid_arity = match op {
        PureOp::Not
        | PureOp::Empty
        | PureOp::Count
        | PureOp::Some
        | PureOp::NilPred
        | PureOp::ParseLong
        | PureOp::ParseDouble
        | PureOp::ParseBoolean
        | PureOp::Boolean
        | PureOp::StringPred
        | PureOp::NumberPred
        | PureOp::BooleanPred
        | PureOp::MapPred
        | PureOp::VectorPred
        | PureOp::StrTrim
        | PureOp::StrLowerCase
        | PureOp::StrUpperCase
        | PureOp::StrBlank
        | PureOp::Keys
        | PureOp::Vals
        | PureOp::Last
        | PureOp::Rest
        | PureOp::Distinct
        | PureOp::Reverse
        | PureOp::Flatten
        | PureOp::Inc
        | PureOp::Dec
        | PureOp::Abs
        | PureOp::ZeroPred
        | PureOp::PosPred
        | PureOp::NegPred
        | PureOp::EvenPred
        | PureOp::OddPred
        | PureOp::IntCast
        | PureOp::DoubleCast
        | PureOp::MathFloor
        | PureOp::MathCeil
        | PureOp::MathSqrt => args.len() == 1,
        PureOp::StrJoin | PureOp::TimeParse | PureOp::TimeFormatIso => {
            args.len() == 1 || args.len() == 2
        }
        PureOp::MathPow => args.len() == 2,
        PureOp::MathRound => args.len() == 1 || args.len() == 2,
        PureOp::Range => (1..=3).contains(&args.len()),
        PureOp::TimeFormat | PureOp::TimeField => args.len() == 2 || args.len() == 3,
        PureOp::TimePlus | PureOp::TimeBetween | PureOp::TimeRound => {
            args.len() == 3 || args.len() == 4
        }
        PureOp::StartsWith
        | PureOp::EndsWith
        | PureOp::Includes
        | PureOp::Contains
        | PureOp::SelectKeys
        | PureOp::Take
        | PureOp::Drop
        | PureOp::Quot
        | PureOp::Mod
        | PureOp::Rem => args.len() == 2,
        PureOp::Get | PureOp::GetIn | PureOp::Nth | PureOp::StrSplit => {
            args.len() == 2 || args.len() == 3
        }
        PureOp::AssocIn | PureOp::StrReplace => args.len() == 3,
        PureOp::Subs => args.len() == 2 || args.len() == 3,
        PureOp::Compare => args.len() == 2,
        PureOp::First
        | PureOp::Second
        | PureOp::SetPred
        | PureOp::CollPred
        | PureOp::IntegerPred
        | PureOp::IntPred
        | PureOp::DoublePred
        | PureOp::Name
        | PureOp::KeywordFn
        | PureOp::SetFn
        | PureOp::VecFn => args.len() == 1,
        PureOp::PrStr => true,
        PureOp::NoMatchingClause | PureOp::Deref => args.len() == 1,
        PureOp::NumEq => args.len() >= 2,
        PureOp::Eq | PureOp::Ne | PureOp::Lt | PureOp::Lte | PureOp::Gt | PureOp::Gte => {
            args.len() >= 2
        }
        PureOp::Assoc => args.len() >= 3 && (args.len() - 1).is_multiple_of(2),
        PureOp::Dissoc | PureOp::Conj | PureOp::Sub | PureOp::Div | PureOp::Min | PureOp::Max => {
            !args.is_empty()
        }
        PureOp::Str | PureOp::Merge | PureOp::Concat | PureOp::Add | PureOp::Mul => true,
    };
    if !valid_arity {
        let diagnostic = Diagnostic::error(
            "L022",
            format!(
                "wrong number of arguments ({}) for `{}`",
                args.len(),
                op.as_symbol()
            ),
            span,
        );
        return Err(match op.signature() {
            Some(sig) => diagnostic.with_hint(sig),
            None => diagnostic,
        });
    }
    let mut lowered = Vec::with_capacity(args.len());
    for a in args {
        lowered.push(lower_expr(a)?);
    }
    check_time_literals(op, &lowered)?;
    Ok(Spanned::new(Expr::PureCall { op, args: lowered }, span))
}

/// Check literal `runtara.time` arguments (pattern, unit, rounding mode,
/// field, zone) at parse time, so a mistake is reported before anything runs.
fn check_time_literals(op: PureOp, args: &[Spanned<Expr>]) -> Result<(), Diagnostic> {
    const UNITS: &[&str] = &[
        "millis", "seconds", "minutes", "hours", "days", "weeks", "months", "years",
    ];
    const MODES: &[&str] = &["floor", "ceil", "half-expand"];
    const FIELDS: &[&str] = &[
        "year",
        "month",
        "day",
        "hour",
        "minute",
        "second",
        "millis",
        "day-of-week",
        "day-of-year",
        "offset-seconds",
    ];
    let literal = |i: usize| match args.get(i).map(|a| &a.node) {
        Some(Expr::Keyword(s) | Expr::Str(s)) => Some((s.as_str(), args[i].span)),
        _ => None,
    };
    let one_of = |i: usize, what: &str, allowed: &[&str]| -> Result<(), Diagnostic> {
        if let Some((v, sp)) = literal(i) {
            let v = v.strip_prefix(':').unwrap_or(v);
            if !allowed.contains(&v) {
                let list = allowed
                    .iter()
                    .map(|a| format!(":{a}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                return Err(Diagnostic::error(
                    "L023",
                    format!("unknown {what} `:{v}` for `{}`", op.as_symbol()),
                    sp,
                )
                .with_hint(format!("expected one of {list}")));
            }
        }
        Ok(())
    };
    let zone = |i: usize| -> Result<(), Diagnostic> {
        if let Some(Expr::Str(z)) = args.get(i).map(|a| &a.node)
            && crate::pure_time::parse_zone(z).is_none()
        {
            return Err(Diagnostic::error(
                "L023",
                format!("unknown time zone `{z}` for `{}`", op.as_symbol()),
                args[i].span,
            )
            .with_hint(
                "use an IANA name like \"Europe/Warsaw\", \"UTC\", or an offset like \"+05:30\"",
            ));
        }
        Ok(())
    };
    match op {
        PureOp::TimeParse | PureOp::TimeFormatIso => zone(1),
        PureOp::TimeFormat => {
            if let Some(Expr::Str(pattern)) = args.get(1).map(|a| &a.node)
                && let Err(msg) = crate::pure_time::check_pattern(pattern)
            {
                return Err(Diagnostic::error(
                    "L023",
                    format!("`time/format`: {msg}"),
                    args[1].span,
                ));
            }
            zone(2)
        }
        PureOp::TimePlus | PureOp::TimeBetween => {
            one_of(2, "unit", UNITS)?;
            zone(3)
        }
        PureOp::TimeRound => {
            one_of(1, "unit", UNITS)?;
            one_of(2, "rounding mode", MODES)?;
            zone(3)
        }
        PureOp::TimeField => {
            one_of(1, "field", FIELDS)?;
            zone(2)
        }
        _ => Ok(()),
    }
}

fn lower_str_split(args: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if args.len() != 2 && args.len() != 3 {
        return Err(Diagnostic::error(
            "L022",
            format!(
                "wrong number of arguments ({}) for `str/split` (expected 2 or 3)",
                args.len()
            ),
            span,
        ));
    }
    let target = lower_expr(&args[0])?;
    let SExpr::Regex(pat) = &args[1].node else {
        return Err(Diagnostic::error(
            "L023",
            "`str/split` delimiter must be a regex literal like `#\",\"` or `#\"\\s+\"`",
            args[1].span,
        )
        .with_hint("write `(str/split s #\",\")`"));
    };
    if let Err(msg) = crate::pure_expr::validate_split_pattern(pat) {
        return Err(Diagnostic::error("L015", msg, args[1].span));
    }
    let mut lowered = vec![target, Spanned::new(Expr::Str(pat.clone()), args[1].span)];
    if let Some(lim) = args.get(2) {
        lowered.push(lower_expr(lim)?);
    }
    Ok(Spanned::new(
        Expr::PureCall {
            op: PureOp::StrSplit,
            args: lowered,
        },
        span,
    ))
}

thread_local! {
    /// How many callback `fn`s the parser is inside.
    static IN_CALLBACK: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The callback depth each frame of `FUTURES` was opened at.
    static FUTURE_DEPTHS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

/// Parse a callback argument: accepts inline `(fn [...] ...)`, `#(...)` (expanded by reader),
/// an optional `:keyword` (desugared to `(fn [item] (:keyword item))` when `allow_keyword` is true),
/// a set literal `#{...}` (desugared to `(fn [item] (if (contains? #{...} item) item nil))`),
/// a pure file-local `defn-` helper symbol when `allow_helper` is true, or a unary built-in
/// pure op (`inc`, `dec`, `some?`, `count`, `first`, `second`, `str/trim`, etc.).
/// [`parse_callback_fn_body`], noting that its body is a callback's: a future may not be
/// read there (`lower_deref`).
fn parse_callback_fn(
    sexpr: &Spanned<SExpr>,
    min_params: usize,
    max_params: usize,
    allow_keyword: bool,
    allow_helper: bool,
    context: &str,
) -> Result<(Vec<Spanned<String>>, Spanned<Expr>), Diagnostic> {
    IN_CALLBACK.with(|c| c.set(c.get() + 1));
    let parsed = parse_callback_fn_body(
        sexpr,
        min_params,
        max_params,
        allow_keyword,
        allow_helper,
        context,
    );
    IN_CALLBACK.with(|c| c.set(c.get() - 1));
    parsed
}

fn parse_callback_fn_body(
    sexpr: &Spanned<SExpr>,
    min_params: usize,
    max_params: usize,
    allow_keyword: bool,
    allow_helper: bool,
    context: &str,
) -> Result<(Vec<Spanned<String>>, Spanned<Expr>), Diagnostic> {
    if allow_keyword && let SExpr::Keyword(kw) = &sexpr.node {
        let param = Spanned::new("item".to_string(), sexpr.span);
        let body = Spanned::new(
            Expr::KeywordLookup {
                key: kw.clone(),
                target: Box::new(Spanned::new(
                    Expr::Path(PathExpr {
                        root: "item".to_string(),
                        segments: Vec::new(),
                    }),
                    sexpr.span,
                )),
                default: None,
            },
            sexpr.span,
        );
        return Ok((vec![param], body));
    }
    if allow_keyword
        && min_params <= 1
        && max_params >= 1
        && let SExpr::Set(items) = &sexpr.node
    {
        reject_duplicate_set_literals(items)?;
        let mut set_exprs = Vec::with_capacity(items.len());
        for i in items {
            set_exprs.push(lower_expr(i)?);
        }
        let param = Spanned::new("item".to_string(), sexpr.span);
        let item_ref = Spanned::new(
            Expr::Path(PathExpr {
                root: "item".to_string(),
                segments: Vec::new(),
            }),
            sexpr.span,
        );
        // Set-as-function semantics: `(#{:a :b} x)` returns `x` if present else `nil`!
        let contains_call = Spanned::new(
            Expr::PureCall {
                op: PureOp::Contains,
                args: vec![
                    Spanned::new(Expr::Set(set_exprs), sexpr.span),
                    item_ref.clone(),
                ],
            },
            sexpr.span,
        );
        let body = Spanned::new(
            Expr::If {
                cond: Box::new(contains_call),
                then_branch: Box::new(item_ref),
                else_branch: Some(Box::new(Spanned::new(Expr::Nil, sexpr.span))),
            },
            sexpr.span,
        );
        return Ok((vec![param], body));
    }
    if allow_helper && let SExpr::Symbol(sym) = &sexpr.node {
        if let Some(helper) = lookup_helper(sym) {
            if helper.params.len() < min_params || helper.params.len() > max_params {
                return Err(Diagnostic::error(
                    "L023",
                    format!(
                        "{context} helper `{sym}` expects {}..={} parameter(s), but `{sym}` takes {}",
                        min_params,
                        max_params,
                        helper.params.len()
                    ),
                    sexpr.span,
                ));
            }
            let call_args = helper
                .params
                .iter()
                .map(|p| {
                    if p.node == "_" {
                        Spanned::new(Expr::Nil, p.span)
                    } else {
                        Spanned::new(Expr::Path(PathExpr::from_symbol(&p.node)), p.span)
                    }
                })
                .collect();
            let call_body = Spanned::new(
                Expr::HelperCall {
                    name: helper.name.node.clone(),
                    args: call_args,
                    inlined: Box::new(helper.body),
                },
                sexpr.span,
            );
            return Ok((helper.params, call_body));
        }
        if min_params <= 1 && max_params >= 1 {
            if let Some(op) = PureOp::parse_core_symbol(sym)
                && op.accepts_unary()
            {
                let param = Spanned::new("item".to_string(), sexpr.span);
                let item_ref = Spanned::new(
                    Expr::Path(PathExpr {
                        root: "item".to_string(),
                        segments: Vec::new(),
                    }),
                    sexpr.span,
                );
                let body = Spanned::new(
                    Expr::PureCall {
                        op,
                        args: vec![item_ref],
                    },
                    sexpr.span,
                );
                return Ok((vec![param], body));
            }
            if let Some((ns_prefix, member)) = sym.split_once('/')
                && let Some(kind) = pure_ns_of(ns_prefix)
                && let Some(op) = PureOp::parse_namespaced_op(&kind, member)
                && op.accepts_unary()
            {
                let param = Spanned::new("item".to_string(), sexpr.span);
                let item_ref = Spanned::new(
                    Expr::Path(PathExpr {
                        root: "item".to_string(),
                        segments: Vec::new(),
                    }),
                    sexpr.span,
                );
                let body = Spanned::new(
                    Expr::PureCall {
                        op,
                        args: vec![item_ref],
                    },
                    sexpr.span,
                );
                return Ok((vec![param], body));
            }
            if matches!(sym.as_str(), "identity" | "name" | "keyword") {
                let param = Spanned::new("item".to_string(), sexpr.span);
                let item_ref = local("item", sexpr.span);
                let body = match sym.as_str() {
                    "identity" => item_ref,
                    "name" => pure(PureOp::Name, vec![item_ref], sexpr.span),
                    _ => pure(PureOp::KeywordFn, vec![item_ref], sexpr.span),
                };
                return Ok((vec![param], body));
            }
            if matches!(sym.as_str(), "first" | "second") {
                let op = if sym == "first" {
                    PureOp::First
                } else {
                    PureOp::Second
                };
                let param = Spanned::new("item".to_string(), sexpr.span);
                let body = pure(op, vec![local("item", sexpr.span)], sexpr.span);
                return Ok((vec![param], body));
            }
        }
    }
    parse_inline_fn(sexpr, min_params, max_params, context)
}

/// Parse an inline `(fn [p1 p2?] body...)` callback.
fn parse_inline_fn(
    sexpr: &Spanned<SExpr>,
    min_params: usize,
    max_params: usize,
    context: &str,
) -> Result<(Vec<Spanned<String>>, Spanned<Expr>), Diagnostic> {
    let SExpr::List(items) = &sexpr.node else {
        return Err(Diagnostic::error(
            "L023",
            format!("{context} expects an inline `(fn [...] ...)` callback"),
            sexpr.span,
        ));
    };
    if items.len() < 3 || !matches!(&items[0].node, SExpr::Symbol(s) if s == "fn") {
        return Err(Diagnostic::error(
            "L023",
            format!("{context} expects `(fn [...] body)`"),
            sexpr.span,
        ));
    }
    let SExpr::Vector(param_sexprs) = &items[1].node else {
        return Err(Diagnostic::error(
            "L023",
            format!("{context} `(fn ...)` requires a parameter vector `[...]`"),
            items[1].span,
        ));
    };
    if param_sexprs.len() < min_params || param_sexprs.len() > max_params {
        return Err(Diagnostic::error(
            "L023",
            format!(
                "{context} `(fn ...)` expects {}..={} parameter(s), got {}",
                min_params,
                max_params,
                param_sexprs.len()
            ),
            items[1].span,
        ));
    }
    // A destructuring parameter takes a fresh name, destructured by a `let` around the body.
    let mut params = Vec::with_capacity(param_sexprs.len());
    let mut destructured = Vec::new();
    for (i, p) in param_sexprs.iter().enumerate() {
        if matches!(&p.node, SExpr::Symbol(_)) {
            params.push(expect_ident(p, "fn parameter")?);
            continue;
        }
        let name = format!("__arg{i}");
        destructured.extend(destructure(p, local(&name, p.span), "fn parameter")?);
        params.push(Spanned::new(name, p.span));
    }
    let body = lower_implicit_do(&items[2..])?;
    let span = body.span;
    Ok((params, let_in(destructured, body, span)))
}

/// The bindings `pattern` (a `let` / `fn` binding target) makes of `value`. `:as name` on a
/// map or vector pattern binds the whole value to `name` first and destructures that.
fn destructure(
    pattern: &Spanned<SExpr>,
    value: Spanned<Expr>,
    form_name: &str,
) -> Result<Vec<LetBinding>, Diagnostic> {
    let (pattern, as_name) = split_as(pattern)?;
    let Some(as_name) = as_name else {
        return Ok(vec![LetBinding {
            pattern: parse_let_pattern(&pattern, form_name)?,
            value,
        }]);
    };
    let mut out = vec![LetBinding {
        pattern: LetPattern::Ident(as_name.clone()),
        value,
    }];
    let empty = match &pattern.node {
        SExpr::Map(entries) => entries.is_empty(),
        SExpr::Vector(items) => items.is_empty(),
        _ => false,
    };
    if !empty {
        out.push(LetBinding {
            pattern: parse_let_pattern(&pattern, form_name)?,
            value: local(&as_name.node, as_name.span),
        });
    }
    Ok(out)
}

/// Take `:as name` out of a map (`{:keys [..] :as m}`) or vector (`[a b :as v]`) pattern.
fn split_as(
    pattern: &Spanned<SExpr>,
) -> Result<(Spanned<SExpr>, Option<Spanned<String>>), Diagnostic> {
    let is_as = |s: &Spanned<SExpr>| matches!(&s.node, SExpr::Keyword(k) if k == "as");
    match &pattern.node {
        SExpr::Map(entries) => {
            let Some(pos) = entries.iter().position(|(k, _)| is_as(k)) else {
                return Ok((pattern.clone(), None));
            };
            let name = expect_ident(&entries[pos].1, ":as name")?;
            let mut rest = entries.clone();
            rest.remove(pos);
            Ok((Spanned::new(SExpr::Map(rest), pattern.span), Some(name)))
        }
        SExpr::Vector(items) if items.len() >= 2 && is_as(&items[items.len() - 2]) => {
            let name = expect_ident(&items[items.len() - 1], ":as name")?;
            let rest = items[..items.len() - 2].to_vec();
            Ok((Spanned::new(SExpr::Vector(rest), pattern.span), Some(name)))
        }
        _ => Ok((pattern.clone(), None)),
    }
}

fn lower_filter(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 3 {
        return Err(Diagnostic::error(
            "L022",
            "`filter` expects `(filter pred coll)` (inline `fn`, `#(...)`, `:keyword`, or `defn-` helper)",
            span,
        ));
    }
    let (mut params, predicate) = parse_callback_fn(&items[1], 1, 1, true, true, "`filter`")?;
    let item_var = params.remove(0);
    let collection = Box::new(lower_expr(&items[2])?);
    Ok(Spanned::new(
        Expr::Coll {
            op: CollOp::Filter,
            params: vec![item_var],
            body: Box::new(predicate),
            collection,
            init: None,
        },
        span,
    ))
}

fn lower_core_group_by(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 3 {
        return Err(Diagnostic::error(
            "L022",
            "`group-by` expects `(group-by key-fn coll)` (inline `fn`, `#(...)`, `:keyword`, or `defn-` helper)",
            span,
        ));
    }
    let (mut params, key_expr) = parse_callback_fn(&items[1], 1, 1, true, true, "`group-by`")?;
    let item_var = params.remove(0);
    let collection = Box::new(lower_expr(&items[2])?);
    Ok(Spanned::new(
        Expr::Coll {
            op: CollOp::GroupBy,
            params: vec![item_var],
            body: Box::new(key_expr),
            collection,
            init: None,
        },
        span,
    ))
}

type KeysDestructure = (Vec<Spanned<String>>, BTreeMap<String, Spanned<Expr>>);

fn parse_keys_destructuring(
    entries: &[(Spanned<SExpr>, Spanned<SExpr>)],
    span: Span,
) -> Result<KeysDestructure, Diagnostic> {
    if entries.is_empty() || entries.len() > 2 {
        return Err(Diagnostic::error(
            "L023",
            "map destructuring only supports `{:keys [a b ...]}` and optional `:or {a default}`",
            span,
        ));
    }
    let mut keys: Option<Vec<Spanned<String>>> = None;
    let mut defaults: BTreeMap<String, Spanned<Expr>> = BTreeMap::new();
    let mut seen_or = false;

    for (k, v) in entries {
        let kw = expect_keyword(k, "destructuring key")?;
        match kw.as_str() {
            "keys" => {
                if keys.is_some() {
                    return Err(Diagnostic::error(
                        "L012",
                        "duplicate `:keys` in map destructuring",
                        k.span,
                    ));
                }
                let SExpr::Vector(syms) = &v.node else {
                    return Err(Diagnostic::error(
                        "L023",
                        "`:keys` must be followed by a vector of symbols `[a b ...]`",
                        v.span,
                    ));
                };
                let mut out = Vec::with_capacity(syms.len());
                let mut seen = HashSet::new();
                for s in syms {
                    let ident = expect_ident(s, "destructured key")?;
                    if ident.node == "_" {
                        return Err(Diagnostic::error(
                            "L023",
                            "`_` is not a valid `:keys` destructuring name",
                            ident.span,
                        ));
                    }
                    if !seen.insert(ident.node.clone()) {
                        return Err(Diagnostic::error(
                            "L012",
                            format!("duplicate destructured key `{}`", ident.node),
                            ident.span,
                        ));
                    }
                    out.push(ident);
                }
                keys = Some(out);
            }
            "or" => {
                if seen_or {
                    return Err(Diagnostic::error(
                        "L012",
                        "duplicate `:or` in map destructuring",
                        k.span,
                    ));
                }
                seen_or = true;
                let SExpr::Map(or_entries) = &v.node else {
                    return Err(Diagnostic::error(
                        "L023",
                        "`:or` must be followed by a map `{sym default ...}`",
                        v.span,
                    ));
                };
                for (ok, ov) in or_entries {
                    let ident = expect_ident(ok, ":or default key")?;
                    if defaults.contains_key(&ident.node) {
                        return Err(Diagnostic::error(
                            "L012",
                            format!("duplicate `:or` default for `{}`", ident.node),
                            ident.span,
                        ));
                    }
                    let def_expr = lower_expr(ov)?;
                    if def_expr.node.is_effectful() {
                        return Err(Diagnostic::error(
                            "L030",
                            format!("`:or` default for `{}` must be pure", ident.node),
                            def_expr.span,
                        ));
                    }
                    defaults.insert(ident.node, def_expr);
                }
            }
            other => {
                return Err(Diagnostic::error(
                    "L023",
                    format!(
                        "unsupported map destructuring key `:{other}` (only `:keys` and `:or` are supported)"
                    ),
                    k.span,
                ));
            }
        }
    }

    let keys = keys.ok_or_else(|| {
        Diagnostic::error("L023", "map destructuring requires `:keys [a b ...]`", span)
    })?;
    Ok((keys, defaults))
}

fn parse_let_pattern(sexpr: &Spanned<SExpr>, form_name: &str) -> Result<LetPattern, Diagnostic> {
    match &sexpr.node {
        SExpr::Symbol(s) if s == "_" => Ok(LetPattern::Wildcard),
        SExpr::Symbol(_) => Ok(LetPattern::Ident(expect_ident(sexpr, form_name)?)),
        SExpr::Map(entries) => {
            let (keys, defaults) = parse_keys_destructuring(entries, sexpr.span)?;
            Ok(LetPattern::Keys { keys, defaults })
        }
        SExpr::Vector(elems) => {
            let mut items = Vec::new();
            let mut rest = None;
            let mut i = 0;
            while i < elems.len() {
                if matches!(&elems[i].node, SExpr::Symbol(s) if s == "&") {
                    if i + 2 != elems.len() {
                        return Err(Diagnostic::error(
                            "L023",
                            format!(
                                "`&` in `{form_name}` vector destructuring must be followed by exactly one rest binding pattern"
                            ),
                            elems[i].span,
                        ));
                    }
                    let rest_pat = parse_let_pattern(&elems[i + 1], form_name)?;
                    rest = Some(Box::new(rest_pat));
                    break;
                }
                items.push(parse_let_pattern(&elems[i], form_name)?);
                i += 1;
            }
            Ok(LetPattern::Vector { items, rest })
        }
        other => Err(Diagnostic::error(
            "L023",
            format!(
                "`{form_name}` binding target must be a symbol, `_`, `[a b & more]`, or `{{:keys [...] :or {{...}}}}`, got {}",
                other.kind_name()
            ),
            sexpr.span,
        )),
    }
}

fn lower_let(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() < 3 {
        return Err(Diagnostic::error(
            "L022",
            "`let` expects `(let [name expr ...] body...)`",
            span,
        ));
    }
    let SExpr::Vector(raw_bindings) = &items[1].node else {
        return Err(Diagnostic::error(
            "L023",
            "`let` bindings must be a vector `[...]`",
            items[1].span,
        ));
    };
    if !raw_bindings.len().is_multiple_of(2) {
        return Err(Diagnostic::error(
            "L023",
            "`let` bindings vector must have an even number of forms",
            items[1].span,
        ));
    }
    FUTURES.with(|f| f.borrow_mut().push(BTreeMap::new()));
    FUTURE_DEPTHS.with(|d| d.borrow_mut().push(IN_CALLBACK.with(|c| c.get())));
    let lowered = lower_let_bindings_and_body(raw_bindings, &items[2..], span);
    // A future no one reads still runs: the block waits for every branch before going on.
    FUTURES.with(|f| f.borrow_mut().pop());
    FUTURE_DEPTHS.with(|d| d.borrow_mut().pop());
    lowered
}

fn lower_let_bindings_and_body(
    raw_bindings: &[Spanned<SExpr>],
    body: &[Spanned<SExpr>],
    span: Span,
) -> Result<Spanned<Expr>, Diagnostic> {
    let is_future = |s: &Spanned<SExpr>| {
        matches!(&s.node, SExpr::List(items)
            if matches!(items.first().map(|h| &h.node), Some(SExpr::Symbol(h)) if h == "future"))
    };
    let mut bindings = Vec::with_capacity(raw_bindings.len() / 2);
    let mut idx = 0;
    while idx < raw_bindings.len() {
        if !is_future(&raw_bindings[idx + 1]) {
            // A future's name stays the future's for the rest of the `let`.
            if let Some(name) = symbols_of(&raw_bindings[idx]).into_iter().find(|n| {
                FUTURES.with(|f| {
                    f.borrow()
                        .last()
                        .is_some_and(|frame| frame.contains_key(*n))
                })
            }) {
                return Err(Diagnostic::error(
                    "L012",
                    format!(
                        "`{name}` is a future of this `let`; bind the value under another name"
                    ),
                    raw_bindings[idx].span,
                ));
            }
            let value = lower_expr(&raw_bindings[idx + 1])?;
            bindings.extend(destructure(&raw_bindings[idx], value, "let")?);
            idx += 2;
            continue;
        }
        // A run of `(future ...)` bindings is one parallel block: each future a branch,
        // bound to a name that reads the branch's value. None of them sees another.
        let mut branches = Vec::new();
        let mut names = Vec::new();
        let group_start = raw_bindings[idx].span;
        while idx < raw_bindings.len() && is_future(&raw_bindings[idx + 1]) {
            let name = expect_ident(&raw_bindings[idx], "future binding name")?;
            let SExpr::List(fitems) = &raw_bindings[idx + 1].node else {
                unreachable!()
            };
            if fitems.len() < 2 {
                return Err(Diagnostic::error(
                    "L022",
                    "`future` expects a body: `(future expr ...)`",
                    raw_bindings[idx + 1].span,
                ));
            }
            let value = lower_implicit_do(&fitems[1..])?;
            branches.push(ParallelBinding {
                name: name.clone(),
                value,
            });
            // The later futures of the group see this one's name, but they run
            // alongside it: they may not read it (an empty group marks it).
            FUTURES.with(|f| {
                if let Some(frame) = f.borrow_mut().last_mut() {
                    frame.insert(name.node.clone(), String::new());
                }
            });
            names.push(name);
            idx += 2;
        }
        let group_name = format!("{FUTURES_PREFIX}{}", group_start.start);
        bindings.push(LetBinding {
            pattern: LetPattern::Ident(Spanned::new(group_name.clone(), group_start)),
            value: Spanned::new(Expr::Parallel { branches }, group_start),
        });
        // `@name` reads the branch's value off the group's result.
        for name in names {
            FUTURES.with(|f| {
                if let Some(frame) = f.borrow_mut().last_mut() {
                    frame.insert(name.node.clone(), group_name.clone());
                }
            });
        }
    }
    let body = Box::new(lower_implicit_do(body)?);
    Ok(Spanned::new(Expr::Let { bindings, body }, span))
}

/// Every symbol in a binding pattern.
fn symbols_of(pattern: &Spanned<SExpr>) -> Vec<&str> {
    match &pattern.node {
        SExpr::Symbol(s) => vec![s.as_str()],
        SExpr::Vector(items) | SExpr::List(items) => items.iter().flat_map(symbols_of).collect(),
        SExpr::Map(entries) => entries
            .iter()
            .flat_map(|(k, v)| symbols_of(k).into_iter().chain(symbols_of(v)))
            .collect(),
        _ => Vec::new(),
    }
}

/// `(deref x)` / `@x`: only of a future bound in an enclosing `let`.
fn lower_deref(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    let refused = || {
        Diagnostic::error(
            "L010",
            "`@` / `deref` reads a future bound in the same `let`; there is nothing else to deref",
            span,
        )
        .with_hint("`(let [a (future (agent/call ...))] ... @a)`")
    };
    let [_, target] = items else {
        return Err(refused());
    };
    let SExpr::Symbol(name) = &target.node else {
        return Err(refused());
    };
    let group = FUTURES.with(|f| {
        f.borrow()
            .iter()
            .rev()
            .find_map(|frame| frame.get(name).cloned())
    });
    let Some(group) = group else {
        return Err(refused());
    };
    // A callback may run any number of times, or none: the check that raises a failed
    // future's error at its `@` has no single place in it. A future the callback's own body
    // declares is read there as anywhere.
    let declared_at = FUTURES.with(|f| {
        f.borrow()
            .iter()
            .rposition(|frame| frame.contains_key(name))
            .and_then(|i| FUTURE_DEPTHS.with(|d| d.borrow().get(i).copied()))
    });
    if declared_at.is_some_and(|depth| IN_CALLBACK.with(|c| c.get()) > depth) {
        return Err(Diagnostic::error(
            "L010",
            format!("`@{name}` inside a callback `fn`: read the future before it"),
            span,
        )
        .with_hint(format!("`(let [v @{name}] (mapv (fn [x] ... v ...) xs))`")));
    }
    if group.is_empty() {
        return Err(Diagnostic::error(
            "L010",
            format!("`@{name}` in a future of the same group: the futures of a group run alongside each other"),
            span,
        )
        .with_hint(format!("read `@{name}` after the group, or bind it before the futures")));
    }
    Ok(pure(
        PureOp::Deref,
        vec![future_read(name, &group, target.span)],
        span,
    ))
}

/// What `@name` reads: the branch `name` of its futures group's result.
pub(crate) fn future_read(name: &str, group: &str, span: Span) -> Spanned<Expr> {
    Spanned::new(
        Expr::KeywordLookup {
            key: name.to_string(),
            target: Box::new(Spanned::new(Expr::Path(PathExpr::from_symbol(group)), span)),
            default: None,
        },
        span,
    )
}

/// The name of a futures group's binding: an internal name, so it names no step.
pub(crate) const FUTURES_PREFIX: &str = "__futures_";

/// `(loop [b1 i1 ...] body...)`: a durable loop (`LoopExpr`). Its body must contain an effect
/// or a wait, since a pure loop could run forever where nothing would stop it; iterating over
/// data is `reduce`. A `recur` may only be in tail position, with one value per binding.
fn lower_loop(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() < 3 {
        return Err(Diagnostic::error(
            "L022",
            "`loop` expects `(loop [name init ...] body...)`",
            span,
        ));
    }
    let SExpr::Vector(raw_bindings) = &items[1].node else {
        return Err(Diagnostic::error(
            "L023",
            "`loop` bindings must be a vector `[...]`",
            items[1].span,
        ));
    };
    if !raw_bindings.len().is_multiple_of(2) {
        return Err(Diagnostic::error(
            "L023",
            "`loop` bindings vector must have an even number of forms",
            items[1].span,
        ));
    }
    let mut bindings = Vec::with_capacity(raw_bindings.len() / 2);
    let mut idx = 0;
    while idx < raw_bindings.len() {
        let value = lower_expr(&raw_bindings[idx + 1])?;
        let mut one = destructure(&raw_bindings[idx], value, "loop")?;
        if one.len() != 1 {
            return Err(Diagnostic::error(
                "L023",
                "a `loop` binding is a name or a destructuring without `:as`",
                raw_bindings[idx].span,
            ));
        }
        bindings.push(one.remove(0));
        idx += 2;
    }
    LOOP_ARITIES.with(|a| a.borrow_mut().push(bindings.len()));
    let body = lower_implicit_do(&items[2..]);
    LOOP_ARITIES.with(|a| a.borrow_mut().pop());
    let body = body?;
    check_recur_tails(&body, true, bindings.len())?;
    if !body.node.is_effectful() {
        return Err(Diagnostic::error(
            "L010",
            "a `loop` must contain an effect or a wait: a pure loop is refused",
            span,
        )
        .with_hint(
            "iterate over data with `(reduce (fn [acc x] ...) init coll)`; a `loop` is for work that calls agents or waits, like paging through an API",
        ));
    }
    Ok(Spanned::new(
        Expr::Loop(LoopExpr {
            id: None,
            name: None,
            bindings,
            timeout_ms: None,
            durable: None,
            breakpoint: None,
            body: Box::new(body),
        }),
        span,
    ))
}

/// `(recur args...)`: only inside a `loop`.
fn lower_recur(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if LOOP_ARITIES.with(|a| a.borrow().is_empty()) {
        return Err(Diagnostic::error(
            "L010",
            "`recur` is only allowed in tail position of a `loop`",
            span,
        )
        .with_hint("there is no recursion: loop with `(loop [x init] ... (recur next))`"));
    }
    let args = items[1..]
        .iter()
        .map(lower_expr)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Spanned::new(Expr::Recur(args), span))
}

/// Refuse a `recur` that is not in tail position of the loop being parsed, or that does not
/// give one value per binding. A nested `loop` checked its own.
fn check_recur_tails(e: &Spanned<Expr>, tail: bool, arity: usize) -> Result<(), Diagnostic> {
    let check = |x: &Spanned<Expr>, t: bool| check_recur_tails(x, t, arity);
    match &e.node {
        Expr::Recur(args) => {
            if !tail {
                return Err(Diagnostic::error(
                    "L010",
                    "`recur` must be in tail position of its `loop`",
                    e.span,
                ));
            }
            if args.len() != arity {
                return Err(Diagnostic::error(
                    "L022",
                    format!(
                        "`recur` gives {} value(s), but its `loop` has {} binding(s)",
                        args.len(),
                        arity
                    ),
                    e.span,
                ));
            }
            for a in args {
                check(a, false)?;
            }
            Ok(())
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            check(cond, false)?;
            check(then_branch, tail)?;
            match else_branch {
                Some(el) => check(el, tail),
                None => Ok(()),
            }
        }
        Expr::Let { bindings, body } => {
            for b in bindings {
                check(&b.value, false)?;
            }
            check(body, tail)
        }
        Expr::Do(forms) => {
            let n = forms.len();
            for (i, f) in forms.iter().enumerate() {
                check(f, tail && i + 1 == n)?;
            }
            Ok(())
        }
        Expr::Cond { arms, else_branch } => {
            for (t, a) in arms {
                check(t, false)?;
                check(a, tail)?;
            }
            match else_branch {
                Some(el) => check(el, tail),
                None => Ok(()),
            }
        }
        Expr::Case {
            scrutinee,
            arms,
            else_branch,
        } => {
            check(scrutinee, false)?;
            for (_, a) in arms {
                check(a, tail)?;
            }
            match else_branch {
                Some(el) => check(el, tail),
                None => Ok(()),
            }
        }
        // A nested loop's body has its own `recur`s; its bindings are not in tail position.
        Expr::Loop(l) => {
            for b in &l.bindings {
                check(&b.value, false)?;
            }
            Ok(())
        }
        other => {
            // Anywhere else (a callback, a step's argument, a `wf/try` body) is not a tail. A
            // nested loop's own `recur`s are gone once it expands, so any left is misplaced.
            fn find_recur(k: &Spanned<super::kernel::KExpr>) -> Option<Span> {
                if matches!(k.node, super::kernel::KExpr::Recur(_)) {
                    return Some(k.span);
                }
                k.node.children().into_iter().find_map(find_recur)
            }
            let expanded = super::kernel::expand(&Spanned::new(other.clone(), e.span));
            match find_recur(&expanded) {
                Some(at) => Err(Diagnostic::error(
                    "L010",
                    "`recur` must be in tail position of its `loop`",
                    at,
                )),
                None => Ok(()),
            }
        }
    }
}

fn lower_do(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() < 2 {
        return Err(Diagnostic::error(
            "L022",
            "`do` expects at least one expression",
            span,
        ));
    }
    let mut exprs = Vec::with_capacity(items.len() - 1);
    for item in &items[1..] {
        exprs.push(lower_expr(item)?);
    }
    Ok(Spanned::new(Expr::Do(exprs), span))
}

fn lower_if(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 3 && items.len() != 4 {
        return Err(Diagnostic::error(
            "L022",
            "`if` expects `(if cond then)` or `(if cond then else)`",
            span,
        ));
    }
    let cond = Box::new(lower_expr(&items[1])?);
    let then_branch = Box::new(lower_expr(&items[2])?);
    let else_branch = items.get(3).map(lower_expr).transpose()?.map(Box::new);
    Ok(Spanned::new(
        Expr::If {
            cond,
            then_branch,
            else_branch,
        },
        span,
    ))
}

fn lower_when(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() < 3 {
        return Err(Diagnostic::error(
            "L022",
            "`when` expects `(when cond body...)`",
            span,
        ));
    }
    let cond = Box::new(lower_expr(&items[1])?);
    let then_branch = Box::new(lower_implicit_do(&items[2..])?);
    Ok(Spanned::new(
        Expr::If {
            cond,
            then_branch,
            else_branch: None,
        },
        span,
    ))
}

fn lower_if_let(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 3 && items.len() != 4 {
        return Err(Diagnostic::error(
            "L022",
            "`if-let` expects `(if-let [x expr] then)` or `(if-let [x expr] then else)`",
            span,
        ));
    }
    let (pattern, val_expr) = parse_if_let_binding(&items[1], "if-let")?;
    let then_expr = lower_expr(&items[2])?;
    let else_sexpr = items.get(3);
    let else_expr = else_sexpr.map(lower_expr).transpose()?;
    build_if_let_desugar(pattern, val_expr, then_expr, else_sexpr, else_expr, span)
}

fn lower_when_let(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() < 3 {
        return Err(Diagnostic::error(
            "L022",
            "`when-let` expects `(when-let [x expr] body...)`",
            span,
        ));
    }
    let (pattern, val_expr) = parse_if_let_binding(&items[1], "when-let")?;
    let then_expr = lower_implicit_do(&items[2..])?;
    build_if_let_desugar(pattern, val_expr, then_expr, None, None, span)
}

fn parse_if_let_binding(
    binding_sexpr: &Spanned<SExpr>,
    form_name: &str,
) -> Result<(LetPattern, Spanned<Expr>), Diagnostic> {
    let SExpr::Vector(parts) = &binding_sexpr.node else {
        return Err(Diagnostic::error(
            "L023",
            format!("`{form_name}` binding must be a 2-element vector `[x expr]`"),
            binding_sexpr.span,
        ));
    };
    if parts.len() != 2 {
        return Err(Diagnostic::error(
            "L023",
            format!(
                "`{form_name}` requires exactly 1 binding pair `[x expr]`, got {} forms",
                parts.len()
            ),
            binding_sexpr.span,
        ));
    }
    let pattern = parse_let_pattern(&parts[0], form_name)?;
    let val_expr = lower_expr(&parts[1])?;
    Ok((pattern, val_expr))
}

fn build_if_let_desugar(
    pattern: LetPattern,
    val_expr: Spanned<Expr>,
    then_expr: Spanned<Expr>,
    else_sexpr: Option<&Spanned<SExpr>>,
    else_expr: Option<Spanned<Expr>>,
    span: Span,
) -> Result<Spanned<Expr>, Diagnostic> {
    match pattern {
        LetPattern::Ident(name) => {
            // Preserve exact scoping when `else` mentions the same identifier
            // (shadowing an outer binding or reporting unbound in `else`).
            let needs_temp = else_sexpr.is_some_and(|el| sexpr_mentions_symbol(el, &name.node));
            if !needs_temp {
                let cond_ref = Spanned::new(
                    Expr::Path(PathExpr {
                        root: name.node.clone(),
                        segments: Vec::new(),
                    }),
                    name.span,
                );
                let if_expr = Spanned::new(
                    Expr::If {
                        cond: Box::new(cond_ref),
                        then_branch: Box::new(then_expr),
                        else_branch: else_expr.map(Box::new),
                    },
                    span,
                );
                Ok(Spanned::new(
                    Expr::Let {
                        bindings: vec![LetBinding {
                            pattern: LetPattern::Ident(name),
                            value: val_expr,
                        }],
                        body: Box::new(if_expr),
                    },
                    span,
                ))
            } else {
                let tmp_name = format!("__if_let_{}", name.node);
                let tmp_ident = Spanned::new(tmp_name.clone(), name.span);
                let tmp_ref = Spanned::new(
                    Expr::Path(PathExpr {
                        root: tmp_name,
                        segments: Vec::new(),
                    }),
                    name.span,
                );
                let then_with_bind = Spanned::new(
                    Expr::Let {
                        bindings: vec![LetBinding {
                            pattern: LetPattern::Ident(name),
                            value: tmp_ref.clone(),
                        }],
                        body: Box::new(then_expr),
                    },
                    span,
                );
                let if_expr = Spanned::new(
                    Expr::If {
                        cond: Box::new(tmp_ref),
                        then_branch: Box::new(then_with_bind),
                        else_branch: else_expr.map(Box::new),
                    },
                    span,
                );
                Ok(Spanned::new(
                    Expr::Let {
                        bindings: vec![LetBinding {
                            pattern: LetPattern::Ident(tmp_ident),
                            value: val_expr,
                        }],
                        body: Box::new(if_expr),
                    },
                    span,
                ))
            }
        }
        other_pattern @ (LetPattern::Keys { .. } | LetPattern::Vector { .. }) => {
            let tmp_name = "__if_let".to_string();
            let tmp_ident = Spanned::new(tmp_name.clone(), span);
            let tmp_ref = Spanned::new(
                Expr::Path(PathExpr {
                    root: tmp_name,
                    segments: Vec::new(),
                }),
                span,
            );
            let then_with_bind = Spanned::new(
                Expr::Let {
                    bindings: vec![LetBinding {
                        pattern: other_pattern,
                        value: tmp_ref.clone(),
                    }],
                    body: Box::new(then_expr),
                },
                span,
            );
            let if_expr = Spanned::new(
                Expr::If {
                    cond: Box::new(tmp_ref),
                    then_branch: Box::new(then_with_bind),
                    else_branch: else_expr.map(Box::new),
                },
                span,
            );
            Ok(Spanned::new(
                Expr::Let {
                    bindings: vec![LetBinding {
                        pattern: LetPattern::Ident(tmp_ident),
                        value: val_expr,
                    }],
                    body: Box::new(if_expr),
                },
                span,
            ))
        }
        LetPattern::Wildcard => {
            let tmp_name = "__if_let".to_string();
            let tmp_ident = Spanned::new(tmp_name.clone(), span);
            let tmp_ref = Spanned::new(
                Expr::Path(PathExpr {
                    root: tmp_name,
                    segments: Vec::new(),
                }),
                span,
            );
            let if_expr = Spanned::new(
                Expr::If {
                    cond: Box::new(tmp_ref),
                    then_branch: Box::new(then_expr),
                    else_branch: else_expr.map(Box::new),
                },
                span,
            );
            Ok(Spanned::new(
                Expr::Let {
                    bindings: vec![LetBinding {
                        pattern: LetPattern::Ident(tmp_ident),
                        value: val_expr,
                    }],
                    body: Box::new(if_expr),
                },
                span,
            ))
        }
    }
}

fn sexpr_mentions_symbol(sexpr: &Spanned<SExpr>, sym: &str) -> bool {
    match &sexpr.node {
        SExpr::Symbol(s) => s == sym,
        SExpr::List(items) | SExpr::Vector(items) | SExpr::Set(items) => {
            items.iter().any(|i| sexpr_mentions_symbol(i, sym))
        }
        SExpr::Map(entries) => entries
            .iter()
            .any(|(k, v)| sexpr_mentions_symbol(k, sym) || sexpr_mentions_symbol(v, sym)),
        SExpr::Quote(inner) => sexpr_mentions_symbol(inner, sym),
        _ => false,
    }
}

fn lower_first_or_second(
    items: &[Spanned<SExpr>],
    index: i64,
    name: &str,
    span: Span,
) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 2 {
        return Err(Diagnostic::error(
            "L022",
            format!("`{name}` expects exactly 1 argument: `({name} coll)`"),
            span,
        ));
    }
    let op = if index == 0 {
        PureOp::First
    } else {
        PureOp::Second
    };
    Ok(pure(op, vec![lower_expr(&items[1])?], span))
}

fn lower_update(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() < 4 {
        return Err(Diagnostic::error(
            "L022",
            "`update` expects `(update m k f extra-args...)`",
            span,
        ));
    }
    let map_expr = lower_expr(&items[1])?;
    let key_expr = lower_expr(&items[2])?;
    let fn_sexpr = &items[3];
    let extra_sexprs = &items[4..];

    // Evaluate `m` and `k` once in local bindings so nested updates or expressions
    // never evaluate their target twice.
    let m_name = "__upd_m".to_string();
    let k_name = "__upd_k".to_string();
    let m_ref = Spanned::new(
        Expr::Path(PathExpr {
            root: m_name.clone(),
            segments: Vec::new(),
        }),
        items[1].span,
    );
    let k_ref = Spanned::new(
        Expr::Path(PathExpr {
            root: k_name.clone(),
            segments: Vec::new(),
        }),
        items[2].span,
    );
    let current_val = Spanned::new(
        Expr::PureCall {
            op: PureOp::Get,
            args: vec![m_ref.clone(), k_ref.clone()],
        },
        span,
    );

    let updated_val = if let SExpr::List(fn_items) = &fn_sexpr.node
        && matches!(fn_items.first().map(|s| &s.node), Some(SExpr::Symbol(s)) if s == "fn")
    {
        let arity = 1 + extra_sexprs.len();
        let (params, body) = parse_inline_fn(fn_sexpr, arity, arity, "`update`")?;
        let mut fn_bindings = Vec::with_capacity(arity);
        fn_bindings.push(LetBinding {
            pattern: if params[0].node == "_" {
                LetPattern::Wildcard
            } else {
                LetPattern::Ident(params[0].clone())
            },
            value: current_val,
        });
        for (param, extra) in params.iter().skip(1).zip(extra_sexprs.iter()) {
            fn_bindings.push(LetBinding {
                pattern: if param.node == "_" {
                    LetPattern::Wildcard
                } else {
                    LetPattern::Ident(param.clone())
                },
                value: lower_expr(extra)?,
            });
        }
        Spanned::new(
            Expr::Let {
                bindings: fn_bindings,
                body: Box::new(body),
            },
            span,
        )
    } else {
        // Desugar `(update m k f extra...)` to `(f (get __upd_m __upd_k) extra...)`
        // so PureOps (`inc`, `+`, `conj`, `assoc`, ...), `:keyword`, `defn-` helpers,
        // `first`/`second`, and `str/*` all work uniformly.
        let get_sexpr = Spanned::new(
            SExpr::List(vec![
                Spanned::new(SExpr::Symbol("get".to_string()), span),
                Spanned::new(SExpr::Symbol(m_name.clone()), items[1].span),
                Spanned::new(SExpr::Symbol(k_name.clone()), items[2].span),
            ]),
            span,
        );
        let mut call_items = Vec::with_capacity(2 + extra_sexprs.len());
        call_items.push(fn_sexpr.clone());
        call_items.push(get_sexpr);
        call_items.extend_from_slice(extra_sexprs);
        lower_expr(&Spanned::new(SExpr::List(call_items), span))?
    };

    let assoc_expr = Spanned::new(
        Expr::PureCall {
            op: PureOp::Assoc,
            args: vec![m_ref, k_ref, updated_val],
        },
        span,
    );

    Ok(Spanned::new(
        Expr::Let {
            bindings: vec![
                LetBinding {
                    pattern: LetPattern::Ident(Spanned::new(m_name, items[1].span)),
                    value: map_expr,
                },
                LetBinding {
                    pattern: LetPattern::Ident(Spanned::new(k_name, items[2].span)),
                    value: key_expr,
                },
            ],
            body: Box::new(assoc_expr),
        },
        span,
    ))
}

fn lower_update_in(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() < 4 {
        return Err(Diagnostic::error(
            "L022",
            "`update-in` expects `(update-in m ks f extra-args...)`",
            span,
        ));
    }
    let map_expr = lower_expr(&items[1])?;
    let ks_expr = lower_expr(&items[2])?;
    let fn_sexpr = &items[3];
    let extra_sexprs = &items[4..];

    let m_name = "__updin_m".to_string();
    let ks_name = "__updin_ks".to_string();
    let m_ref = Spanned::new(
        Expr::Path(PathExpr {
            root: m_name.clone(),
            segments: Vec::new(),
        }),
        items[1].span,
    );
    let ks_ref = Spanned::new(
        Expr::Path(PathExpr {
            root: ks_name.clone(),
            segments: Vec::new(),
        }),
        items[2].span,
    );
    let current_val = Spanned::new(
        Expr::PureCall {
            op: PureOp::GetIn,
            args: vec![m_ref.clone(), ks_ref.clone()],
        },
        span,
    );

    let updated_val = if let SExpr::List(fn_items) = &fn_sexpr.node
        && matches!(fn_items.first().map(|s| &s.node), Some(SExpr::Symbol(s)) if s == "fn")
    {
        let arity = 1 + extra_sexprs.len();
        let (params, body) = parse_inline_fn(fn_sexpr, arity, arity, "`update-in`")?;
        let mut fn_bindings = Vec::with_capacity(arity);
        fn_bindings.push(LetBinding {
            pattern: if params[0].node == "_" {
                LetPattern::Wildcard
            } else {
                LetPattern::Ident(params[0].clone())
            },
            value: current_val,
        });
        for (param, extra) in params.iter().skip(1).zip(extra_sexprs.iter()) {
            fn_bindings.push(LetBinding {
                pattern: if param.node == "_" {
                    LetPattern::Wildcard
                } else {
                    LetPattern::Ident(param.clone())
                },
                value: lower_expr(extra)?,
            });
        }
        Spanned::new(
            Expr::Let {
                bindings: fn_bindings,
                body: Box::new(body),
            },
            span,
        )
    } else {
        let get_in_sexpr = Spanned::new(
            SExpr::List(vec![
                Spanned::new(SExpr::Symbol("get-in".to_string()), span),
                Spanned::new(SExpr::Symbol(m_name.clone()), items[1].span),
                Spanned::new(SExpr::Symbol(ks_name.clone()), items[2].span),
            ]),
            span,
        );
        let mut call_items = Vec::with_capacity(2 + extra_sexprs.len());
        call_items.push(fn_sexpr.clone());
        call_items.push(get_in_sexpr);
        call_items.extend_from_slice(extra_sexprs);
        lower_expr(&Spanned::new(SExpr::List(call_items), span))?
    };

    let assoc_in_expr = Spanned::new(
        Expr::PureCall {
            op: PureOp::AssocIn,
            args: vec![m_ref, ks_ref, updated_val],
        },
        span,
    );

    Ok(Spanned::new(
        Expr::Let {
            bindings: vec![
                LetBinding {
                    pattern: LetPattern::Ident(Spanned::new(m_name, items[1].span)),
                    value: map_expr,
                },
                LetBinding {
                    pattern: LetPattern::Ident(Spanned::new(ks_name, items[2].span)),
                    value: ks_expr,
                },
            ],
            body: Box::new(assoc_in_expr),
        },
        span,
    ))
}

fn thread_one_step(
    form: &Spanned<SExpr>,
    arg: Spanned<SExpr>,
    thread_first: bool,
    macro_name: &str,
    span: Span,
) -> Result<Spanned<SExpr>, Diagnostic> {
    match &form.node {
        SExpr::List(form_items) => {
            if form_items.is_empty() {
                return Err(Diagnostic::error(
                    "L011",
                    format!("empty list `()` inside `{macro_name}` threading form"),
                    form.span,
                ));
            }
            let mut threaded = Vec::with_capacity(form_items.len() + 1);
            if thread_first {
                threaded.push(form_items[0].clone());
                threaded.push(arg);
                threaded.extend_from_slice(&form_items[1..]);
            } else {
                threaded.extend_from_slice(form_items);
                threaded.push(arg);
            }
            Ok(Spanned::new(SExpr::List(threaded), span.merge(form.span)))
        }
        _ => Ok(Spanned::new(
            SExpr::List(vec![form.clone(), arg]),
            span.merge(form.span),
        )),
    }
}

fn lower_some_thread(
    items: &[Spanned<SExpr>],
    thread_first: bool,
    span: Span,
) -> Result<Spanned<Expr>, Diagnostic> {
    let name = if thread_first { "some->" } else { "some->>" };
    if items.len() < 2 {
        return Err(Diagnostic::error(
            "L022",
            format!("`{name}` expects at least 1 initial expression: `({name} x form1 ...)`"),
            span,
        ));
    }
    if items.len() == 2 {
        return lower_expr(&items[1]);
    }
    let tmp = "__some_thread".to_string();
    let tmp_sym = Spanned::new(SExpr::Symbol(tmp.clone()), span);
    let mut step_exprs: Vec<Spanned<Expr>> = Vec::with_capacity(items.len() - 1);
    step_exprs.push(lower_expr(&items[1])?);
    for form in &items[2..] {
        let threaded = thread_one_step(form, tmp_sym.clone(), thread_first, name, span)?;
        step_exprs.push(lower_expr(&threaded)?);
    }

    // Build nested right-to-left:
    // `(let [__some_thread e0] (if (nil? __some_thread) nil (let [__some_thread e1] ...)))`
    let mut acc = step_exprs.pop().unwrap();
    while let Some(prev) = step_exprs.pop() {
        let prev_span = prev.span;
        let tmp_ref = Spanned::new(
            Expr::Path(PathExpr {
                root: tmp.clone(),
                segments: Vec::new(),
            }),
            prev_span,
        );
        let nil_check = Spanned::new(
            Expr::PureCall {
                op: PureOp::NilPred,
                args: vec![tmp_ref],
            },
            prev_span,
        );
        let guarded = Spanned::new(
            Expr::If {
                cond: Box::new(nil_check),
                then_branch: Box::new(Spanned::new(Expr::Nil, prev_span)),
                else_branch: Some(Box::new(acc)),
            },
            span,
        );
        acc = Spanned::new(
            Expr::Let {
                bindings: vec![LetBinding {
                    pattern: LetPattern::Ident(Spanned::new(tmp.clone(), prev_span)),
                    value: prev,
                }],
                body: Box::new(guarded),
            },
            span,
        );
    }
    Ok(acc)
}

fn lower_cond_thread(
    items: &[Spanned<SExpr>],
    thread_first: bool,
    span: Span,
) -> Result<Spanned<Expr>, Diagnostic> {
    let name = if thread_first { "cond->" } else { "cond->>" };
    if items.len() < 2 || !(items.len() - 2).is_multiple_of(2) {
        return Err(Diagnostic::error(
            "L022",
            format!("`{name}` expects `({name} expr test1 form1 test2 form2 ...)`"),
            span,
        ));
    }
    if items.len() == 2 {
        return lower_expr(&items[1]);
    }
    let tmp = "__cond_thread".to_string();
    let tmp_sym = Spanned::new(SExpr::Symbol(tmp.clone()), span);
    let tmp_ref = Spanned::new(
        Expr::Path(PathExpr {
            root: tmp.clone(),
            segments: Vec::new(),
        }),
        span,
    );
    let mut bindings = Vec::with_capacity(1 + (items.len() - 2) / 2);
    bindings.push(LetBinding {
        pattern: LetPattern::Ident(Spanned::new(tmp.clone(), items[1].span)),
        value: lower_expr(&items[1])?,
    });
    for pair in items[2..].as_chunks::<2>().0 {
        let test = lower_expr(&pair[0])?;
        let threaded = thread_one_step(&pair[1], tmp_sym.clone(), thread_first, name, span)?;
        let then_expr = lower_expr(&threaded)?;
        let step_if = Spanned::new(
            Expr::If {
                cond: Box::new(test),
                then_branch: Box::new(then_expr),
                else_branch: Some(Box::new(tmp_ref.clone())),
            },
            pair[0].span.merge(pair[1].span),
        );
        bindings.push(LetBinding {
            pattern: LetPattern::Ident(Spanned::new(tmp.clone(), pair[1].span)),
            value: step_if,
        });
    }
    Ok(Spanned::new(
        Expr::Let {
            bindings,
            body: Box::new(tmp_ref),
        },
        span,
    ))
}

fn lower_mapcat(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 3 {
        return Err(Diagnostic::error(
            "L022",
            "`mapcat` expects `(mapcat f coll)`",
            span,
        ));
    }
    let (mut params, body) = parse_callback_fn(&items[1], 1, 1, true, true, "`mapcat`")?;
    let item_var = params.remove(0);
    let collection = Box::new(lower_expr(&items[2])?);
    Ok(Spanned::new(
        Expr::Coll {
            op: CollOp::Mapcat,
            params: vec![item_var],
            body: Box::new(body),
            collection,
            init: None,
        },
        span,
    ))
}

fn lower_some(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 3 {
        return Err(Diagnostic::error(
            "L022",
            "`some` expects `(some pred coll)`",
            span,
        ));
    }
    let (mut params, predicate) = parse_callback_fn(&items[1], 1, 1, true, true, "`some`")?;
    let item_var = params.remove(0);
    let collection = Box::new(lower_expr(&items[2])?);
    Ok(Spanned::new(
        Expr::Coll {
            op: CollOp::Some,
            params: vec![item_var],
            body: Box::new(predicate),
            collection,
            init: None,
        },
        span,
    ))
}

fn lower_every(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 3 {
        return Err(Diagnostic::error(
            "L022",
            "`every?` expects `(every? pred coll)`",
            span,
        ));
    }
    let (mut params, predicate) = parse_callback_fn(&items[1], 1, 1, true, true, "`every?`")?;
    let item_var = params.remove(0);
    let collection = Box::new(lower_expr(&items[2])?);
    Ok(Spanned::new(
        Expr::Coll {
            op: CollOp::Every,
            params: vec![item_var],
            body: Box::new(predicate),
            collection,
            init: None,
        },
        span,
    ))
}

fn lower_sort_by(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 3 && items.len() != 4 {
        return Err(Diagnostic::error(
            "L022",
            "`sort-by` expects `(sort-by key-fn coll)` or `(sort-by key-fn comparator coll)`",
            span,
        ));
    }
    let (mut params, key_expr) = parse_callback_fn(&items[1], 1, 1, true, true, "`sort-by`")?;
    let item_var = params.remove(0);
    let by = match items.len() {
        4 => comparator(&items[2], "sort-by")?,
        _ => Comparator::default(),
    };
    let collection = lower_expr(items.last().unwrap())?;
    Ok(sorted(item_var, key_expr, collection, by, span))
}

/// How a comparator argument sorts.
#[derive(Clone, Copy, Default)]
struct Comparator {
    descending: bool,
    /// `<` and `>` compare numbers only (anything else is an error); `compare` orders
    /// anything `compare` orders.
    numeric: bool,
}

/// A comparator argument: `<` or `compare` sort ascending, `>` descending. Any other
/// comparator function is not supported.
fn comparator(sexpr: &Spanned<SExpr>, form: &str) -> Result<Comparator, Diagnostic> {
    match &sexpr.node {
        SExpr::Symbol(s) if s == "compare" => Ok(Comparator::default()),
        SExpr::Symbol(s) if s == "<" => Ok(Comparator {
            descending: false,
            numeric: true,
        }),
        SExpr::Symbol(s) if s == ">" => Ok(Comparator {
            descending: true,
            numeric: true,
        }),
        _ => Err(Diagnostic::error(
            "L023",
            format!("`{form}` comparator must be `<`, `>` or `compare`"),
            sexpr.span,
        )
        .with_hint("sort by a key with `(sort-by key-fn coll)`, and descending with `>`")),
    }
}

/// A stable sort by `key_expr`. Descending keeps equal keys in their original order:
/// reverse, sort ascending, reverse.
fn sorted(
    item_var: Spanned<String>,
    key_expr: Spanned<Expr>,
    collection: Spanned<Expr>,
    by: Comparator,
    span: Span,
) -> Spanned<Expr> {
    let descending = by.descending;
    // `(+ k)` is `k` for a number and an error for anything else, as `<` and `>` are.
    let key_expr = if by.numeric {
        pure(PureOp::Add, vec![key_expr], span)
    } else {
        key_expr
    };
    let collection = if descending {
        pure(PureOp::Reverse, vec![collection], span)
    } else {
        collection
    };
    let sort = Spanned::new(
        Expr::Coll {
            op: CollOp::SortBy,
            params: vec![item_var],
            body: Box::new(key_expr),
            collection: Box::new(collection),
            init: None,
        },
        span,
    );
    if descending {
        pure(PureOp::Reverse, vec![sort], span)
    } else {
        sort
    }
}

// ---------------------------------------------------------------------------
// core functions written in terms of the forms above. Each lowers to existing
// expressions, so evaluation, compilation, validation and projection need nothing new.
// ---------------------------------------------------------------------------

fn local(name: &str, span: Span) -> Spanned<Expr> {
    Spanned::new(
        Expr::Path(PathExpr {
            root: name.to_string(),
            segments: Vec::new(),
        }),
        span,
    )
}

fn pure(op: PureOp, args: Vec<Spanned<Expr>>, span: Span) -> Spanned<Expr> {
    Spanned::new(Expr::PureCall { op, args }, span)
}

fn bind(name: &str, value: Spanned<Expr>, span: Span) -> LetBinding {
    LetBinding {
        pattern: LetPattern::Ident(Spanned::new(name.to_string(), span)),
        value,
    }
}

fn let_in(bindings: Vec<LetBinding>, body: Spanned<Expr>, span: Span) -> Spanned<Expr> {
    if bindings.is_empty() {
        return body;
    }
    Spanned::new(
        Expr::Let {
            bindings,
            body: Box::new(body),
        },
        span,
    )
}

fn arity(ok: bool, usage: &str, span: Span) -> Result<(), Diagnostic> {
    if ok {
        return Ok(());
    }
    Err(Diagnostic::error("L022", format!("expected {usage}"), span))
}

/// A callback of exactly `n` parameters: an inline `fn` / `#(...)`, a `defn-` helper, or (for
/// two) a binary core op such as `+` or `max`.
fn parse_fn_of(
    sexpr: &Spanned<SExpr>,
    n: usize,
    context: &str,
) -> Result<(Vec<Spanned<String>>, Spanned<Expr>), Diagnostic> {
    if let SExpr::Symbol(sym) = &sexpr.node {
        if n == 2
            && let Some(op) = PureOp::parse_core_symbol(sym)
            && op.accepts_binary_reduce()
        {
            let params = vec![
                Spanned::new("__a".to_string(), sexpr.span),
                Spanned::new("__b".to_string(), sexpr.span),
            ];
            let body = pure(
                op,
                vec![local("__a", sexpr.span), local("__b", sexpr.span)],
                sexpr.span,
            );
            return Ok((params, body));
        }
        if lookup_helper(sym).is_some() {
            return parse_callback_fn(sexpr, n, n, false, true, context);
        }
    }
    parse_inline_fn(sexpr, n, n, context)
}

/// Call a parsed callback on `args`: bind each parameter to its argument around the body.
fn apply_fn(
    params: Vec<Spanned<String>>,
    body: Spanned<Expr>,
    args: Vec<Spanned<Expr>>,
    span: Span,
) -> Spanned<Expr> {
    let bindings = params
        .into_iter()
        .zip(args)
        .map(|(p, a)| LetBinding {
            pattern: if p.node == "_" {
                LetPattern::Wildcard
            } else {
                LetPattern::Ident(p)
            },
            value: a,
        })
        .collect();
    let_in(bindings, body, span)
}

/// `(map f coll)`: the lazy `map` over one collection, which here is `mapv`.
fn lower_map(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 3 {
        return Err(Diagnostic::error(
            "L022",
            "`map` takes one collection here: `(map f coll)`",
            span,
        )
        .with_hint("to walk several collections in step, index one with `map-indexed` and `nth` the others"));
    }
    // `map` is lazy: its effects would run only when the result is walked. A step
    // inside it is refused; `mapv` or `wf/split` says when it runs.
    match lower_mapv(items, span)? {
        Spanned {
            node:
                Expr::Coll {
                    op: CollOp::Mapv { .. },
                    params,
                    body,
                    collection,
                    ..
                },
            span,
        } => Ok(Spanned::new(
            Expr::Coll {
                op: CollOp::Mapv { lazy: true },
                params,
                body,
                collection,
                init: None,
            },
            span,
        )),
        _ => Err(Diagnostic::error(
            "L010",
            "`map` is lazy, so a step inside it would run only when its result is read",
            span,
        )
        .with_hint(
            "use `(mapv (fn [item] ...) coll)`, or `pmap` for parallel items, to run a step per item",
        )),
    }
}

/// `(remove pred coll)`: `filter` with the predicate negated.
fn lower_remove(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    arity(items.len() == 3, "`(remove pred coll)`", span)?;
    let (mut params, predicate) = parse_callback_fn(&items[1], 1, 1, true, true, "`remove`")?;
    Ok(Spanned::new(
        Expr::Coll {
            op: CollOp::Filter,
            params: vec![params.remove(0)],
            body: Box::new(pure(PureOp::Not, vec![predicate], span)),
            collection: Box::new(lower_expr(&items[2])?),
            init: None,
        },
        span,
    ))
}

/// `(keep f coll)`: the non-nil results of `f`.
fn lower_keep(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    arity(items.len() == 3, "`(keep f coll)`", span)?;
    let (mut params, body) = parse_callback_fn(&items[1], 1, 1, true, true, "`keep`")?;
    let kept = let_in(
        vec![bind("__keep_v", body, span)],
        Spanned::new(
            Expr::If {
                cond: Box::new(pure(PureOp::NilPred, vec![local("__keep_v", span)], span)),
                then_branch: Box::new(Spanned::new(Expr::Nil, span)),
                else_branch: Some(Box::new(Spanned::new(
                    Expr::Vector(vec![local("__keep_v", span)]),
                    span,
                ))),
            },
            span,
        ),
        span,
    );
    Ok(Spanned::new(
        Expr::Coll {
            op: CollOp::Mapcat,
            params: vec![params.remove(0)],
            body: Box::new(kept),
            collection: Box::new(lower_expr(&items[2])?),
            init: None,
        },
        span,
    ))
}

/// `(sort coll)` / `(sort comparator coll)`.
fn lower_sort(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    arity(
        items.len() == 2 || items.len() == 3,
        "`(sort coll)` or `(sort comparator coll)`",
        span,
    )?;
    let by = match items.len() {
        3 => comparator(&items[1], "sort")?,
        _ => Comparator::default(),
    };
    let collection = lower_expr(items.last().unwrap())?;
    Ok(sorted(
        Spanned::new("__sort_x".to_string(), span),
        local("__sort_x", span),
        collection,
        by,
        span,
    ))
}

/// `(into to from)` with a literal `[...]`, `#{...}` or `{...}` target.
fn lower_into(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    arity(items.len() == 3, "`(into to from)`", span)?;
    let target = lower_expr(&items[1])?;
    let from = lower_expr(&items[2])?;
    match &items[1].node {
        SExpr::Vector(_) => Ok(pure(
            PureOp::VecFn,
            vec![pure(PureOp::Concat, vec![target, from], span)],
            span,
        )),
        SExpr::Set(_) => Ok(pure(
            PureOp::SetFn,
            vec![pure(PureOp::Concat, vec![target, from], span)],
            span,
        )),
        SExpr::Map(_) => {
            // `conj` each element onto the map, as `into` does: `[k v]` pairs (later
            // ones winning), maps or nil; anything else is refused.
            let body = pure(
                PureOp::Conj,
                vec![local("__into_acc", span), local("__into_e", span)],
                span,
            );
            Ok(Spanned::new(
                Expr::Coll {
                    op: CollOp::Reduce {
                        empty_identity: None,
                    },
                    params: vec![
                        Spanned::new("__into_acc".to_string(), span),
                        Spanned::new("__into_e".to_string(), span),
                    ],
                    body: Box::new(body),
                    collection: Box::new(from),
                    init: Some(Box::new(target)),
                },
                span,
            ))
        }
        _ => Err(Diagnostic::error(
            "L023",
            "`into` takes a literal `[...]`, `#{...}` or `{...}` target",
            items[1].span,
        )
        .with_hint("to append to a vector you hold, use `(concat v coll)`")),
    }
}

/// `(set coll)`.
fn lower_set(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    arity(items.len() == 2, "`(set coll)`", span)?;
    Ok(pure(PureOp::SetFn, vec![lower_expr(&items[1])?], span))
}

/// `(zipmap ks vs)`: as many entries as the shorter of the two.
fn lower_zipmap(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    arity(items.len() == 3, "`(zipmap keys vals)`", span)?;
    let ks = || local("__zip_k", span);
    let vs = || local("__zip_v", span);
    let n = pure(
        PureOp::Min,
        vec![
            pure(PureOp::Count, vec![ks()], span),
            pure(PureOp::Count, vec![vs()], span),
        ],
        span,
    );
    let body = pure(
        PureOp::Assoc,
        vec![
            local("__zip_acc", span),
            pure(PureOp::Nth, vec![ks(), local("__zip_i", span)], span),
            pure(PureOp::Nth, vec![vs(), local("__zip_i", span)], span),
        ],
        span,
    );
    let reduce = Spanned::new(
        Expr::Coll {
            op: CollOp::Reduce {
                empty_identity: None,
            },
            params: vec![
                Spanned::new("__zip_acc".to_string(), span),
                Spanned::new("__zip_i".to_string(), span),
            ],
            body: Box::new(body),
            collection: Box::new(pure(PureOp::Range, vec![n], span)),
            init: Some(Box::new(Spanned::new(Expr::Map(Vec::new()), span))),
        },
        span,
    );
    Ok(let_in(
        vec![
            bind("__zip_k", lower_expr(&items[1])?, span),
            bind("__zip_v", lower_expr(&items[2])?, span),
        ],
        reduce,
        span,
    ))
}

/// `(frequencies coll)`: each distinct value's count, keyed as `group-by` keys its groups.
fn lower_frequencies(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    arity(items.len() == 2, "`(frequencies coll)`", span)?;
    let groups = Spanned::new(
        Expr::Coll {
            op: CollOp::GroupBy,
            params: vec![Spanned::new("__freq_x".to_string(), span)],
            body: Box::new(local("__freq_x", span)),
            collection: Box::new(lower_expr(&items[1])?),
            init: None,
        },
        span,
    );
    let body = pure(
        PureOp::Assoc,
        vec![
            local("__freq_acc", span),
            local("__freq_k", span),
            pure(
                PureOp::Count,
                vec![pure(
                    PureOp::Get,
                    vec![local("__freq_g", span), local("__freq_k", span)],
                    span,
                )],
                span,
            ),
        ],
        span,
    );
    let reduce = Spanned::new(
        Expr::Coll {
            op: CollOp::Reduce {
                empty_identity: None,
            },
            params: vec![
                Spanned::new("__freq_acc".to_string(), span),
                Spanned::new("__freq_k".to_string(), span),
            ],
            body: Box::new(body),
            collection: Box::new(pure(PureOp::Keys, vec![local("__freq_g", span)], span)),
            init: Some(Box::new(Spanned::new(Expr::Map(Vec::new()), span))),
        },
        span,
    );
    Ok(let_in(vec![bind("__freq_g", groups, span)], reduce, span))
}

/// `(merge-with f m1 m2 ...)`: `merge`, combining the values of a key two maps share with `f`.
fn lower_merge_with(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    arity(items.len() >= 3, "`(merge-with f map & maps)`", span)?;
    let (params, f_body) = parse_fn_of(&items[1], 2, "`merge-with`")?;
    let mut acc = lower_expr(&items[2])?;
    for m in &items[3..] {
        let acc_ref = || local("__mw_acc", span);
        let key = || local("__mw_k", span);
        let theirs = || pure(PureOp::Get, vec![local("__mw_m", span), key()], span);
        let combined = Spanned::new(
            Expr::If {
                cond: Box::new(pure(PureOp::Contains, vec![acc_ref(), key()], span)),
                then_branch: Box::new(apply_fn(
                    params.clone(),
                    f_body.clone(),
                    vec![pure(PureOp::Get, vec![acc_ref(), key()], span), theirs()],
                    span,
                )),
                else_branch: Some(Box::new(theirs())),
            },
            span,
        );
        let reduce = Spanned::new(
            Expr::Coll {
                op: CollOp::Reduce {
                    empty_identity: None,
                },
                params: vec![
                    Spanned::new("__mw_acc".to_string(), span),
                    Spanned::new("__mw_k".to_string(), span),
                ],
                body: Box::new(pure(PureOp::Assoc, vec![acc_ref(), key(), combined], span)),
                collection: Box::new(pure(PureOp::Keys, vec![local("__mw_m", span)], span)),
                init: Some(Box::new(pure(PureOp::Merge, vec![acc], span))),
            },
            span,
        );
        acc = let_in(vec![bind("__mw_m", lower_expr(m)?, span)], reduce, span);
    }
    Ok(acc)
}

/// `(reduce-kv f init m)`: `f` called with the accumulator, each key and its value.
fn lower_reduce_kv(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    arity(items.len() == 4, "`(reduce-kv f init map)`", span)?;
    let (params, f_body) = parse_fn_of(&items[1], 3, "`reduce-kv`")?;
    let body = apply_fn(
        params,
        f_body,
        vec![
            local("__rkv_acc", span),
            local("__rkv_k", span),
            pure(
                PureOp::Get,
                vec![local("__rkv_m", span), local("__rkv_k", span)],
                span,
            ),
        ],
        span,
    );
    let reduce = Spanned::new(
        Expr::Coll {
            op: CollOp::Reduce {
                empty_identity: None,
            },
            params: vec![
                Spanned::new("__rkv_acc".to_string(), span),
                Spanned::new("__rkv_k".to_string(), span),
            ],
            body: Box::new(body),
            collection: Box::new(pure(PureOp::Keys, vec![local("__rkv_m", span)], span)),
            init: Some(Box::new(lower_expr(&items[2])?)),
        },
        span,
    );
    Ok(let_in(
        vec![bind("__rkv_m", lower_expr(&items[3])?, span)],
        reduce,
        span,
    ))
}

fn lower_identity(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    arity(items.len() == 2, "`(identity x)`", span)?;
    lower_expr(&items[1])
}

/// `(name x)` / `(keyword x)`.
fn lower_name(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    arity(items.len() == 2, "one argument", span)?;
    let op = match &items[0].node {
        SExpr::Symbol(s) if s == "keyword" => PureOp::KeywordFn,
        _ => PureOp::Name,
    };
    Ok(pure(op, vec![lower_expr(&items[1])?], span))
}

fn lower_when_not(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    arity(items.len() >= 3, "`(when-not test body...)`", span)?;
    Ok(Spanned::new(
        Expr::If {
            cond: Box::new(pure(PureOp::Not, vec![lower_expr(&items[1])?], span)),
            then_branch: Box::new(lower_implicit_do(&items[2..])?),
            else_branch: None,
        },
        span,
    ))
}

fn lower_if_not(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    arity(
        items.len() == 3 || items.len() == 4,
        "`(if-not test then else?)`",
        span,
    )?;
    Ok(Spanned::new(
        Expr::If {
            cond: Box::new(pure(PureOp::Not, vec![lower_expr(&items[1])?], span)),
            then_branch: Box::new(lower_expr(&items[2])?),
            else_branch: items.get(3).map(lower_expr).transpose()?.map(Box::new),
        },
        span,
    ))
}

/// `(and a b ...)` / `(or a b ...)`: the expansion over `let` and `if`.
///
/// `(and a b)` is `(let [x a] (if x b x))` and `(or a b)` is `(let [x a] (if x x b))`, so
/// truthiness and short-circuiting live only in `if`. A pure value is tested directly, since
/// evaluating it twice gives the same result; only an effectful one is bound, so it runs once.
fn lower_and_or(
    items: &[Spanned<SExpr>],
    is_and: bool,
    span: Span,
) -> Result<Spanned<Expr>, Diagnostic> {
    let args = &items[1..];
    let Some((last, init)) = args.split_last() else {
        let empty = if is_and { Expr::Bool(true) } else { Expr::Nil };
        return Ok(Spanned::new(empty, span));
    };
    let tmp = if is_and { "__and" } else { "__or" };
    let mut acc = lower_expr(last)?;
    for (idx, arg) in init.iter().enumerate().rev() {
        let value = lower_expr(arg)?;
        let node_span = if idx == 0 { span } else { arg.span };
        let direct = !value.node.is_effectful();
        let test = if direct {
            value.clone()
        } else {
            Spanned::new(
                Expr::Path(PathExpr {
                    root: tmp.to_string(),
                    segments: Vec::new(),
                }),
                value.span,
            )
        };
        let (then_branch, else_branch) = if is_and {
            (acc, test.clone())
        } else {
            (test.clone(), acc)
        };
        let branch = Expr::If {
            cond: Box::new(test),
            then_branch: Box::new(then_branch),
            else_branch: Some(Box::new(else_branch)),
        };
        acc = if direct {
            Spanned::new(branch, node_span)
        } else {
            let value_span = value.span;
            Spanned::new(
                Expr::Let {
                    bindings: vec![LetBinding {
                        pattern: LetPattern::Ident(Spanned::new(tmp.to_string(), value_span)),
                        value,
                    }],
                    body: Box::new(Spanned::new(branch, value_span)),
                },
                node_span,
            )
        };
    }
    if init.is_empty() {
        // `(and x)` is `x`, but keeps the form's span so it prints as written.
        acc.span = span;
    }
    Ok(acc)
}

/// `(not-empty x)`: `x`, or nil when it is empty.
fn lower_not_empty(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    arity(items.len() == 2, "`(not-empty coll)`", span)?;
    Ok(let_in(
        vec![bind("__ne", lower_expr(&items[1])?, span)],
        Spanned::new(
            Expr::If {
                cond: Box::new(pure(PureOp::Empty, vec![local("__ne", span)], span)),
                then_branch: Box::new(Spanned::new(Expr::Nil, span)),
                else_branch: Some(Box::new(local("__ne", span))),
            },
            span,
        ),
        span,
    ))
}

fn lower_reduce(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 3 && items.len() != 4 {
        return Err(Diagnostic::error(
            "L022",
            "`reduce` expects `(reduce f coll)` or `(reduce f init coll)`",
            span,
        ));
    }
    let fn_sexpr = &items[1];
    let (init, coll_sexpr) = if items.len() == 4 {
        (Some(Box::new(lower_expr(&items[2])?)), &items[3])
    } else {
        (None, &items[2])
    };
    let collection = Box::new(lower_expr(coll_sexpr)?);

    let (acc_var, item_var, body, empty_identity) = if let SExpr::Symbol(sym) = &fn_sexpr.node {
        if let Some(op) = PureOp::parse_core_symbol(sym)
            && op.accepts_binary_reduce()
        {
            let acc_p = Spanned::new("acc".to_string(), fn_sexpr.span);
            let item_p = Spanned::new("item".to_string(), fn_sexpr.span);
            let acc_ref = Spanned::new(
                Expr::Path(PathExpr {
                    root: "acc".to_string(),
                    segments: Vec::new(),
                }),
                fn_sexpr.span,
            );
            let item_ref = Spanned::new(
                Expr::Path(PathExpr {
                    root: "item".to_string(),
                    segments: Vec::new(),
                }),
                fn_sexpr.span,
            );
            let call = Spanned::new(
                Expr::PureCall {
                    op,
                    args: vec![acc_ref, item_ref],
                },
                fn_sexpr.span,
            );
            (acc_p, item_p, call, op.reduce_empty_identity())
        } else if let Some(helper) = lookup_helper(sym) {
            if helper.params.len() != 2 {
                return Err(Diagnostic::error(
                    "L023",
                    format!(
                        "`reduce` helper `{sym}` must take exactly 2 parameters `[acc item]`, got {}",
                        helper.params.len()
                    ),
                    fn_sexpr.span,
                ));
            }
            let call_args = helper
                .params
                .iter()
                .map(|p| {
                    if p.node == "_" {
                        Spanned::new(Expr::Nil, p.span)
                    } else {
                        Spanned::new(Expr::Path(PathExpr::from_symbol(&p.node)), p.span)
                    }
                })
                .collect();
            let call_body = Spanned::new(
                Expr::HelperCall {
                    name: helper.name.node.clone(),
                    args: call_args,
                    inlined: Box::new(helper.body),
                },
                fn_sexpr.span,
            );
            (
                helper.params[0].clone(),
                helper.params[1].clone(),
                call_body,
                None,
            )
        } else {
            return Err(Diagnostic::error(
                "L023",
                format!(
                    "`reduce` callback `{sym}` must be a 2-arg `(fn [acc item] ...)`, `#(...)`, 2-arg `defn-` helper, or binary core op (`+`, `*`, `conj`, `merge`, `concat`, `min`, `max`, `str`, ...)"
                ),
                fn_sexpr.span,
            ));
        }
    } else {
        let (mut params, body) = parse_inline_fn(fn_sexpr, 2, 2, "`reduce`")?;
        let acc_p = params.remove(0);
        let item_p = params.remove(0);
        (acc_p, item_p, body, None)
    };

    Ok(Spanned::new(
        Expr::Coll {
            op: CollOp::Reduce { empty_identity },
            params: vec![acc_var, item_var],
            body: Box::new(body),
            collection,
            init,
        },
        span,
    ))
}

fn lower_thread_first(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() < 2 {
        return Err(Diagnostic::error(
            "L022",
            "`->` expects at least 1 initial expression: `(-> x form1 form2 ...)`",
            span,
        ));
    }
    let mut acc = items[1].clone();
    for form in &items[2..] {
        acc = match &form.node {
            SExpr::List(form_items) => {
                if form_items.is_empty() {
                    return Err(Diagnostic::error(
                        "L011",
                        "empty list `()` inside `->` threading form",
                        form.span,
                    ));
                }
                let mut threaded = Vec::with_capacity(form_items.len() + 1);
                threaded.push(form_items[0].clone());
                threaded.push(acc);
                threaded.extend_from_slice(&form_items[1..]);
                Spanned::new(SExpr::List(threaded), span.merge(form.span))
            }
            _ => Spanned::new(SExpr::List(vec![form.clone(), acc]), span.merge(form.span)),
        };
    }
    lower_expr(&acc)
}

fn lower_thread_last(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() < 2 {
        return Err(Diagnostic::error(
            "L022",
            "`->>` expects at least 1 initial expression: `(->> x form1 form2 ...)`",
            span,
        ));
    }
    let mut acc = items[1].clone();
    for form in &items[2..] {
        acc = match &form.node {
            SExpr::List(form_items) => {
                if form_items.is_empty() {
                    return Err(Diagnostic::error(
                        "L011",
                        "empty list `()` inside `->>` threading form",
                        form.span,
                    ));
                }
                let mut threaded = Vec::with_capacity(form_items.len() + 1);
                threaded.extend_from_slice(form_items);
                threaded.push(acc);
                Spanned::new(SExpr::List(threaded), span.merge(form.span))
            }
            _ => Spanned::new(SExpr::List(vec![form.clone(), acc]), span.merge(form.span)),
        };
    }
    lower_expr(&acc)
}

fn lower_case(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() < 4 {
        return Err(Diagnostic::error(
            "L022",
            "`case` expects `(case expr val1 branch1 ... default?)`",
            span,
        ));
    }
    let scrutinee = Box::new(lower_expr(&items[1])?);
    let tail = &items[2..];
    let has_default = tail.len() % 2 == 1;
    let pair_count = tail.len() / 2;
    let mut arms = Vec::with_capacity(pair_count);

    for p in 0..pair_count {
        let lit_sexpr = &tail[p * 2];
        let body_sexpr = &tail[p * 2 + 1];
        if matches!(&lit_sexpr.node, SExpr::Keyword(k) if k == "else") {
            return Err(Diagnostic::error(
                "L024",
                "`case` uses a bare trailing default expression, not `:else`",
                lit_sexpr.span,
            )
            .with_hint("remove `:else` and leave the default expression as the final odd argument of `case`"));
        }
        let lit = parse_case_literal(lit_sexpr)?;
        arms.push((lit, lower_expr(body_sexpr)?));
    }

    let else_branch = if has_default {
        Some(Box::new(lower_expr(tail.last().unwrap())?))
    } else {
        None
    };

    if arms.is_empty() {
        return Err(Diagnostic::error(
            "L022",
            "`case` must have at least one match arm",
            span,
        ));
    }
    Ok(Spanned::new(
        Expr::Case {
            scrutinee,
            arms,
            else_branch,
        },
        span,
    ))
}

fn lower_cond(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() < 3 || !(items.len() - 1).is_multiple_of(2) {
        return Err(Diagnostic::error(
            "L022",
            "`cond` expects pairs of `(cond test1 expr1 ... :else default)`",
            span,
        ));
    }
    let mut arms = Vec::new();
    let mut else_branch = None;
    let mut idx = 1;
    while idx < items.len() {
        if matches!(&items[idx].node, SExpr::Keyword(k) if k == "else") {
            if idx + 2 != items.len() {
                return Err(Diagnostic::error(
                    "L024",
                    "`:else` must be the last clause in `cond`",
                    items[idx].span,
                ));
            }
            else_branch = Some(Box::new(lower_expr(&items[idx + 1])?));
            break;
        }
        arms.push((lower_expr(&items[idx])?, lower_expr(&items[idx + 1])?));
        idx += 2;
    }
    Ok(Spanned::new(Expr::Cond { arms, else_branch }, span))
}

fn lower_wf_try(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 3 {
        return Err(Diagnostic::error(
            "L022",
            "`wf/try` expects `(wf/try (fn [] body) (fn [err] handler))`",
            span,
        ));
    }
    let (_, body) = parse_inline_fn(&items[1], 0, 0, "`wf/try` body")?;
    let (mut params, handler) = parse_inline_fn(&items[2], 1, 1, "`wf/try` catch handler")?;
    let error_var = params.remove(0);

    let (catch_arms, else_branch) = match handler.node {
        Expr::Cond { arms, else_branch } => (arms, else_branch),
        _ => (Vec::new(), Some(Box::new(handler))),
    };

    Ok(Spanned::new(
        Expr::Try {
            body: Box::new(body),
            error_var,
            catch_arms,
            else_branch,
        },
        span,
    ))
}

/// JVM / library calls models reach for to read the clock or randomness.
fn host_clock_or_random_hint(ns_prefix: &str, member: &str) -> Option<&'static str> {
    let ns = ns_prefix.rsplit('.').next().unwrap_or(ns_prefix);
    Some(match (ns, member) {
        ("System", "currentTimeMillis" | "nanoTime")
        | ("Instant" | "LocalDateTime" | "ZonedDateTime" | "Date", "now") => {
            "use `(wf/now)`: epoch milliseconds, recorded once and replayed; format it with `runtara.time`"
        }
        ("t" | "tick" | "jt" | "java-time", "now" | "instant" | "today") => {
            "use `(wf/now)` (epoch milliseconds) and `[runtara.time :as time]` for formatting and calendar arithmetic"
        }
        ("UUID", "randomUUID") | ("Math", "random") => {
            "use `(wf/random-uuid)` / `(wf/rand)`: randomness is recorded once and replayed"
        }
        _ => return None,
    })
}

/// Capabilities of the retired `utils` and `datetime` agents, and what replaces
/// each in the language.
fn retired_capability_hint(agent_namespace: &str, capability_id: &str) -> Option<&'static str> {
    let agent = agent_namespace
        .rsplit('.')
        .next()
        .unwrap_or(agent_namespace);
    Some(match (agent, capability_id) {
        ("utils", "return-input" | "return-input-string") => "write the value itself",
        ("utils", "do-nothing") => "write `nil`",
        ("utils", "delay-in-ms") => "use the durable `(wf/delay ms)`",
        ("utils", "calculate") => {
            "write the arithmetic inline, e.g. `(* (+ a b) c)`; require `[runtara.math :as math]` for `math/round`, `math/floor`, `math/ceil`, `math/pow`, `math/sqrt`"
        }
        ("utils", "random-double") => "use `(wf/rand)`",
        ("utils", "random-array") => "call `(wf/rand-int n)` for each value you need",
        ("utils", "get-current-unix-timestamp") => {
            "use `(quot (wf/now) 1000)`; `(wf/now)` is epoch milliseconds"
        }
        ("utils", "get-current-iso-datetime") => {
            "use `(time/format-iso (wf/now))` with `[runtara.time :as time]`"
        }
        ("utils", "get-current-formatted-datetime") => {
            "use `(time/format (wf/now) pattern)` with `[runtara.time :as time]`"
        }
        ("utils", "format-date-from-iso") => {
            "use `(time/format (time/parse iso) pattern)` with `[runtara.time :as time]`"
        }
        ("utils", "iso-to-unix-timestamp") => {
            "use `(quot (time/parse iso) 1000)` with `[runtara.time :as time]`"
        }
        ("datetime", "get-current-date") => "use `(time/format-iso (wf/now) zone)`",
        ("datetime", "format-date") => "use `(time/format ms pattern zone)` from `runtara.time`",
        ("datetime", "add-to-date" | "subtract-from-date") => {
            "use `(time/plus ms n unit zone)` from `runtara.time` (negative `n` subtracts)"
        }
        ("datetime", "get-time-between") => {
            "use `(time/between a b unit zone)` from `runtara.time`"
        }
        ("datetime", "extract-date-part") => "use `(time/field ms k zone)` from `runtara.time`",
        ("datetime", "round-date") => "use `(time/round ms unit mode zone)` from `runtara.time`",
        ("datetime", "date-to-unix") => {
            "use `(time/parse s)` from `runtara.time` (epoch milliseconds)"
        }
        ("datetime", "unix-to-date") => "use `(time/format-iso ms)` from `runtara.time`",
        _ => return None,
    })
}

fn lower_qualified_agent_call(
    ns_prefix: &str,
    capability_id: &str,
    items: &[Spanned<SExpr>],
    span: Span,
) -> Result<Spanned<Expr>, Diagnostic> {
    if let Some(hint) = host_clock_or_random_hint(ns_prefix, capability_id) {
        return Err(Diagnostic::error(
            "L015",
            format!("`{ns_prefix}/{capability_id}` is not available: workflows cannot read the clock or randomness directly"),
            items[0].span,
        )
        .with_hint(hint));
    }
    let Some(req) = lookup_required_agent(ns_prefix) else {
        let hint = match RequireKind::BUILTINS
            .iter()
            .find(|(_, _, alias)| *alias == ns_prefix)
        {
            Some((_, namespace, alias)) => {
                format!("add `[{namespace} :as {alias}]` to `(:require ...)`")
            }
            None => format!(
                "add `[{ns_prefix} :as {ns_prefix}]` (or `[common.{ns_prefix} :as {ns_prefix}]`) to `(:require ...)`"
            ),
        };
        return Err(Diagnostic::error(
            "L033",
            format!("namespace or alias `{ns_prefix}` is not declared in `(:require ...)`"),
            items[0].span,
        )
        .with_hint(hint));
    };
    if let Some(hint) = retired_capability_hint(&req.namespace, capability_id) {
        return Err(Diagnostic::error(
            "L015",
            format!("`{ns_prefix}/{capability_id}` was removed; the language does this itself"),
            items[0].span,
        )
        .with_hint(hint));
    }
    if items.len() > 3 {
        return Err(Diagnostic::error(
            "L022",
            format!(
                "`{ns_prefix}/{capability_id}` expects 0, 1 (input map), or 2 (input map + options map) arguments"
            ),
            span,
        ));
    }
    let mut agent = AgentExpr {
        id: None,
        name: None,
        agent_id: req.namespace,
        capability_id: capability_id.to_string(),
        invoke_alias: Some(ns_prefix.to_string()),
        connection: None,
        input: BTreeMap::new(),
        max_retries: None,
        retry_delay_ms: None,
        timeout_ms: None,
        durable: None,
        breakpoint: None,
    };
    if let Some(input_sexpr) = items.get(1) {
        agent.input = parse_expr_map(input_sexpr)?;
    }
    if let Some(opts_sexpr) = items.get(2) {
        apply_agent_options(&mut agent, opts_sexpr)?;
    }
    Ok(Spanned::new(Expr::Agent(agent), span))
}

fn apply_agent_options(
    agent: &mut AgentExpr,
    opts_sexpr: &Spanned<SExpr>,
) -> Result<(), Diagnostic> {
    for (kw, val) in expect_options_map(opts_sexpr, "agent call")? {
        match kw.as_str() {
            "id" => agent.id = Some(expect_string(val, ":id")?),
            "name" => agent.name = Some(expect_string(val, ":name")?),
            "connection" => agent.connection = Some(Box::new(lower_expr(val)?)),
            "max-retries" => agent.max_retries = Some(expect_u32(val, ":max-retries")?),
            "retry-delay-ms" => {
                agent.retry_delay_ms = Some(expect_nonneg_int(val, ":retry-delay-ms")?);
            }
            "timeout-ms" => agent.timeout_ms = Some(Box::new(lower_expr(val)?)),
            "durable" => agent.durable = Some(expect_bool(val, ":durable")?),
            "breakpoint" => agent.breakpoint = Some(expect_bool(val, ":breakpoint")?),
            other => {
                return Err(Diagnostic::error(
                    "L021",
                    format!("unknown agent option `:{other}`"),
                    opts_sexpr.span,
                )
                .with_hint(accepted_options(&[
                    "id",
                    "name",
                    "connection",
                    "max-retries",
                    "retry-delay-ms",
                    "timeout-ms",
                    "durable",
                    "breakpoint",
                ])));
            }
        }
    }
    Ok(())
}

fn lower_workflow_alias_call(
    req: &RequireSpec,
    alias: &str,
    items: &[Spanned<SExpr>],
    span: Span,
) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() > 3 {
        return Err(Diagnostic::error(
            "L022",
            format!("`{alias}` expects 0, 1 (input map), or 2 (input map + options map) arguments"),
            span,
        ));
    }
    let mut embed = EmbedWorkflowExpr {
        id: None,
        name: None,
        child_workflow_id: req.child_workflow_id().to_string(),
        child_version: LispChildVersion::Latest,
        invoke_alias: Some(alias.to_string()),
        input: BTreeMap::new(),
        max_retries: None,
        retry_delay_ms: None,
        timeout_ms: None,
        durable: None,
        breakpoint: None,
    };
    if let Some(input_sexpr) = items.get(1) {
        embed.input = parse_expr_map(input_sexpr)?;
    }
    if let Some(opts_sexpr) = items.get(2) {
        apply_embed_options(&mut embed, opts_sexpr)?;
    }
    Ok(Spanned::new(Expr::EmbedWorkflow(embed), span))
}

fn apply_embed_options(
    embed: &mut EmbedWorkflowExpr,
    opts_sexpr: &Spanned<SExpr>,
) -> Result<(), Diagnostic> {
    for (kw, val) in expect_options_map(opts_sexpr, "embed workflow")? {
        match kw.as_str() {
            "id" => embed.id = Some(expect_string(val, ":id")?),
            "name" => embed.name = Some(expect_string(val, ":name")?),
            "version" => embed.child_version = parse_child_version(val)?,
            "max-retries" => embed.max_retries = Some(expect_u32(val, ":max-retries")?),
            "retry-delay-ms" => {
                embed.retry_delay_ms = Some(expect_nonneg_int(val, ":retry-delay-ms")?);
            }
            "timeout-ms" => embed.timeout_ms = Some(Box::new(lower_expr(val)?)),
            "durable" => embed.durable = Some(expect_bool(val, ":durable")?),
            "breakpoint" => embed.breakpoint = Some(expect_bool(val, ":breakpoint")?),
            other => {
                return Err(Diagnostic::error(
                    "L021",
                    format!("unknown child-workflow option `:{other}`"),
                    opts_sexpr.span,
                )
                .with_hint(accepted_options(&[
                    "id",
                    "name",
                    "version",
                    "max-retries",
                    "retry-delay-ms",
                    "timeout-ms",
                    "durable",
                    "breakpoint",
                ])));
            }
        }
    }
    Ok(())
}

fn lower_wf_ai_agent(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 2 {
        return Err(Diagnostic::error(
            "L022",
            "`wf/ai-agent` expects `(wf/ai-agent {:system ... :user ... ...})`",
            span,
        ));
    }
    let mut id = None;
    let mut name = None;
    let mut connection = None;
    let mut system = None;
    let mut user = None;
    let mut model = None;
    let mut temperature = None;
    let mut max_tokens = None;
    let mut max_iterations = None;
    let mut max_retries = None;
    let mut retry_delay_ms = None;
    let mut timeout_ms = None;
    let mut turn_timeout_ms = None;
    let mut output_schema = BTreeMap::new();
    let mut tools = BTreeMap::new();
    let mut memory = None;
    let mut mcp = BTreeMap::new();
    let mut durable = None;
    let mut breakpoint = None;

    for (kw, val) in expect_options_map(&items[1], "wf/ai-agent")? {
        match kw.as_str() {
            "id" => id = Some(expect_string(val, ":id")?),
            "name" => name = Some(expect_string(val, ":name")?),
            "connection" => connection = Some(Box::new(lower_expr(val)?)),
            "system" => system = Some(Box::new(lower_expr(val)?)),
            "user" => user = Some(Box::new(lower_expr(val)?)),
            "model" => model = Some(Box::new(lower_expr(val)?)),
            "temperature" => temperature = Some(Box::new(lower_expr(val)?)),
            "max-tokens" => max_tokens = Some(Box::new(lower_expr(val)?)),
            "max-iterations" => max_iterations = Some(expect_pos_u32(val, ":max-iterations")?),
            "max-retries" => max_retries = Some(expect_u32(val, ":max-retries")?),
            "retry-delay-ms" => retry_delay_ms = Some(expect_nonneg_int(val, ":retry-delay-ms")?),
            "timeout-ms" => timeout_ms = Some(Box::new(lower_expr(val)?)),
            "turn-timeout-ms" => {
                turn_timeout_ms = Some(expect_pos_u64(val, ":turn-timeout-ms")?.get());
            }
            "output-schema" => output_schema = parse_schema_map(val)?,
            "tools" => tools = parse_ai_tools_map(val)?,
            "memory" => memory = Some(parse_ai_memory(val)?),
            "mcp" => mcp = parse_ai_mcp_map(val)?,
            "durable" => durable = Some(expect_bool(val, ":durable")?),
            "breakpoint" => breakpoint = Some(expect_bool(val, ":breakpoint")?),
            other => {
                return Err(Diagnostic::error(
                    "L021",
                    format!("unknown `wf/ai-agent` option `:{other}`"),
                    items[1].span,
                )
                .with_hint(accepted_options(&[
                    "id",
                    "name",
                    "connection",
                    "system",
                    "user",
                    "model",
                    "temperature",
                    "max-tokens",
                    "max-iterations",
                    "max-retries",
                    "retry-delay-ms",
                    "timeout-ms",
                    "turn-timeout-ms",
                    "output-schema",
                    "tools",
                    "memory",
                    "mcp",
                    "durable",
                    "breakpoint",
                ])));
            }
        }
    }

    let system = system.ok_or_else(|| {
        Diagnostic::error("L025", "`wf/ai-agent` requires `:system` prompt", span)
    })?;
    let user = user
        .ok_or_else(|| Diagnostic::error("L025", "`wf/ai-agent` requires `:user` prompt", span))?;

    Ok(Spanned::new(
        Expr::AiAgent(AiAgentExpr {
            id,
            name,
            connection,
            system,
            user,
            model,
            temperature,
            max_tokens,
            max_iterations,
            max_retries,
            retry_delay_ms,
            timeout_ms,
            turn_timeout_ms,
            output_schema,
            tools,
            memory,
            mcp,
            durable,
            breakpoint,
        }),
        span,
    ))
}

fn lower_mapv(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 3 {
        return Err(Diagnostic::error(
            "L022",
            "`mapv` expects `(mapv f coll)` (inline `fn`, `#(...)`, `:keyword`, `defn-` helper, or unary pure op)",
            span,
        ));
    }
    let (mut params, body) = parse_callback_fn(&items[1], 1, 1, true, true, "`mapv`")?;
    let item_var = params.remove(0);
    let collection = Box::new(lower_expr(&items[2])?);
    if !body.node.is_effectful() {
        return Ok(Spanned::new(
            Expr::Coll {
                op: CollOp::Mapv { lazy: false },
                params: vec![item_var],
                body: Box::new(body),
                collection,
                init: None,
            },
            span,
        ));
    }
    Ok(Spanned::new(
        Expr::Split(SplitExpr {
            id: None,
            name: None,
            syntax: SplitSyntax::Mapv,
            item_var,
            index_var: None,
            collection,
            parallelism: None,
            batch_size: None,
            input_schema: BTreeMap::new(),
            output_schema: BTreeMap::new(),
            max_retries: None,
            retry_delay_ms: None,
            timeout_ms: None,
            durable: None,
            breakpoint: None,
            body: Box::new(body),
        }),
        span,
    ))
}

fn lower_map_indexed(
    items: &[Spanned<SExpr>],
    span: Span,
    syntax: SplitSyntax,
) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 3 {
        return Err(Diagnostic::error(
            "L022",
            "`map-indexed` expects `(map-indexed (fn [idx item] body) coll)`",
            span,
        ));
    }
    // `map-indexed` passes `(idx, item)` (index first, item second).
    let (mut params, body) = parse_callback_fn(&items[1], 2, 2, false, true, "`map-indexed`")?;
    let index_var = params.remove(0);
    let item_var = params.remove(0);
    let collection = Box::new(lower_expr(&items[2])?);
    if !body.node.is_effectful() {
        return Ok(Spanned::new(
            Expr::Coll {
                op: CollOp::MapIndexed {
                    vector: matches!(syntax, SplitSyntax::VecMapIndexed),
                },
                params: vec![index_var, item_var],
                body: Box::new(body),
                collection,
                init: None,
            },
            span,
        ));
    }
    Ok(Spanned::new(
        Expr::Split(SplitExpr {
            id: None,
            name: None,
            syntax,
            item_var,
            index_var: Some(index_var),
            collection,
            parallelism: None,
            batch_size: None,
            input_schema: BTreeMap::new(),
            output_schema: BTreeMap::new(),
            max_retries: None,
            retry_delay_ms: None,
            timeout_ms: None,
            durable: None,
            breakpoint: None,
            body: Box::new(body),
        }),
        span,
    ))
}

fn lower_vec(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 2 {
        return Err(Diagnostic::error(
            "L022",
            "`vec` expects `(vec coll)`",
            span,
        ));
    }
    if let SExpr::List(inner) = &items[1].node
        && let Some(first) = inner.first()
        && matches!(&first.node, SExpr::Symbol(s) if s == "map-indexed")
    {
        return lower_map_indexed(inner, span, SplitSyntax::VecMapIndexed);
    }
    // `(vec coll)`: the collection as a vector (`nil` gives `[]`).
    Ok(pure(PureOp::VecFn, vec![lower_expr(&items[1])?], span))
}

/// Apply a split's options: the metadata on a `mapv`, `pmap` or `map-indexed`.
fn apply_split_options(
    split: &mut SplitExpr,
    opts: &Spanned<SExpr>,
    what: &str,
) -> Result<(), Diagnostic> {
    for (kw, val) in expect_options_map(opts, what)? {
        match kw.as_str() {
            "id" => split.id = Some(expect_string(val, ":id")?),
            "name" => split.name = Some(expect_string(val, ":name")?),
            "parallelism" => split.parallelism = Some(parse_parallelism(val)?),
            "batch-size" => split.batch_size = Some(expect_pos_u32(val, ":batch-size")?),
            "dont-stop-on-failed" => {
                return Err(Diagnostic::error(
                    "L021",
                    "`:dont-stop-on-failed` is no longer an option",
                    opts.span,
                )
                .with_hint(
                    "handle an item's failure inside the function: `(fn [x] (wf/try (fn [] ...) (fn [err] {:failed x})))`",
                ));
            }
            "input-schema" => split.input_schema = parse_schema_map(val)?,
            "output-schema" => split.output_schema = parse_schema_map(val)?,
            "max-retries" => split.max_retries = Some(expect_u32(val, ":max-retries")?),
            "retry-delay-ms" => {
                split.retry_delay_ms = Some(expect_nonneg_int(val, ":retry-delay-ms")?);
            }
            "timeout-ms" => split.timeout_ms = Some(Box::new(lower_expr(val)?)),
            "durable" => split.durable = Some(expect_bool(val, ":durable")?),
            "breakpoint" => split.breakpoint = Some(expect_bool(val, ":breakpoint")?),
            other => {
                return Err(Diagnostic::error(
                    "L021",
                    format!("unknown `{what}` option `:{other}`"),
                    opts.span,
                )
                .with_hint(accepted_options(&[
                    "id",
                    "name",
                    "parallelism",
                    "batch-size",
                    "dont-stop-on-failed",
                    "input-schema",
                    "output-schema",
                    "max-retries",
                    "retry-delay-ms",
                    "timeout-ms",
                    "durable",
                    "breakpoint",
                ])));
            }
        }
    }
    Ok(())
}

/// `^{opts} form`: metadata. Runtara
/// reads it on a `mapv`, `pmap` or `map-indexed` over an effectful function, as the split's
/// options (`:parallelism`, `:batch-size`, ...); anywhere else it is refused.
fn lower_meta(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    let [_, meta, form] = items else {
        return Err(Diagnostic::error("L005", "expected `^meta form`", span));
    };
    let mut lowered = lower_expr(form)?;
    match &mut lowered.node {
        Expr::Split(split) => {
            apply_split_options(split, meta, "metadata")?;
        }
        Expr::Loop(l) => {
            for (kw, val) in expect_options_map(meta, "loop metadata")? {
                match kw.as_str() {
                    "id" => l.id = Some(expect_string(val, ":id")?),
                    "name" => l.name = Some(expect_string(val, ":name")?),
                    "timeout-ms" => l.timeout_ms = Some(Box::new(lower_expr(val)?)),
                    "durable" => l.durable = Some(expect_bool(val, ":durable")?),
                    "breakpoint" => l.breakpoint = Some(expect_bool(val, ":breakpoint")?),
                    other => {
                        return Err(Diagnostic::error(
                            "L021",
                            format!("unknown `loop` option `:{other}`"),
                            meta.span,
                        )
                        .with_hint(accepted_options(&[
                            "id",
                            "name",
                            "timeout-ms",
                            "durable",
                            "breakpoint",
                        ])));
                    }
                }
            }
        }
        _ => {
            return Err(Diagnostic::error(
                "L010",
                "metadata `^{...}` is only read on a `mapv`, `pmap` or `map-indexed` over an effectful function",
                meta.span,
            )
            .with_hint(
                "it gives that split its options, e.g. `^{:parallelism 4} (pmap (fn [x] (agent/call x)) xs)`",
            ));
        }
    }
    lowered.span = span;
    Ok(lowered)
}

/// `(pmap f coll)`: `f` over `coll` in parallel. Over an effectful `f` it is a split whose
/// items run in parallel; over a pure one, the vector `map` gives.
fn lower_pmap(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 3 {
        return Err(Diagnostic::error(
            "L022",
            "`pmap` expects `(pmap f coll)`",
            span,
        ));
    }
    let (mut params, body) = parse_callback_fn(&items[1], 1, 1, true, true, "`pmap`")?;
    let item_var = params.remove(0);
    let collection = Box::new(lower_expr(&items[2])?);
    if !body.node.is_effectful() {
        return Ok(Spanned::new(
            Expr::Coll {
                op: CollOp::Mapv { lazy: true },
                params: vec![item_var],
                body: Box::new(body),
                collection,
                init: None,
            },
            span,
        ));
    }
    Ok(Spanned::new(
        Expr::Split(SplitExpr {
            id: None,
            name: None,
            syntax: SplitSyntax::Pmap,
            item_var,
            index_var: None,
            collection,
            parallelism: Some(Parallelism::Unlimited),
            batch_size: None,
            input_schema: BTreeMap::new(),
            output_schema: BTreeMap::new(),
            max_retries: None,
            retry_delay_ms: None,
            timeout_ms: None,
            durable: None,
            breakpoint: None,
            body: Box::new(body),
        }),
        span,
    ))
}

fn lower_wf_delay(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 2 && items.len() != 3 {
        return Err(Diagnostic::error(
            "L022",
            "`wf/delay` expects `(wf/delay ms)` or `(wf/delay ms opts-map)`",
            span,
        ));
    }
    let duration_ms = Box::new(lower_expr(&items[1])?);
    let mut delay = DelayExpr {
        id: None,
        name: None,
        duration_ms,
        breakpoint: None,
    };
    if let Some(opts) = items.get(2) {
        for (kw, val) in expect_options_map(opts, "wf/delay")? {
            match kw.as_str() {
                "id" => delay.id = Some(expect_string(val, ":id")?),
                "name" => delay.name = Some(expect_string(val, ":name")?),
                "breakpoint" => delay.breakpoint = Some(expect_bool(val, ":breakpoint")?),
                other => {
                    return Err(Diagnostic::error(
                        "L021",
                        format!("unknown `wf/delay` option `:{other}`"),
                        opts.span,
                    )
                    .with_hint(accepted_options(&["id", "name", "breakpoint"])));
                }
            }
        }
    }
    Ok(Spanned::new(Expr::Delay(delay), span))
}

fn lower_wf_journal(
    member: &str,
    items: &[Spanned<SExpr>],
    span: Span,
) -> Result<Spanned<Expr>, Diagnostic> {
    let kind = JournalKind::from_member(member).expect("dispatched on journal members");
    let usage = match kind {
        JournalKind::RandInt => "`(wf/rand-int n)` or `(wf/rand-int n opts-map)`",
        JournalKind::Now => "`(wf/now)` or `(wf/now opts-map)`",
        JournalKind::Rand => "`(wf/rand)` or `(wf/rand opts-map)`",
        JournalKind::RandomUuid => "`(wf/random-uuid)` or `(wf/random-uuid opts-map)`",
    };
    let positional = usize::from(kind == JournalKind::RandInt);
    let args = &items[1..];
    if args.len() != positional && args.len() != positional + 1 {
        return Err(Diagnostic::error(
            "L022",
            format!("`wf/{member}` expects {usage}"),
            span,
        ));
    }
    let mut journal = JournalExpr {
        kind,
        id: None,
        name: None,
        bound: None,
        breakpoint: None,
    };
    if kind == JournalKind::RandInt {
        journal.bound = Some(Box::new(lower_expr(&args[0])?));
    }
    if let Some(opts) = args.get(positional) {
        for (kw, val) in expect_options_map(opts, &format!("wf/{member}"))? {
            match kw.as_str() {
                "id" => journal.id = Some(expect_string(val, ":id")?),
                "name" => journal.name = Some(expect_string(val, ":name")?),
                "breakpoint" => journal.breakpoint = Some(expect_bool(val, ":breakpoint")?),
                other => {
                    return Err(Diagnostic::error(
                        "L021",
                        format!("unknown `wf/{member}` option `:{other}`"),
                        opts.span,
                    )
                    .with_hint("supported options are `:id`, `:name` and `:breakpoint`"));
                }
            }
        }
    }
    Ok(Spanned::new(Expr::Journal(journal), span))
}

fn lower_wf_wait_for_signal(
    items: &[Spanned<SExpr>],
    span: Span,
) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() > 2 {
        return Err(Diagnostic::error(
            "L022",
            "`wf/wait-for-signal` expects `(wf/wait-for-signal)` or `(wf/wait-for-signal opts-map)`",
            span,
        ));
    }
    let mut w = WaitForSignalExpr {
        id: None,
        name: None,
        timeout_ms: None,
        response_schema: BTreeMap::new(),
        action: None,
        on_wait: None,
        on_timeout: None,
        breakpoint: None,
    };
    if let Some(opts) = items.get(1) {
        for (kw, val) in expect_options_map(opts, "wf/wait-for-signal")? {
            match kw.as_str() {
                "id" => w.id = Some(expect_string(val, ":id")?),
                "name" => w.name = Some(expect_string(val, ":name")?),
                "timeout-ms" => w.timeout_ms = Some(Box::new(lower_expr(val)?)),
                "response-schema" => w.response_schema = parse_schema_map(val)?,
                "action" => w.action = Some(parse_wait_action(val)?),
                "on-wait" => {
                    let (mut params, body) = parse_inline_fn(val, 1, 1, "`:on-wait`")?;
                    w.on_wait = Some(OnWaitClause {
                        signal_var: params.remove(0),
                        body: Box::new(body),
                    });
                }
                "on-timeout" => w.on_timeout = Some(Box::new(lower_expr(val)?)),
                "breakpoint" => w.breakpoint = Some(expect_bool(val, ":breakpoint")?),
                other => {
                    return Err(Diagnostic::error(
                        "L021",
                        format!("unknown `wf/wait-for-signal` option `:{other}`"),
                        opts.span,
                    )
                    .with_hint(accepted_options(&[
                        "id",
                        "name",
                        "timeout-ms",
                        "response-schema",
                        "action",
                        "on-wait",
                        "on-timeout",
                        "breakpoint",
                    ])));
                }
            }
        }
    }
    if w.on_timeout.is_some() && w.timeout_ms.is_none() {
        return Err(Diagnostic::error(
            "L023",
            "`:on-timeout` needs `:timeout-ms`: without one the wait never times out",
            span,
        )
        .with_hint("e.g. `{:timeout-ms 86400000 :on-timeout {:decision \"auto\"}}`"));
    }
    Ok(Spanned::new(Expr::WaitForSignal(w), span))
}

fn lower_wf_wait_for_instances(
    items: &[Spanned<SExpr>],
    span: Span,
) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 2 && items.len() != 3 {
        return Err(Diagnostic::error(
            "L022",
            "`wf/wait-for-instances` expects `(wf/wait-for-instances ids opts-map?)`",
            span,
        ));
    }
    let instance_ids = Box::new(lower_expr(&items[1])?);
    let mut w = WaitForInstancesExpr {
        id: None,
        name: None,
        instance_ids,
        mode: WaitForInstancesMode::All,
        deadline_ms: None,
        breakpoint: None,
    };
    if let Some(opts) = items.get(2) {
        for (kw, val) in expect_options_map(opts, "wf/wait-for-instances")? {
            match kw.as_str() {
                "id" => w.id = Some(expect_string(val, ":id")?),
                "name" => w.name = Some(expect_string(val, ":name")?),
                "mode" => {
                    let m = expect_keyword(val, ":mode")?;
                    w.mode = match m.as_str() {
                        "all" => WaitForInstancesMode::All,
                        "any" => WaitForInstancesMode::Any,
                        other => {
                            return Err(Diagnostic::error(
                                "L023",
                                format!("invalid `:mode` `:{other}` (expected `:all` or `:any`)"),
                                val.span,
                            ));
                        }
                    };
                }
                "deadline-ms" => w.deadline_ms = Some(Box::new(lower_expr(val)?)),
                "breakpoint" => w.breakpoint = Some(expect_bool(val, ":breakpoint")?),
                other => {
                    return Err(Diagnostic::error(
                        "L021",
                        format!("unknown `wf/wait-for-instances` option `:{other}`"),
                        opts.span,
                    )
                    .with_hint(accepted_options(&[
                        "id",
                        "name",
                        "mode",
                        "deadline-ms",
                        "breakpoint",
                    ])));
                }
            }
        }
    }
    Ok(Spanned::new(Expr::WaitForInstances(w), span))
}

fn lower_wf_set_state(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 2 && items.len() != 3 {
        return Err(Diagnostic::error(
            "L022",
            "`wf/set-state` expects `(wf/set-state {:field val ...} opts-map?)`",
            span,
        ));
    }
    let values = parse_expr_map(&items[1])?;
    let mut s = SetStateExpr {
        id: None,
        name: None,
        values,
        breakpoint: None,
    };
    if let Some(opts) = items.get(2) {
        for (kw, val) in expect_options_map(opts, "wf/set-state")? {
            match kw.as_str() {
                "id" => s.id = Some(expect_string(val, ":id")?),
                "name" => s.name = Some(expect_string(val, ":name")?),
                "breakpoint" => s.breakpoint = Some(expect_bool(val, ":breakpoint")?),
                other => {
                    return Err(Diagnostic::error(
                        "L021",
                        format!("unknown `wf/set-state` option `:{other}`"),
                        opts.span,
                    )
                    .with_hint(accepted_options(&["id", "name", "breakpoint"])));
                }
            }
        }
    }
    Ok(Spanned::new(Expr::SetState(s), span))
}

fn lower_wf_get_state(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() > 2 {
        return Err(Diagnostic::error(
            "L022",
            "`wf/get-state` expects `(wf/get-state)` or `(wf/get-state opts-map)`",
            span,
        ));
    }
    let mut g = GetStateExpr {
        id: None,
        name: None,
        breakpoint: None,
    };
    if let Some(opts) = items.get(1) {
        for (kw, val) in expect_options_map(opts, "wf/get-state")? {
            match kw.as_str() {
                "id" => g.id = Some(expect_string(val, ":id")?),
                "name" => g.name = Some(expect_string(val, ":name")?),
                "breakpoint" => g.breakpoint = Some(expect_bool(val, ":breakpoint")?),
                other => {
                    return Err(Diagnostic::error(
                        "L021",
                        format!("unknown `wf/get-state` option `:{other}`"),
                        opts.span,
                    )
                    .with_hint(accepted_options(&["id", "name", "breakpoint"])));
                }
            }
        }
    }
    Ok(Spanned::new(Expr::GetState(g), span))
}

fn lower_wf_log(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 3 && items.len() != 4 {
        return Err(Diagnostic::error(
            "L022",
            "`wf/log` expects `(wf/log :level msg opts-map?)`",
            span,
        ));
    }
    let lvl = expect_keyword(&items[1], "log level")?;
    let level = match lvl.as_str() {
        "debug" => LispLogLevel::Debug,
        "info" => LispLogLevel::Info,
        "warning" | "warn" => LispLogLevel::Warning,
        "error" => LispLogLevel::Error,
        other => {
            return Err(Diagnostic::error(
                "L023",
                format!(
                    "invalid log level `:{other}` (expected `:debug`, `:info`, `:warning`, or `:error`)"
                ),
                items[1].span,
            ));
        }
    };
    let message = Box::new(lower_expr(&items[2])?);
    let mut log = LogExpr {
        id: None,
        name: None,
        level,
        message,
        context: BTreeMap::new(),
        breakpoint: None,
    };
    if let Some(opts) = items.get(3) {
        for (kw, val) in expect_options_map(opts, "wf/log")? {
            match kw.as_str() {
                "id" => log.id = Some(expect_string(val, ":id")?),
                "name" => log.name = Some(expect_string(val, ":name")?),
                "context" => log.context = parse_expr_map(val)?,
                "breakpoint" => log.breakpoint = Some(expect_bool(val, ":breakpoint")?),
                other => {
                    return Err(Diagnostic::error(
                        "L021",
                        format!("unknown `wf/log` option `:{other}`"),
                        opts.span,
                    )
                    .with_hint(accepted_options(&[
                        "id",
                        "name",
                        "context",
                        "breakpoint",
                    ])));
                }
            }
        }
    }
    Ok(Spanned::new(Expr::Log(log), span))
}

fn lower_wf_fail(items: &[Spanned<SExpr>], span: Span) -> Result<Spanned<Expr>, Diagnostic> {
    if items.len() != 2 {
        return Err(Diagnostic::error(
            "L022",
            "`wf/fail` expects `(wf/fail {:category :permanent :code \"CODE\" :message \"msg\" ...})`",
            span,
        ));
    }
    let mut id = None;
    let mut name = None;
    let mut category = None;
    let mut code = None;
    let mut message = None;
    let mut severity = None;
    let mut context = BTreeMap::new();
    let mut breakpoint = None;

    for (kw, val) in expect_options_map(&items[1], "wf/fail")? {
        match kw.as_str() {
            "id" => id = Some(expect_string(val, ":id")?),
            "name" => name = Some(expect_string(val, ":name")?),
            "category" => {
                let c = expect_keyword(val, ":category")?;
                category = Some(match c.as_str() {
                    "transient" => ErrorCategory::Transient,
                    "permanent" => ErrorCategory::Permanent,
                    other => {
                        return Err(Diagnostic::error(
                            "L023",
                            format!(
                                "invalid error category `:{other}` (expected `:transient` or `:permanent`)"
                            ),
                            val.span,
                        ));
                    }
                });
            }
            "code" => code = Some(expect_string(val, ":code")?),
            "message" => message = Some(Box::new(lower_expr(val)?)),
            "severity" => {
                let s = expect_keyword(val, ":severity")?;
                severity = Some(match s.as_str() {
                    "info" => ErrorSeverity::Info,
                    "warning" => ErrorSeverity::Warning,
                    "error" => ErrorSeverity::Error,
                    "critical" => ErrorSeverity::Critical,
                    other => {
                        return Err(Diagnostic::error(
                            "L023",
                            format!(
                                "invalid `:severity` `:{other}` (expected `:info`, `:warning`, `:error`, or `:critical`)"
                            ),
                            val.span,
                        ));
                    }
                });
            }
            "context" => context = parse_expr_map(val)?,
            "breakpoint" => breakpoint = Some(expect_bool(val, ":breakpoint")?),
            other => {
                return Err(Diagnostic::error(
                    "L021",
                    format!("unknown `wf/fail` option `:{other}`"),
                    items[1].span,
                )
                .with_hint(accepted_options(&[
                    "id",
                    "name",
                    "category",
                    "code",
                    "message",
                    "severity",
                    "context",
                    "breakpoint",
                ])));
            }
        }
    }

    let category = category.unwrap_or(ErrorCategory::Permanent);
    let code =
        code.ok_or_else(|| Diagnostic::error("L025", "`wf/fail` requires `:code \"...\"`", span))?;
    let message = message
        .ok_or_else(|| Diagnostic::error("L025", "`wf/fail` requires `:message \"...\"`", span))?;

    Ok(Spanned::new(
        Expr::Error(ErrorExpr {
            id,
            name,
            category,
            code,
            message,
            severity,
            context,
            breakpoint,
        }),
        span,
    ))
}

// ============================================================================
// Helper parsers (options maps, schemas, variables, AI sub-configs, literals)
// ============================================================================

fn expect_options_map<'a>(
    sexpr: &'a Spanned<SExpr>,
    form_name: &str,
) -> Result<Vec<(String, &'a Spanned<SExpr>)>, Diagnostic> {
    let SExpr::Map(entries) = &sexpr.node else {
        return Err(Diagnostic::error(
            "L023",
            format!("`{form_name}` options must be a map literal `{{:key val ...}}`"),
            sexpr.span,
        ));
    };
    let mut out = Vec::with_capacity(entries.len());
    let mut seen = HashSet::new();
    for (k, v) in entries {
        let kw = expect_keyword(k, form_name)?;
        if !seen.insert(kw.clone()) {
            return Err(Diagnostic::error(
                "L012",
                format!("duplicate option `:{kw}` in `{form_name}`"),
                k.span,
            ));
        }
        out.push((kw, v));
    }
    Ok(out)
}

/// The hint of an unknown-option error: the options the form accepts.
fn accepted_options(keys: &[&str]) -> String {
    let listed: Vec<String> = keys.iter().map(|k| format!("`:{k}`")).collect();
    format!("accepted options: {}", listed.join(", "))
}

fn parse_expr_map(sexpr: &Spanned<SExpr>) -> Result<BTreeMap<String, Spanned<Expr>>, Diagnostic> {
    let SExpr::Map(entries) = &sexpr.node else {
        return Err(Diagnostic::error(
            "L023",
            format!(
                "expected map literal `{{...}}`, got {}",
                sexpr.node.kind_name()
            ),
            sexpr.span,
        ));
    };
    let mut map = BTreeMap::new();
    for (k, v) in entries {
        let key = expect_map_key_str(k)?;
        if map.contains_key(&key) {
            return Err(Diagnostic::error(
                "L012",
                format!("duplicate map key `{key}`"),
                k.span,
            ));
        }
        map.insert(key, lower_expr(v)?);
    }
    Ok(map)
}

fn parse_schema_map(
    sexpr: &Spanned<SExpr>,
) -> Result<BTreeMap<String, LispSchemaField>, Diagnostic> {
    let SExpr::Map(entries) = &sexpr.node else {
        return Err(Diagnostic::error(
            "L023",
            format!(
                "expected schema map `{{...}}`, got {}",
                sexpr.node.kind_name()
            ),
            sexpr.span,
        ));
    };
    let mut map = BTreeMap::new();
    for (k, v) in entries {
        let key = expect_map_key_str(k)?;
        if map.contains_key(&key) {
            return Err(Diagnostic::error(
                "L012",
                format!("duplicate schema field `{key}`"),
                k.span,
            ));
        }
        map.insert(key, parse_schema_field(v)?);
    }
    Ok(map)
}

fn parse_schema_field(sexpr: &Spanned<SExpr>) -> Result<LispSchemaField, Diagnostic> {
    let SExpr::Map(entries) = &sexpr.node else {
        return Err(Diagnostic::error(
            "L023",
            "schema field definition must be a map `{:type :string ...}`",
            sexpr.span,
        ));
    };
    let mut field_type = None;
    let mut description = None;
    let mut required = false;
    let mut nullable = None;
    let mut default = None;
    let mut example = None;
    let mut items = None;
    let mut enum_values = None;
    let mut integration = None;
    let mut properties = None;
    let mut label = None;
    let mut placeholder = None;
    let mut order = None;
    let mut format = None;
    let mut min = None;
    let mut max = None;
    let mut pattern = None;
    let mut visible_when = None;
    let mut required_when = None;

    for (k, v) in entries {
        let kw = expect_keyword(k, "schema field key")?;
        match kw.as_str() {
            "type" => field_type = Some(parse_data_type(v)?),
            "description" => description = Some(expect_string(v, ":description")?),
            "required" => required = expect_bool(v, ":required")?,
            "nullable" => nullable = Some(expect_bool(v, ":nullable")?),
            "default" => default = Some(sexpr_to_const_json(v)?),
            "example" => example = Some(sexpr_to_const_json(v)?),
            "items" => items = Some(Box::new(parse_schema_field(v)?)),
            "enum" => {
                let SExpr::Vector(elems) = &v.node else {
                    return Err(Diagnostic::error(
                        "L023",
                        "`:enum` must be a vector of literal values",
                        v.span,
                    ));
                };
                let mut out = Vec::with_capacity(elems.len());
                for elem in elems {
                    out.push(sexpr_to_const_json(elem)?);
                }
                enum_values = Some(out);
            }
            "integration" => integration = Some(expect_string(v, ":integration")?),
            "properties" => properties = Some(parse_schema_map(v)?),
            "label" => label = Some(expect_string(v, ":label")?),
            "placeholder" => placeholder = Some(expect_string(v, ":placeholder")?),
            "order" => order = Some(expect_i32(v, ":order")?),
            "format" => format = Some(expect_string(v, ":format")?),
            "min" => min = Some(expect_f64(v, ":min")?),
            "max" => max = Some(expect_f64(v, ":max")?),
            "pattern" => pattern = Some(expect_string(v, ":pattern")?),
            "visible-when" => {
                let (mut params, body) = parse_callback_fn(v, 1, 1, true, true, "`:visible-when`")?;
                visible_when = Some(SchemaCondition {
                    param: params.remove(0),
                    body: Box::new(body),
                });
            }
            "required-when" => {
                let (mut params, body) =
                    parse_callback_fn(v, 1, 1, true, true, "`:required-when`")?;
                required_when = Some(SchemaCondition {
                    param: params.remove(0),
                    body: Box::new(body),
                });
            }
            other => {
                return Err(Diagnostic::error(
                    "L021",
                    format!("unknown schema field option `:{other}`"),
                    k.span,
                )
                .with_hint(accepted_options(&[
                    "type",
                    "description",
                    "required",
                    "nullable",
                    "default",
                    "example",
                    "items",
                    "enum",
                    "integration",
                    "properties",
                    "label",
                    "placeholder",
                    "order",
                    "format",
                    "min",
                    "max",
                    "pattern",
                    "visible-when",
                    "required-when",
                ])));
            }
        }
    }

    let field_type = field_type.ok_or_else(|| {
        Diagnostic::error(
            "L025",
            "schema field map requires `:type` (e.g. `:string`, `:integer`, `:object`)",
            sexpr.span,
        )
    })?;

    Ok(LispSchemaField {
        field_type,
        description,
        required,
        nullable,
        default,
        example,
        items,
        enum_values,
        integration,
        properties,
        label,
        placeholder,
        order,
        format,
        min,
        max,
        pattern,
        visible_when,
        required_when,
    })
}

fn parse_variable_map(
    sexpr: &Spanned<SExpr>,
) -> Result<BTreeMap<String, LispVariable>, Diagnostic> {
    let SExpr::Map(entries) = &sexpr.node else {
        return Err(Diagnostic::error(
            "L023",
            "`:variables` must be a map `{:varName {:type :string :value \"...\"}}`",
            sexpr.span,
        ));
    };
    let mut map = BTreeMap::new();
    for (k, v) in entries {
        let key = expect_map_key_str(k)?;
        if map.contains_key(&key) {
            return Err(Diagnostic::error(
                "L012",
                format!("duplicate variable `{key}`"),
                k.span,
            ));
        }
        let SExpr::Map(fields) = &v.node else {
            return Err(Diagnostic::error(
                "L023",
                "variable definition must be a map `{:type :string :value ...}`",
                v.span,
            ));
        };
        let mut var_type = None;
        let mut value = None;
        let mut description = None;
        for (fk, fv) in fields {
            let kw = expect_keyword(fk, "variable option")?;
            match kw.as_str() {
                "type" => var_type = Some(parse_data_type(fv)?),
                "value" => value = Some(sexpr_to_const_json(fv)?),
                "description" => description = Some(expect_string(fv, ":description")?),
                other => {
                    return Err(Diagnostic::error(
                        "L021",
                        format!("unknown variable option `:{other}`"),
                        fk.span,
                    )
                    .with_hint(accepted_options(&[
                        "type",
                        "value",
                        "description",
                    ])));
                }
            }
        }
        let var_type = var_type.ok_or_else(|| {
            Diagnostic::error("L025", "variable definition requires `:type`", v.span)
        })?;
        let value = value.ok_or_else(|| {
            Diagnostic::error("L025", "variable definition requires `:value`", v.span)
        })?;
        map.insert(
            key,
            LispVariable {
                var_type,
                value,
                description,
            },
        );
    }
    Ok(map)
}

fn parse_ai_tools_map(sexpr: &Spanned<SExpr>) -> Result<BTreeMap<String, LispAiTool>, Diagnostic> {
    let SExpr::Map(entries) = &sexpr.node else {
        return Err(Diagnostic::error(
            "L023",
            "`:tools` must be a map `{:toolName {:tool-type ...}}`",
            sexpr.span,
        ));
    };
    let mut out = BTreeMap::new();
    for (k, v) in entries {
        let name = expect_map_key_str(k)?;
        let SExpr::Map(fields) = &v.node else {
            return Err(Diagnostic::error(
                "L023",
                "tool definition must be a map `{:tool-type :agent ...}`",
                v.span,
            ));
        };
        let mut tool_type = None;
        let mut description = None;
        let mut agent_id = None;
        let mut capability_id = None;
        let mut child_workflow_id = None;
        let mut child_version = None;
        let mut connection = None;
        let mut fixed_inputs = BTreeMap::new();
        let mut max_retries = None;
        let mut retry_delay_ms = None;
        let mut timeout_ms = None;
        let mut response_schema = BTreeMap::new();
        let mut action = None;

        for (fk, fv) in fields {
            let kw = expect_keyword(fk, "tool option")?;
            match kw.as_str() {
                "tool-type" => tool_type = Some(expect_keyword(fv, ":tool-type")?),
                "description" => description = Some(expect_string(fv, ":description")?),
                "agent-id" => agent_id = Some(expect_string(fv, ":agent-id")?),
                "capability-id" => capability_id = Some(expect_string(fv, ":capability-id")?),
                "child-workflow-id" => {
                    child_workflow_id = Some(expect_string(fv, ":child-workflow-id")?);
                }
                "child-version" => child_version = Some(parse_child_version(fv)?),
                "connection" => connection = Some(Box::new(lower_expr(fv)?)),
                "fixed-inputs" => fixed_inputs = parse_expr_map(fv)?,
                "max-retries" => max_retries = Some(expect_u32(fv, ":max-retries")?),
                "retry-delay-ms" => {
                    retry_delay_ms = Some(expect_nonneg_int(fv, ":retry-delay-ms")?);
                }
                "timeout-ms" => timeout_ms = Some(Box::new(lower_expr(fv)?)),
                "response-schema" => response_schema = parse_schema_map(fv)?,
                "action" => action = Some(parse_wait_action(fv)?),
                other => {
                    return Err(Diagnostic::error(
                        "L021",
                        format!("unknown tool option `:{other}`"),
                        fk.span,
                    )
                    .with_hint(accepted_options(&[
                        "tool-type",
                        "description",
                        "agent-id",
                        "capability-id",
                        "child-workflow-id",
                        "child-version",
                        "connection",
                        "fixed-inputs",
                        "max-retries",
                        "retry-delay-ms",
                        "timeout-ms",
                        "response-schema",
                        "action",
                    ])));
                }
            }
        }
        let tool = match tool_type.as_deref() {
            Some("agent") => LispAiTool::Agent {
                description,
                agent_id: agent_id.ok_or_else(|| {
                    Diagnostic::error("L025", "agent tool requires `:agent-id`", v.span)
                })?,
                capability_id: capability_id.ok_or_else(|| {
                    Diagnostic::error("L025", "agent tool requires `:capability-id`", v.span)
                })?,
                connection,
                fixed_inputs,
                max_retries,
                retry_delay_ms,
                timeout_ms,
            },
            Some("embed-workflow") => LispAiTool::EmbedWorkflow {
                description,
                child_workflow_id: child_workflow_id.ok_or_else(|| {
                    Diagnostic::error(
                        "L025",
                        "embed-workflow tool requires `:child-workflow-id`",
                        v.span,
                    )
                })?,
                child_version: child_version.unwrap_or(LispChildVersion::Latest),
                fixed_inputs,
                max_retries,
                retry_delay_ms,
                timeout_ms,
            },
            Some("wait-for-signal") => LispAiTool::WaitForSignal {
                description,
                timeout_ms,
                response_schema,
                action,
            },
            Some(other) => {
                return Err(Diagnostic::error(
                    "L023",
                    format!(
                        "invalid `:tool-type` `:{other}` (expected `:agent`, `:embed-workflow`, or `:wait-for-signal`)"
                    ),
                    v.span,
                ));
            }
            None => {
                return Err(Diagnostic::error(
                    "L025",
                    "tool definition requires `:tool-type`",
                    v.span,
                ));
            }
        };
        out.insert(name, tool);
    }
    Ok(out)
}

fn parse_ai_memory(sexpr: &Spanned<SExpr>) -> Result<LispAiMemory, Diagnostic> {
    let SExpr::Map(fields) = &sexpr.node else {
        return Err(Diagnostic::error(
            "L023",
            "`:memory` must be a map `{:agent-id \"...\" :conversation-id ...}`",
            sexpr.span,
        ));
    };
    let mut agent_id = None;
    let mut connection = None;
    let mut conversation_id = None;
    let mut compaction = None;
    for (k, v) in fields {
        let kw = expect_keyword(k, ":memory option")?;
        match kw.as_str() {
            "agent-id" => agent_id = Some(expect_string(v, ":agent-id")?),
            "connection" => connection = Some(Box::new(lower_expr(v)?)),
            "conversation-id" => conversation_id = Some(Box::new(lower_expr(v)?)),
            "compaction" => {
                let SExpr::Map(cfields) = &v.node else {
                    return Err(Diagnostic::error(
                        "L023",
                        "`:compaction` must be a map",
                        v.span,
                    ));
                };
                let mut max_messages = None;
                let mut strategy = None;
                for (ck, cv) in cfields {
                    let ckw = expect_keyword(ck, ":compaction option")?;
                    match ckw.as_str() {
                        "max-messages" => {
                            max_messages = Some(expect_pos_u32(cv, ":max-messages")?);
                        }
                        "strategy" => {
                            let s = expect_keyword(cv, ":strategy")?;
                            strategy = Some(match s.as_str() {
                                "sliding-window" => LispCompactionStrategy::SlidingWindow,
                                "summarize" => LispCompactionStrategy::Summarize,
                                other => {
                                    return Err(Diagnostic::error(
                                        "L023",
                                        format!("invalid `:strategy` `:{other}`"),
                                        cv.span,
                                    ));
                                }
                            });
                        }
                        other => {
                            return Err(Diagnostic::error(
                                "L021",
                                format!("unknown `:compaction` option `:{other}`"),
                                ck.span,
                            )
                            .with_hint(accepted_options(&["max-messages", "strategy"])));
                        }
                    }
                }
                compaction = Some(LispCompactionConfig {
                    max_messages,
                    strategy,
                });
            }
            other => {
                return Err(Diagnostic::error(
                    "L021",
                    format!("unknown `:memory` option `:{other}`"),
                    k.span,
                )
                .with_hint(accepted_options(&[
                    "agent-id",
                    "connection",
                    "conversation-id",
                    "compaction",
                ])));
            }
        }
    }
    Ok(LispAiMemory {
        agent_id: agent_id.ok_or_else(|| {
            Diagnostic::error("L025", "`:memory` requires `:agent-id`", sexpr.span)
        })?,
        connection,
        conversation_id: conversation_id.ok_or_else(|| {
            Diagnostic::error("L025", "`:memory` requires `:conversation-id`", sexpr.span)
        })?,
        compaction,
    })
}

fn parse_ai_mcp_map(
    sexpr: &Spanned<SExpr>,
) -> Result<BTreeMap<String, LispAiMcpServer>, Diagnostic> {
    let SExpr::Map(entries) = &sexpr.node else {
        return Err(Diagnostic::error(
            "L023",
            "`:mcp` must be a map `{:server {:connection ...}}`",
            sexpr.span,
        ));
    };
    let mut out = BTreeMap::new();
    for (k, v) in entries {
        let name = expect_map_key_str(k)?;
        let SExpr::Map(fields) = &v.node else {
            return Err(Diagnostic::error(
                "L023",
                "MCP server entry must be `{:connection ...}`",
                v.span,
            ));
        };
        let mut connection = None;
        for (fk, fv) in fields {
            let kw = expect_keyword(fk, "MCP option")?;
            match kw.as_str() {
                "connection" => connection = Some(Box::new(lower_expr(fv)?)),
                other => {
                    return Err(Diagnostic::error(
                        "L021",
                        format!("unknown `:mcp` server option `:{other}`"),
                        fk.span,
                    )
                    .with_hint(accepted_options(&["connection"])));
                }
            }
        }
        out.insert(
            name,
            LispAiMcpServer {
                connection: connection.ok_or_else(|| {
                    Diagnostic::error("L025", "MCP server requires `:connection`", v.span)
                })?,
            },
        );
    }
    Ok(out)
}

fn parse_wait_action(sexpr: &Spanned<SExpr>) -> Result<LispWaitForSignalAction, Diagnostic> {
    let SExpr::Map(fields) = &sexpr.node else {
        return Err(Diagnostic::error(
            "L023",
            "`:action` must be a map `{:key ... :correlation {...} :context {...}}`",
            sexpr.span,
        ));
    };
    let mut key = None;
    let mut correlation = BTreeMap::new();
    let mut context = BTreeMap::new();
    for (k, v) in fields {
        let kw = expect_keyword(k, ":action option")?;
        match kw.as_str() {
            "key" => key = Some(expect_string(v, ":key")?),
            "correlation" => correlation = parse_expr_map(v)?,
            "context" => context = parse_expr_map(v)?,
            other => {
                return Err(Diagnostic::error(
                    "L021",
                    format!("unknown `:action` option `:{other}`"),
                    k.span,
                )
                .with_hint(accepted_options(&["key", "correlation", "context"])));
            }
        }
    }
    Ok(LispWaitForSignalAction {
        key,
        correlation,
        context,
    })
}

fn parse_data_type(sexpr: &Spanned<SExpr>) -> Result<DataType, Diagnostic> {
    let kw = expect_keyword(sexpr, "data type")?;
    if kw == "json" {
        return Err(Diagnostic::error(
            "L023",
            "`:json` is not a valid Runtara data type",
            sexpr.span,
        )
        .with_hint("use `:object` (or `:array`) instead of `:json`"));
    }
    DataType::parse_keyword(&kw).ok_or_else(|| {
        Diagnostic::error(
            "L023",
            format!("unknown data type `:{kw}`"),
            sexpr.span,
        )
        .with_hint("expected one of :string, :integer, :number, :boolean, :array, :object, :file, :connection")
    })
}

fn parse_child_version(sexpr: &Spanned<SExpr>) -> Result<LispChildVersion, Diagnostic> {
    match &sexpr.node {
        SExpr::Keyword(k) if k == "latest" => Ok(LispChildVersion::Latest),
        SExpr::Int(n) if *n > 0 => Ok(LispChildVersion::Specific(
            NonZeroU32::new(*n as u32).unwrap(),
        )),
        _ => Err(Diagnostic::error(
            "L023",
            "child version must be `:latest` or a positive integer",
            sexpr.span,
        )),
    }
}

fn parse_parallelism(sexpr: &Spanned<SExpr>) -> Result<Parallelism, Diagnostic> {
    match &sexpr.node {
        SExpr::Keyword(k) if k == "unlimited" => Ok(Parallelism::Unlimited),
        SExpr::Int(n) if *n > 0 => Ok(Parallelism::Bounded(NonZeroU32::new(*n as u32).unwrap())),
        _ => Err(Diagnostic::error(
            "L023",
            "`:parallelism` must be a positive integer or `:unlimited`",
            sexpr.span,
        )),
    }
}

fn parse_label_concurrency(sexpr: &Spanned<SExpr>) -> Result<LabelConcurrency, Diagnostic> {
    let kw = expect_keyword(sexpr, ":label-concurrency")?;
    match kw.as_str() {
        "allow" => Ok(LabelConcurrency::Allow),
        "queue" => Ok(LabelConcurrency::Queue),
        "refuse" => Ok(LabelConcurrency::Refuse),
        "once" => Ok(LabelConcurrency::Once),
        other => Err(Diagnostic::error(
            "L023",
            format!(
                "invalid `:label-concurrency` `:{other}` (expected `:allow`, `:queue`, `:refuse`, or `:once`)"
            ),
            sexpr.span,
        )),
    }
}

fn parse_case_literal(sexpr: &Spanned<SExpr>) -> Result<Spanned<CaseLiteral>, Diagnostic> {
    let lit = match &sexpr.node {
        SExpr::Nil => CaseLiteral::Nil,
        SExpr::Bool(b) => CaseLiteral::Bool(*b),
        SExpr::Int(n) => CaseLiteral::Int(*n),
        SExpr::Float(f) => CaseLiteral::Float(*f),
        SExpr::Str(s) => CaseLiteral::Str(s.clone()),
        SExpr::Keyword(k) => CaseLiteral::Keyword(k.clone()),
        other => {
            return Err(Diagnostic::error(
                "L023",
                format!(
                    "`case` match value must be a literal, got {}",
                    other.kind_name()
                ),
                sexpr.span,
            ));
        }
    };
    Ok(Spanned::new(lit, sexpr.span))
}

fn sexpr_to_const_json(sexpr: &Spanned<SExpr>) -> Result<Value, Diagnostic> {
    Ok(match &sexpr.node {
        SExpr::Nil => Value::Null,
        SExpr::Bool(b) => Value::Bool(*b),
        SExpr::Int(n) => Value::from(*n),
        SExpr::Float(f) => serde_json::Number::from_f64(*f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        SExpr::Str(s) | SExpr::Keyword(s) => Value::String(s.clone()),
        SExpr::Vector(items) | SExpr::Set(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(sexpr_to_const_json(item)?);
            }
            Value::Array(out)
        }
        SExpr::Map(entries) => {
            let mut map = serde_json::Map::with_capacity(entries.len());
            for (k, v) in entries {
                map.insert(expect_map_key_str(k)?, sexpr_to_const_json(v)?);
            }
            Value::Object(map)
        }
        other => {
            return Err(Diagnostic::error(
                "L023",
                format!("expected constant EDN value, got {}", other.kind_name()),
                sexpr.span,
            ));
        }
    })
}

fn expect_ident(sexpr: &Spanned<SExpr>, role: &str) -> Result<Spanned<String>, Diagnostic> {
    match &sexpr.node {
        SExpr::Symbol(s) if !s.contains('.') && !s.contains('/') => {
            Ok(Spanned::new(s.clone(), sexpr.span))
        }
        _ => Err(Diagnostic::error(
            "L023",
            format!("expected plain identifier for {role}"),
            sexpr.span,
        )),
    }
}

fn expect_keyword(sexpr: &Spanned<SExpr>, role: &str) -> Result<String, Diagnostic> {
    match &sexpr.node {
        SExpr::Keyword(k) => Ok(k.clone()),
        other => Err(Diagnostic::error(
            "L023",
            format!("expected keyword for {role}, got {}", other.kind_name()),
            sexpr.span,
        )),
    }
}

fn expect_map_key_str(sexpr: &Spanned<SExpr>) -> Result<String, Diagnostic> {
    match &sexpr.node {
        SExpr::Keyword(k) => Ok(k.clone()),
        SExpr::Str(s) => Ok(s.clone()),
        other => Err(Diagnostic::error(
            "L014",
            format!(
                "map key must be a keyword or string, got {}",
                other.kind_name()
            ),
            sexpr.span,
        )),
    }
}

fn expect_string(sexpr: &Spanned<SExpr>, role: &str) -> Result<String, Diagnostic> {
    match &sexpr.node {
        SExpr::Str(s) => Ok(s.clone()),
        other => Err(Diagnostic::error(
            "L023",
            format!("expected string for {role}, got {}", other.kind_name()),
            sexpr.span,
        )),
    }
}

fn expect_bool(sexpr: &Spanned<SExpr>, role: &str) -> Result<bool, Diagnostic> {
    match &sexpr.node {
        SExpr::Bool(b) => Ok(*b),
        other => Err(Diagnostic::error(
            "L023",
            format!("expected boolean for {role}, got {}", other.kind_name()),
            sexpr.span,
        )),
    }
}

fn expect_nonneg_int(sexpr: &Spanned<SExpr>, role: &str) -> Result<u64, Diagnostic> {
    match &sexpr.node {
        SExpr::Int(n) if *n >= 0 => Ok(*n as u64),
        _ => Err(Diagnostic::error(
            "L023",
            format!("expected non-negative integer for {role}"),
            sexpr.span,
        )),
    }
}

fn expect_u32(sexpr: &Spanned<SExpr>, role: &str) -> Result<u32, Diagnostic> {
    match &sexpr.node {
        SExpr::Int(n) if *n >= 0 && *n <= u32::MAX as i64 => Ok(*n as u32),
        _ => Err(Diagnostic::error(
            "L023",
            format!("expected non-negative 32-bit integer for {role}"),
            sexpr.span,
        )),
    }
}

fn expect_i32(sexpr: &Spanned<SExpr>, role: &str) -> Result<i32, Diagnostic> {
    match &sexpr.node {
        SExpr::Int(n) if *n >= i32::MIN as i64 && *n <= i32::MAX as i64 => Ok(*n as i32),
        _ => Err(Diagnostic::error(
            "L023",
            format!("expected 32-bit integer for {role}"),
            sexpr.span,
        )),
    }
}

fn expect_pos_u32(sexpr: &Spanned<SExpr>, role: &str) -> Result<NonZeroU32, Diagnostic> {
    match &sexpr.node {
        SExpr::Int(n) if *n > 0 && *n <= u32::MAX as i64 => Ok(NonZeroU32::new(*n as u32).unwrap()),
        _ => Err(Diagnostic::error(
            "L023",
            format!("expected positive integer for {role}"),
            sexpr.span,
        )),
    }
}

fn expect_pos_u64(sexpr: &Spanned<SExpr>, role: &str) -> Result<NonZeroU64, Diagnostic> {
    match &sexpr.node {
        SExpr::Int(n) if *n > 0 => Ok(NonZeroU64::new(*n as u64).unwrap()),
        _ => Err(Diagnostic::error(
            "L023",
            format!("expected positive integer for {role}"),
            sexpr.span,
        )),
    }
}

fn expect_f64(sexpr: &Spanned<SExpr>, role: &str) -> Result<f64, Diagnostic> {
    match &sexpr.node {
        SExpr::Int(n) => Ok(*n as f64),
        SExpr::Float(f) => Ok(*f),
        _ => Err(Diagnostic::error(
            "L023",
            format!("expected number for {role}"),
            sexpr.span,
        )),
    }
}

// ============================================================================
// Pure `defn-` helper inlining (capture-avoiding AST substitution)
// ============================================================================

fn inline_helper_call(
    helper: &LispHelper,
    args: &[Spanned<SExpr>],
    span: Span,
) -> Result<Spanned<Expr>, Diagnostic> {
    if args.len() != helper.params.len() {
        return Err(Diagnostic::error(
            "L022",
            format!(
                "wrong number of arguments ({}) for helper `{}` (expected {})",
                args.len(),
                helper.name.node,
                helper.params.len()
            ),
            span,
        ));
    }
    let mut subst: BTreeMap<String, Spanned<Expr>> = BTreeMap::new();
    let mut lowered_args = Vec::with_capacity(args.len());
    for (param, arg_sexpr) in helper.params.iter().zip(args) {
        let arg_expr = lower_expr(arg_sexpr)?;
        if param.node != "_" {
            subst.insert(param.node.clone(), arg_expr.clone());
        }
        lowered_args.push(arg_expr);
    }
    let mut counter = 0usize;
    let mut inlined = substitute_expr(&helper.body, &subst, &mut counter);
    inlined.span = span;
    Ok(Spanned::new(
        Expr::HelperCall {
            name: helper.name.node.clone(),
            args: lowered_args,
            inlined: Box::new(inlined),
        },
        span,
    ))
}

fn free_vars_in_subst(subst: &BTreeMap<String, Spanned<Expr>>) -> HashSet<String> {
    let mut out = HashSet::new();
    for expr in subst.values() {
        collect_free_vars(&expr.node, &HashSet::new(), &mut out);
    }
    out
}

fn collect_free_vars(expr: &Expr, bound: &HashSet<String>, out: &mut HashSet<String>) {
    match expr {
        Expr::Path(p) => {
            if !bound.contains(&p.root) {
                out.insert(p.root.clone());
            }
        }
        Expr::Vector(items) | Expr::Set(items) | Expr::Do(items) => {
            for i in items {
                collect_free_vars(&i.node, bound, out);
            }
        }
        Expr::Map(entries) => {
            for (_, v) in entries {
                collect_free_vars(&v.node, bound, out);
            }
        }
        Expr::KeywordLookup {
            target, default, ..
        } => {
            collect_free_vars(&target.node, bound, out);
            if let Some(d) = default {
                collect_free_vars(&d.node, bound, out);
            }
        }
        Expr::PureCall { args, .. } | Expr::HelperCall { args, .. } => {
            for a in args {
                collect_free_vars(&a.node, bound, out);
            }
        }
        Expr::Coll {
            params,
            body,
            collection,
            init,
            ..
        } => {
            if let Some(i) = init {
                collect_free_vars(&i.node, bound, out);
            }
            collect_free_vars(&collection.node, bound, out);
            let mut inner = bound.clone();
            inner.extend(params.iter().map(|p| p.node.clone()));
            collect_free_vars(&body.node, &inner, out);
        }
        Expr::Let { bindings, body } => {
            let mut inner = bound.clone();
            for b in bindings {
                collect_free_vars(&b.value.node, &inner, out);
                for def in b.pattern.default_exprs() {
                    collect_free_vars(&def.node, &inner, out);
                }
                for n in b.pattern.bound_names() {
                    inner.insert(n.to_string());
                }
            }
            collect_free_vars(&body.node, &inner, out);
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_free_vars(&cond.node, bound, out);
            collect_free_vars(&then_branch.node, bound, out);
            if let Some(el) = else_branch {
                collect_free_vars(&el.node, bound, out);
            }
        }
        Expr::Case {
            scrutinee,
            arms,
            else_branch,
        } => {
            collect_free_vars(&scrutinee.node, bound, out);
            for (_, a) in arms {
                collect_free_vars(&a.node, bound, out);
            }
            if let Some(el) = else_branch {
                collect_free_vars(&el.node, bound, out);
            }
        }
        Expr::Cond { arms, else_branch } => {
            for (c, a) in arms {
                collect_free_vars(&c.node, bound, out);
                collect_free_vars(&a.node, bound, out);
            }
            if let Some(el) = else_branch {
                collect_free_vars(&el.node, bound, out);
            }
        }
        _ => {}
    }
}

fn fresh_alpha_name(base: &str, avoid: &HashSet<String>, counter: &mut usize) -> String {
    loop {
        *counter += 1;
        let candidate = format!("{base}__{}", *counter);
        if !avoid.contains(&candidate) {
            return candidate;
        }
    }
}

fn substitute_expr(
    expr: &Spanned<Expr>,
    subst: &BTreeMap<String, Spanned<Expr>>,
    counter: &mut usize,
) -> Spanned<Expr> {
    if subst.is_empty() {
        return expr.clone();
    }
    let span = expr.span;
    let node = match &expr.node {
        Expr::Nil
        | Expr::Bool(_)
        | Expr::Int(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Keyword(_) => expr.node.clone(),
        Expr::Path(p) => {
            if let Some(rep) = subst.get(&p.root) {
                if p.segments.is_empty() {
                    return rep.clone();
                }
                let mut cur = rep.clone();
                for seg in &p.segments {
                    cur = Spanned::new(
                        Expr::KeywordLookup {
                            key: seg.clone(),
                            target: Box::new(cur),
                            default: None,
                        },
                        span,
                    );
                }
                return cur;
            }
            Expr::Path(p.clone())
        }
        Expr::Vector(items) => Expr::Vector(
            items
                .iter()
                .map(|i| substitute_expr(i, subst, counter))
                .collect(),
        ),
        Expr::Set(items) => Expr::Set(
            items
                .iter()
                .map(|i| substitute_expr(i, subst, counter))
                .collect(),
        ),
        Expr::Map(entries) => Expr::Map(
            entries
                .iter()
                .map(|(k, v)| (k.clone(), substitute_expr(v, subst, counter)))
                .collect(),
        ),
        Expr::KeywordLookup {
            key,
            target,
            default,
        } => Expr::KeywordLookup {
            key: key.clone(),
            target: Box::new(substitute_expr(target, subst, counter)),
            default: default
                .as_deref()
                .map(|d| Box::new(substitute_expr(d, subst, counter))),
        },
        Expr::PureCall { op, args } => Expr::PureCall {
            op: *op,
            args: args
                .iter()
                .map(|a| substitute_expr(a, subst, counter))
                .collect(),
        },
        Expr::HelperCall {
            name,
            args,
            inlined,
        } => Expr::HelperCall {
            name: name.clone(),
            args: args
                .iter()
                .map(|a| substitute_expr(a, subst, counter))
                .collect(),
            inlined: Box::new(substitute_expr(inlined, subst, counter)),
        },
        Expr::Coll {
            op,
            params,
            body,
            collection,
            init,
        } => {
            let new_init = init
                .as_deref()
                .map(|i| Box::new(substitute_expr(i, subst, counter)));
            let new_coll = Box::new(substitute_expr(collection, subst, counter));
            let (new_params, new_body) = match params.as_slice() {
                [a, b] => {
                    let (a, b, body) = substitute_two_binders(a, b, body, subst, counter);
                    (vec![a, b], body)
                }
                [a] => {
                    let (a, body) = substitute_one_binder(a, body, subst, counter);
                    (vec![a], body)
                }
                _ => (
                    params.clone(),
                    Box::new(substitute_expr(body, subst, counter)),
                ),
            };
            Expr::Coll {
                op: op.clone(),
                params: new_params,
                body: new_body,
                collection: new_coll,
                init: new_init,
            }
        }
        Expr::Let { bindings, body } => {
            let mut cur_subst = subst.clone();
            let mut new_bindings = Vec::with_capacity(bindings.len());
            for b in bindings {
                let new_val = substitute_expr(&b.value, &cur_subst, counter);
                let new_pat = substitute_let_pattern(&b.pattern, &mut cur_subst, counter);
                new_bindings.push(LetBinding {
                    pattern: new_pat,
                    value: new_val,
                });
            }
            let new_body = Box::new(substitute_expr(body, &cur_subst, counter));
            Expr::Let {
                bindings: new_bindings,
                body: new_body,
            }
        }
        Expr::Do(exprs) => Expr::Do(
            exprs
                .iter()
                .map(|e| substitute_expr(e, subst, counter))
                .collect(),
        ),
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => Expr::If {
            cond: Box::new(substitute_expr(cond, subst, counter)),
            then_branch: Box::new(substitute_expr(then_branch, subst, counter)),
            else_branch: else_branch
                .as_deref()
                .map(|e| Box::new(substitute_expr(e, subst, counter))),
        },
        Expr::Case {
            scrutinee,
            arms,
            else_branch,
        } => Expr::Case {
            scrutinee: Box::new(substitute_expr(scrutinee, subst, counter)),
            arms: arms
                .iter()
                .map(|(lit, arm)| (lit.clone(), substitute_expr(arm, subst, counter)))
                .collect(),
            else_branch: else_branch
                .as_deref()
                .map(|e| Box::new(substitute_expr(e, subst, counter))),
        },
        Expr::Cond { arms, else_branch } => Expr::Cond {
            arms: arms
                .iter()
                .map(|(t, a)| {
                    (
                        substitute_expr(t, subst, counter),
                        substitute_expr(a, subst, counter),
                    )
                })
                .collect(),
            else_branch: else_branch
                .as_deref()
                .map(|e| Box::new(substitute_expr(e, subst, counter))),
        },
        // Effectful expressions (possible when harmonizing `wf/while` body parameter names)
        Expr::Agent(a) => {
            let mut next = a.clone();
            next.connection = a
                .connection
                .as_deref()
                .map(|c| Box::new(substitute_expr(c, subst, counter)));
            next.timeout_ms = a
                .timeout_ms
                .as_deref()
                .map(|t| Box::new(substitute_expr(t, subst, counter)));
            next.input = a
                .input
                .iter()
                .map(|(k, v)| (k.clone(), substitute_expr(v, subst, counter)))
                .collect();
            Expr::Agent(next)
        }
        Expr::EmbedWorkflow(e) => {
            let mut next = e.clone();
            next.timeout_ms = e
                .timeout_ms
                .as_deref()
                .map(|t| Box::new(substitute_expr(t, subst, counter)));
            next.input = e
                .input
                .iter()
                .map(|(k, v)| (k.clone(), substitute_expr(v, subst, counter)))
                .collect();
            Expr::EmbedWorkflow(next)
        }
        Expr::Delay(d) => {
            let mut next = d.clone();
            next.duration_ms = Box::new(substitute_expr(&d.duration_ms, subst, counter));
            Expr::Delay(next)
        }
        Expr::Journal(j) => {
            let mut next = j.clone();
            next.bound = j
                .bound
                .as_ref()
                .map(|b| Box::new(substitute_expr(b, subst, counter)));
            Expr::Journal(next)
        }
        Expr::Log(l) => {
            let mut next = l.clone();
            next.message = Box::new(substitute_expr(&l.message, subst, counter));
            next.context = l
                .context
                .iter()
                .map(|(k, v)| (k.clone(), substitute_expr(v, subst, counter)))
                .collect();
            Expr::Log(next)
        }
        Expr::Error(e) => {
            let mut next = e.clone();
            next.message = Box::new(substitute_expr(&e.message, subst, counter));
            next.context = e
                .context
                .iter()
                .map(|(k, v)| (k.clone(), substitute_expr(v, subst, counter)))
                .collect();
            Expr::Error(next)
        }
        Expr::SetState(s) => {
            let mut next = s.clone();
            next.values = s
                .values
                .iter()
                .map(|(k, v)| (k.clone(), substitute_expr(v, subst, counter)))
                .collect();
            Expr::SetState(next)
        }
        Expr::Parallel { branches } => Expr::Parallel {
            branches: branches
                .iter()
                .map(|b| ParallelBinding {
                    name: b.name.clone(),
                    value: substitute_expr(&b.value, subst, counter),
                })
                .collect(),
        },
        Expr::Try {
            body,
            error_var,
            catch_arms,
            else_branch,
        } => {
            let new_body = Box::new(substitute_expr(body, subst, counter));
            let mut catch_subst = subst.clone();
            catch_subst.remove(&error_var.node);
            Expr::Try {
                body: new_body,
                error_var: error_var.clone(),
                catch_arms: catch_arms
                    .iter()
                    .map(|(c, h)| {
                        (
                            substitute_expr(c, &catch_subst, counter),
                            substitute_expr(h, &catch_subst, counter),
                        )
                    })
                    .collect(),
                else_branch: else_branch
                    .as_deref()
                    .map(|e| Box::new(substitute_expr(e, &catch_subst, counter))),
            }
        }
        Expr::Split(s) => {
            let mut next = s.clone();
            next.collection = Box::new(substitute_expr(&s.collection, subst, counter));
            let mut inner_subst = subst.clone();
            inner_subst.remove(&s.item_var.node);
            if let Some(idx) = &s.index_var {
                inner_subst.remove(&idx.node);
            }
            next.body = Box::new(substitute_expr(&s.body, &inner_subst, counter));
            Expr::Split(next)
        }
        other => other.clone(),
    };
    Spanned::new(node, span)
}

fn substitute_one_binder(
    var: &Spanned<String>,
    body: &Spanned<Expr>,
    subst: &BTreeMap<String, Spanned<Expr>>,
    counter: &mut usize,
) -> (Spanned<String>, Box<Spanned<Expr>>) {
    let mut inner_subst = subst.clone();
    inner_subst.remove(&var.node);
    let avoid = free_vars_in_subst(&inner_subst);
    if var.node != "_" && avoid.contains(&var.node) {
        let fresh = fresh_alpha_name(&var.node, &avoid, counter);
        let mut rename = BTreeMap::new();
        rename.insert(
            var.node.clone(),
            Spanned::new(
                Expr::Path(PathExpr {
                    root: fresh.clone(),
                    segments: Vec::new(),
                }),
                var.span,
            ),
        );
        let renamed_body = substitute_expr(body, &rename, counter);
        (
            Spanned::new(fresh, var.span),
            Box::new(substitute_expr(&renamed_body, &inner_subst, counter)),
        )
    } else {
        (
            var.clone(),
            Box::new(substitute_expr(body, &inner_subst, counter)),
        )
    }
}

fn substitute_two_binders(
    v1: &Spanned<String>,
    v2: &Spanned<String>,
    body: &Spanned<Expr>,
    subst: &BTreeMap<String, Spanned<Expr>>,
    counter: &mut usize,
) -> (Spanned<String>, Spanned<String>, Box<Spanned<Expr>>) {
    let mut inner_subst = subst.clone();
    inner_subst.remove(&v1.node);
    inner_subst.remove(&v2.node);
    let avoid = free_vars_in_subst(&inner_subst);
    let mut rename = BTreeMap::new();
    let new_v1 = if v1.node != "_" && avoid.contains(&v1.node) {
        let fresh = fresh_alpha_name(&v1.node, &avoid, counter);
        rename.insert(
            v1.node.clone(),
            Spanned::new(
                Expr::Path(PathExpr {
                    root: fresh.clone(),
                    segments: Vec::new(),
                }),
                v1.span,
            ),
        );
        Spanned::new(fresh, v1.span)
    } else {
        v1.clone()
    };
    let new_v2 = if v2.node != "_" && avoid.contains(&v2.node) {
        let fresh = fresh_alpha_name(&v2.node, &avoid, counter);
        rename.insert(
            v2.node.clone(),
            Spanned::new(
                Expr::Path(PathExpr {
                    root: fresh.clone(),
                    segments: Vec::new(),
                }),
                v2.span,
            ),
        );
        Spanned::new(fresh, v2.span)
    } else {
        v2.clone()
    };
    let renamed = if rename.is_empty() {
        body.clone()
    } else {
        substitute_expr(body, &rename, counter)
    };
    (
        new_v1,
        new_v2,
        Box::new(substitute_expr(&renamed, &inner_subst, counter)),
    )
}

fn substitute_let_pattern(
    pattern: &LetPattern,
    cur_subst: &mut BTreeMap<String, Spanned<Expr>>,
    counter: &mut usize,
) -> LetPattern {
    match pattern {
        LetPattern::Wildcard => LetPattern::Wildcard,
        LetPattern::Ident(name) => {
            let mut next_subst = cur_subst.clone();
            next_subst.remove(&name.node);
            let avoid = free_vars_in_subst(&next_subst);
            if avoid.contains(&name.node) {
                let fresh = fresh_alpha_name(&name.node, &avoid, counter);
                *cur_subst = next_subst;
                cur_subst.insert(
                    name.node.clone(),
                    Spanned::new(
                        Expr::Path(PathExpr {
                            root: fresh.clone(),
                            segments: Vec::new(),
                        }),
                        name.span,
                    ),
                );
                LetPattern::Ident(Spanned::new(fresh, name.span))
            } else {
                *cur_subst = next_subst;
                LetPattern::Ident(name.clone())
            }
        }
        LetPattern::Keys { keys, defaults } => {
            let new_defaults = defaults
                .iter()
                .map(|(k, v)| (k.clone(), substitute_expr(v, cur_subst, counter)))
                .collect();
            for k in keys {
                cur_subst.remove(&k.node);
            }
            LetPattern::Keys {
                keys: keys.clone(),
                defaults: new_defaults,
            }
        }
        LetPattern::Vector { items, rest } => {
            let new_items = items
                .iter()
                .map(|p| substitute_let_pattern(p, cur_subst, counter))
                .collect();
            let new_rest = rest
                .as_deref()
                .map(|r| Box::new(substitute_let_pattern(r, cur_subst, counter)));
            LetPattern::Vector {
                items: new_items,
                rest: new_rest,
            }
        }
    }
}

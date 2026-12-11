// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! REPL snippet → ephemeral Lisp workflow wrapper (`DirectStdlibMode::Linked`).
//!
//! Turns interactive REPL inputs (standalone expressions, `(def name expr)`,
//! `(defn- helper [...] ...)`, or inline `(ns ...)` workflows) plus session
//! context (`:require`s, helpers, `:data`, `:vars`, locals, `:state`) into a
//! complete, valid Runtara Lisp `.rt` workflow that compiles and runs inside
//! the exact same WASM / `runtara-run` sandbox as production workflows.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::flow_projection::tail_pure_spanned;
use runtara_lisp::ast::{
    CtxParam, DataParam, DataType, Expr, LetBinding, LetPattern, LispWorkflow, PureOp, RequireKind,
    RequireSpec,
};
use runtara_lisp::node_ids::NodeIdMap;
use runtara_lisp::sexpr::{SExpr, parse_many_sexprs};
use runtara_lisp::span::{Diagnostic, Span, Spanned};
use runtara_lisp_analysis::dataflow::DataFlowKind;
use runtara_lisp_analysis::format::{format_spanned_expr_in_workflow, format_workflow_helper};
use runtara_lisp_analysis::parse_workflow;

use super::read::{StepExpr, on_wait_of};
use super::settings::read_settings;

/// Serializable `:require` entry carried by a REPL session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ReplRequire {
    pub namespace: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
}

impl ReplRequire {
    pub fn from_spec(spec: &RequireSpec) -> Self {
        Self {
            namespace: spec.namespace.clone(),
            alias: spec.alias.clone(),
        }
    }

    pub fn call_name(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.namespace)
    }
}

/// Complete REPL session state passed alongside each eval request.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ReplSessionContext {
    #[serde(default)]
    pub requires: Vec<ReplRequire>,
    #[serde(default)]
    pub helpers: Vec<String>,
    #[serde(default)]
    pub data: Value,
    #[serde(default)]
    pub variables: BTreeMap<String, Value>,
    #[serde(default)]
    pub locals: BTreeMap<String, Value>,
    #[serde(default)]
    pub state: BTreeMap<String, Value>,
    #[serde(default)]
    pub state_schema: BTreeMap<String, DataType>,
}

/// Classified REPL input kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplInputKind {
    /// Standalone expression `<expr>`.
    Expr,
    /// `(def name <expr>)` — binds `name` in session locals.
    Def { name: String },
    /// `(defn- name [params] body)` — pure helper added to session (no WASM execution needed).
    Helper { name: String, source: String },
    /// Full `(ns ...)` workflow executed directly.
    InlineWorkflow,
}

/// Complete synthesized ephemeral workflow ready for sandboxed validation,
/// compilation (`DirectStdlibMode::Linked`), and WASM execution.
#[derive(Debug, Clone)]
pub struct WrappedReplWorkflow {
    pub kind: ReplInputKind,
    /// Valid Runtara Lisp workflow source (empty only for `ReplInputKind::Helper`).
    pub lisp_source: String,
    /// JSON `data` payload passed to the compiled workflow.
    pub input_data: Value,
    /// Whether output is wrapped in `{:__value ... :__bind? ... :__state? ...}`.
    pub enveloped: bool,
    /// Whether the workflow accesses durable workflow state (`wf/get-state` / `wf/set-state`).
    pub uses_state: bool,
    /// Whether the workflow requires `:durable true`.
    pub durable: bool,
}

/// Unwrapped outcome of an ephemeral REPL WASM evaluation.
#[derive(Debug, Clone, PartialEq)]
pub struct ReplEvalOutcome {
    pub value: Value,
    pub binding: Option<(String, Value)>,
    pub state: Option<BTreeMap<String, Value>>,
}

const RESERVED_BIND_NAMES: &[&str] = &[
    "config",
    "run",
    "data",
    "variables",
    "repl-input",
    "repl-result",
    "repl-state",
];

/// Wrap a raw REPL input string and session context into an ephemeral workflow.
pub fn wrap_repl_input(
    raw: &str,
    ctx: &ReplSessionContext,
) -> Result<WrappedReplWorkflow, Diagnostic> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Diagnostic::error(
            "L005",
            "expected a REPL expression, found empty input",
            Span::new(0, 0, 1, 1),
        ));
    }

    let forms = parse_many_sexprs(trimmed)?;

    // 1. Full inline `(ns ...)` workflow.
    if let SExpr::List(first_items) = &forms[0].node
        && matches!(
            first_items.first().map(|s| &s.node),
            Some(SExpr::Symbol(s)) if s == "ns"
        )
    {
        let wf = parse_workflow(trimmed)?;
        let settings = read_settings(&wf)?;
        let uses_state = expr_uses_state(&wf.body.node) || !settings.state.is_empty();
        let durable = settings.durable.unwrap_or(true);
        return Ok(WrappedReplWorkflow {
            kind: ReplInputKind::InlineWorkflow,
            lisp_source: trimmed.to_string(),
            input_data: ctx.data.clone(),
            enveloped: false,
            uses_state,
            durable,
        });
    }

    // 2. Single `(defn- helper [params] body)` helper definition.
    if forms.len() == 1
        && let SExpr::List(items) = &forms[0].node
        && matches!(
            items.first().map(|s| &s.node),
            Some(SExpr::Symbol(s)) if s == "defn-"
        )
    {
        let name = match items.get(1).map(|s| &s.node) {
            Some(SExpr::Symbol(s)) if !s.is_empty() && !s.contains('/') && !s.contains('.') => {
                s.clone()
            }
            _ => {
                return Err(Diagnostic::error(
                    "L020",
                    "`defn-` expects `(defn- helper-name [params...] body)`",
                    forms[0].span,
                ));
            }
        };
        // Validate purity, non-recursion, and syntax using the real workflow parser.
        let mut helpers = ctx.helpers.clone();
        helpers.retain(|h| helper_name_of(h).as_deref() != Some(name.as_str()));
        helpers.push(trimmed.to_string());
        let check_src = build_synthetic_workflow_source(
            ctx,
            &helpers,
            "nil",
            None,
            false,
            false,
            &BTreeMap::new(),
        );
        let _ = parse_workflow(&check_src)?;
        return Ok(WrappedReplWorkflow {
            kind: ReplInputKind::Helper {
                name,
                source: trimmed.to_string(),
            },
            lisp_source: String::new(),
            input_data: Value::Null,
            enveloped: false,
            uses_state: false,
            durable: false,
        });
    }

    // 3. Single `(def name <expr>)` session local binding vs expression(s).
    let (kind, expr_src) = if forms.len() == 1
        && let SExpr::List(items) = &forms[0].node
        && matches!(
            items.first().map(|s| &s.node),
            Some(SExpr::Symbol(s)) if s == "def"
        ) {
        if items.len() != 3 {
            return Err(Diagnostic::error(
                "L020",
                "REPL `def` expects `(def name expr)`",
                forms[0].span,
            ));
        }
        let name = match &items[1].node {
            SExpr::Symbol(s) if is_valid_local_name(s) => s.clone(),
            _ => {
                return Err(Diagnostic::error(
                    "L020",
                    "REPL `def` binding name must be a plain identifier",
                    items[1].span,
                ));
            }
        };
        if RESERVED_BIND_NAMES.contains(&name.as_str()) {
            return Err(Diagnostic::error(
                "L020",
                format!("REPL binding name `{name}` is reserved"),
                items[1].span,
            ));
        }
        let val_span = items[2].span;
        let slice = trimmed
            .get(val_span.start..val_span.end)
            .ok_or_else(|| {
                Diagnostic::error(
                    "L005",
                    "failed to slice expression in `(def ...)`",
                    val_span,
                )
            })?
            .to_string();
        (ReplInputKind::Def { name }, slice)
    } else if forms.len() == 1 {
        (ReplInputKind::Expr, trimmed.to_string())
    } else {
        (ReplInputKind::Expr, format!("(do\n  {trimmed}\n)"))
    };

    let bind_name = match &kind {
        ReplInputKind::Def { name } => Some(name.as_str()),
        _ => None,
    };

    // Pass 1: parse with permissive baseline to inspect AST for state usage, durability, and set-state keys.
    let probe_src = build_synthetic_workflow_source(
        ctx,
        &ctx.helpers,
        &expr_src,
        bind_name,
        false,
        true,
        &ctx.state_schema,
    );
    let probed_wf = parse_workflow(&probe_src)?;
    let uses_state = expr_uses_state(&probed_wf.body.node);
    let needs_durable = uses_state || expr_needs_durable(&probed_wf.body.node);

    // Infer state schema entries for any existing session state keys + any `wf/set-state` keys
    // so `(wf/set-state {:count 1})` works smoothly in the REPL without manual schema setup.
    let mut state_schema = ctx.state_schema.clone();
    if uses_state {
        for (k, v) in &ctx.state {
            state_schema
                .entry(k.clone())
                .or_insert_with(|| infer_data_type_from_json(v));
        }
        let mut written_keys = BTreeMap::new();
        collect_set_state_keys(&probed_wf.body.node, ctx, &mut written_keys);
        for (k, inferred_ty) in written_keys {
            state_schema.entry(k).or_insert(inferred_ty);
        }
    }

    let final_src = build_synthetic_workflow_source(
        ctx,
        &ctx.helpers,
        &expr_src,
        bind_name,
        uses_state,
        needs_durable,
        &state_schema,
    );
    // Guarantee the synthesized workflow parses cleanly.
    let _ = parse_workflow(&final_src)?;

    let input_data = json!({
        "__data": ctx.data,
        "__locals": ctx.locals,
    });

    Ok(WrappedReplWorkflow {
        kind,
        lisp_source: final_src,
        input_data,
        enveloped: true,
        uses_state,
        durable: needs_durable,
    })
}

/// Unwrap raw JSON returned by a compiled ephemeral REPL workflow.
pub fn unwrap_repl_output(
    raw: Value,
    wrapped: &WrappedReplWorkflow,
    host_state: Option<BTreeMap<String, Value>>,
) -> Result<ReplEvalOutcome, String> {
    if !wrapped.enveloped {
        return Ok(ReplEvalOutcome {
            value: raw,
            binding: None,
            state: host_state,
        });
    }
    let Some(obj) = raw.as_object() else {
        return Err(format!(
            "REPL wrapper expected envelope object, got {}",
            raw
        ));
    };
    let value = obj.get("__value").cloned().unwrap_or(Value::Null);
    let binding = match &wrapped.kind {
        ReplInputKind::Def { name } => Some((name.clone(), value.clone())),
        _ => None,
    };
    let state = if let Some(Value::Object(map)) = obj.get("__state") {
        Some(map.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
    } else {
        host_state
    };
    Ok(ReplEvalOutcome {
        value,
        binding,
        state,
    })
}

/// Extract helper name from a `(defn- name ...)` source string, if valid.
pub fn helper_name_of(src: &str) -> Option<String> {
    let forms = parse_many_sexprs(src.trim()).ok()?;
    let SExpr::List(items) = &forms.first()?.node else {
        return None;
    };
    if !matches!(items.first().map(|s| &s.node), Some(SExpr::Symbol(s)) if s == "defn-") {
        return None;
    }
    match items.get(1).map(|s| &s.node) {
        Some(SExpr::Symbol(s)) => Some(s.clone()),
        _ => None,
    }
}

/// Check whether a parsed `LispWorkflow` uses `wf/wait-for-signal` or `wf/wait-for-instances`
/// (parking primitives that cannot complete inside an ephemeral REPL run).
pub fn find_ephemeral_disallowed_primitive(wf: &LispWorkflow) -> Option<&'static str> {
    find_disallowed_in_expr(&wf.body.node)
}

fn find_disallowed_in_expr(expr: &Expr) -> Option<&'static str> {
    match expr {
        Expr::Call(call) if matches!(super::step_of(call).kind, super::StepKind::WaitForSignal) => {
            Some("wf/wait-for-signal")
        }
        Expr::Call(call)
            if matches!(super::step_of(call).kind, super::StepKind::WaitForInstances) =>
        {
            Some("wf/wait-for-instances")
        }
        Expr::Vector(items) | Expr::Set(items) | Expr::Do(items) => {
            items.iter().find_map(|i| find_disallowed_in_expr(&i.node))
        }
        Expr::Map(entries) => entries
            .iter()
            .find_map(|(_, v)| find_disallowed_in_expr(&v.node)),
        Expr::KeywordLookup {
            target, default, ..
        } => find_disallowed_in_expr(&target.node).or_else(|| {
            default
                .as_deref()
                .and_then(|d| find_disallowed_in_expr(&d.node))
        }),
        Expr::PureCall { args, .. } => args.iter().find_map(|a| find_disallowed_in_expr(&a.node)),
        Expr::HelperCall { args, inlined, .. } => args
            .iter()
            .find_map(|a| find_disallowed_in_expr(&a.node))
            .or_else(|| find_disallowed_in_expr(&inlined.node)),
        Expr::Let { bindings, body } => bindings
            .iter()
            .find_map(|b| find_disallowed_in_expr(&b.value.node))
            .or_else(|| find_disallowed_in_expr(&body.node)),
        Expr::Parallel { branches } => branches
            .iter()
            .find_map(|b| find_disallowed_in_expr(&b.value.node)),
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => find_disallowed_in_expr(&cond.node)
            .or_else(|| find_disallowed_in_expr(&then_branch.node))
            .or_else(|| {
                else_branch
                    .as_deref()
                    .and_then(|e| find_disallowed_in_expr(&e.node))
            }),
        Expr::Case {
            scrutinee,
            arms,
            else_branch,
        } => find_disallowed_in_expr(&scrutinee.node)
            .or_else(|| {
                arms.iter()
                    .find_map(|(_, a)| find_disallowed_in_expr(&a.node))
            })
            .or_else(|| {
                else_branch
                    .as_deref()
                    .and_then(|e| find_disallowed_in_expr(&e.node))
            }),
        Expr::Cond { arms, else_branch } => arms
            .iter()
            .find_map(|(c, a)| {
                find_disallowed_in_expr(&c.node).or_else(|| find_disallowed_in_expr(&a.node))
            })
            .or_else(|| {
                else_branch
                    .as_deref()
                    .and_then(|e| find_disallowed_in_expr(&e.node))
            }),
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => find_disallowed_in_expr(&body.node)
            .or_else(|| {
                catch_arms.iter().find_map(|(c, a)| {
                    find_disallowed_in_expr(&c.node).or_else(|| find_disallowed_in_expr(&a.node))
                })
            })
            .or_else(|| {
                else_branch
                    .as_deref()
                    .and_then(|e| find_disallowed_in_expr(&e.node))
            }),
        Expr::Split(s) => find_disallowed_in_expr(&s.collection.node)
            .or_else(|| find_disallowed_in_expr(&s.body.node)),
        Expr::Loop(l) => l
            .bindings
            .iter()
            .find_map(|b| find_disallowed_in_expr(&b.value.node))
            .or_else(|| find_disallowed_in_expr(&l.body.node)),
        _ => None,
    }
}

fn build_synthetic_workflow_source(
    ctx: &ReplSessionContext,
    helpers: &[String],
    expr_src: &str,
    bind_name: Option<&str>,
    uses_state: bool,
    durable: bool,
    state_schema: &BTreeMap<String, DataType>,
) -> String {
    let mut requires = Vec::new();
    let mut seen_calls: HashSet<String> = HashSet::new();

    let mut wf_prefix = "wf".to_string();
    for (_, namespace, alias) in RequireKind::BUILTINS {
        if !ctx.requires.iter().any(|r| r.namespace == namespace) {
            requires.push(ReplRequire {
                namespace: namespace.to_string(),
                alias: Some(alias.to_string()),
            });
            seen_calls.insert(alias.to_string());
        }
    }
    // What the engine does itself is Runtara's namespace, not the language's:
    // a session that has not required it gets it under `wf`.
    if !ctx
        .requires
        .iter()
        .any(|r| r.namespace == super::CORE_NAMESPACE)
    {
        requires.push(ReplRequire {
            namespace: super::CORE_NAMESPACE.to_string(),
            alias: Some("wf".to_string()),
        });
        seen_calls.insert("wf".to_string());
    }
    for req in &ctx.requires {
        if req.namespace == "runtara.core" {
            wf_prefix = req.call_name().to_string();
        }
        if seen_calls.insert(req.call_name().to_string()) {
            requires.push(req.clone());
        }
    }

    let mut out = String::new();
    out.push_str("(ns repl.eval\n  (:require");
    for req in &requires {
        out.push_str("\n    [");
        out.push_str(&req.namespace);
        if let Some(alias) = &req.alias {
            out.push_str(" :as ");
            out.push_str(alias);
        }
        out.push(']');
    }
    out.push_str("))\n\n");

    // `(def config {...})`
    out.push_str("(def config\n  {:name \"repl.eval\"\n");
    out.push_str(&format!("   :durable {durable}"));

    if !ctx.variables.is_empty() {
        out.push_str("\n   :variables {");
        for (i, (k, v)) in ctx.variables.iter().enumerate() {
            if i > 0 {
                out.push('\n');
                out.push_str("               ");
            }
            let dt = infer_data_type_from_json(v);
            write_edn_map_key(&mut out, k);
            out.push_str(" {:type :");
            out.push_str(dt.as_str());
            out.push_str(" :value ");
            write_edn_json(&mut out, v);
            out.push('}');
        }
        out.push('}');
    }

    if uses_state && !state_schema.is_empty() {
        out.push_str("\n   :state {");
        for (i, (k, dt)) in state_schema.iter().enumerate() {
            if i > 0 {
                out.push('\n');
                out.push_str("           ");
            }
            write_edn_map_key(&mut out, k);
            out.push_str(" {:type :");
            out.push_str(dt.as_str());
            out.push('}');
        }
        out.push('}');
    }
    out.push_str("})\n\n");

    // Session pure helpers
    for helper in helpers {
        out.push_str(helper.trim());
        out.push_str("\n\n");
    }

    // Entrypoint `(defn run [repl-input {:keys [variables run]}] ...)`
    out.push_str("(defn run [repl-input {:keys [variables run]}]\n");
    out.push_str("  (let [data (:__data repl-input)");
    for k in ctx.locals.keys() {
        if is_valid_local_name(k) && !RESERVED_BIND_NAMES.contains(&k.as_str()) {
            out.push_str("\n        ");
            out.push_str(k);
            // Input arrives as JSON, so its keys are keywords.
            out.push_str(" (get (:__locals repl-input) :");
            out.push_str(k);
            out.push(')');
        }
    }
    out.push_str("]\n");
    out.push_str("    (let [repl-result ");
    out.push_str(expr_src);
    if uses_state {
        out.push_str(&format!("\n          repl-state ({wf_prefix}/get-state)"));
    }
    out.push_str("]\n");
    out.push_str("      {:__value repl-result");
    if let Some(name) = bind_name {
        out.push_str("\n       :__bind ");
        write_edn_str(&mut out, name);
    }
    if uses_state {
        out.push_str("\n       :__state repl-state");
    }
    out.push_str("})))\n");
    out
}

fn is_valid_local_name(s: &str) -> bool {
    let Some(first) = s.chars().next() else {
        return false;
    };
    if first.is_ascii_digit() || first == ':' || first == '#' {
        return false;
    }
    !s.contains('/') && !s.contains('.') && !s.chars().any(char::is_whitespace)
}

fn infer_data_type_from_json(v: &Value) -> DataType {
    match v {
        Value::Bool(_) => DataType::Boolean,
        Value::Number(n) if n.is_i64() || n.is_u64() => DataType::Integer,
        Value::Number(_) => DataType::Number,
        Value::Array(_) => DataType::Array,
        Value::Object(_) => DataType::Object,
        Value::String(_) | Value::Null => DataType::String,
    }
}

fn resolve_static_json<'a>(e: &Expr, ctx: &'a ReplSessionContext) -> Option<&'a Value> {
    match e {
        Expr::Path(path) => {
            let mut cur: &Value = if path.root == "data" {
                &ctx.data
            } else {
                ctx.locals
                    .get(&path.root)
                    .or_else(|| ctx.variables.get(&path.root))?
            };
            for seg in &path.segments {
                cur = cur.get(seg)?;
            }
            Some(cur)
        }
        Expr::KeywordLookup { target, key, .. } => {
            resolve_static_json(&target.node, ctx).and_then(|v| v.get(key))
        }
        Expr::HelperCall { inlined, .. } => resolve_static_json(&inlined.node, ctx),
        _ => None,
    }
}

fn infer_data_type_from_expr(e: &Expr, ctx: &ReplSessionContext) -> DataType {
    use runtara_lisp::ast::PureOp;
    match e {
        Expr::Bool(_) => DataType::Boolean,
        Expr::Int(_) => DataType::Integer,
        Expr::Float(_) => DataType::Number,
        Expr::Vector(_) | Expr::Set(_) => DataType::Array,
        Expr::Map(_) => DataType::Object,
        Expr::Path(_) | Expr::KeywordLookup { .. } => resolve_static_json(e, ctx)
            .map(infer_data_type_from_json)
            .unwrap_or(DataType::String),
        Expr::HelperCall { inlined, .. } => infer_data_type_from_expr(&inlined.node, ctx),
        Expr::PureCall { op, .. } => match op {
            PureOp::Add
            | PureOp::Sub
            | PureOp::Mul
            | PureOp::Div
            | PureOp::Quot
            | PureOp::Mod
            | PureOp::Rem
            | PureOp::Inc
            | PureOp::Dec
            | PureOp::Min
            | PureOp::Max
            | PureOp::Abs
            | PureOp::Count
            | PureOp::ParseLong
            | PureOp::ParseDouble
            | PureOp::IntCast
            | PureOp::DoubleCast
            | PureOp::Compare => DataType::Number,
            PureOp::Not
            | PureOp::Eq
            | PureOp::Ne
            | PureOp::Lt
            | PureOp::Lte
            | PureOp::Gt
            | PureOp::Gte
            | PureOp::StartsWith
            | PureOp::EndsWith
            | PureOp::Includes
            | PureOp::StrBlank
            | PureOp::Contains
            | PureOp::Empty
            | PureOp::Some
            | PureOp::NilPred
            | PureOp::ParseBoolean
            | PureOp::Boolean
            | PureOp::StringPred
            | PureOp::NumberPred
            | PureOp::BooleanPred
            | PureOp::MapPred
            | PureOp::VectorPred
            | PureOp::ZeroPred
            | PureOp::PosPred
            | PureOp::NegPred
            | PureOp::EvenPred
            | PureOp::OddPred => DataType::Boolean,
            PureOp::StrSplit
            | PureOp::Conj
            | PureOp::Concat
            | PureOp::Keys
            | PureOp::Vals
            | PureOp::Rest
            | PureOp::Take
            | PureOp::Drop
            | PureOp::Distinct
            | PureOp::Reverse
            | PureOp::Flatten => DataType::Array,
            PureOp::Assoc
            | PureOp::AssocIn
            | PureOp::Dissoc
            | PureOp::Merge
            | PureOp::SelectKeys => DataType::Object,
            _ => DataType::String,
        },
        _ => DataType::String,
    }
}

fn expr_uses_state(expr: &Expr) -> bool {
    match expr {
        Expr::Call(call)
            if matches!(
                super::step_of(call).kind,
                super::StepKind::GetState | super::StepKind::SetState
            ) =>
        {
            true
        }
        Expr::Vector(items) | Expr::Set(items) | Expr::Do(items) => {
            items.iter().any(|i| expr_uses_state(&i.node))
        }
        Expr::Map(entries) => entries.iter().any(|(_, v)| expr_uses_state(&v.node)),
        Expr::KeywordLookup {
            target, default, ..
        } => {
            expr_uses_state(&target.node)
                || default.as_deref().is_some_and(|d| expr_uses_state(&d.node))
        }
        Expr::PureCall { args, .. } => args.iter().any(|a| expr_uses_state(&a.node)),
        Expr::HelperCall { args, inlined, .. } => {
            args.iter().any(|a| expr_uses_state(&a.node)) || expr_uses_state(&inlined.node)
        }
        Expr::Let { bindings, body } => {
            bindings.iter().any(|b| expr_uses_state(&b.value.node)) || expr_uses_state(&body.node)
        }
        Expr::Parallel { branches } => branches.iter().any(|b| expr_uses_state(&b.value.node)),
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expr_uses_state(&cond.node)
                || expr_uses_state(&then_branch.node)
                || else_branch
                    .as_deref()
                    .is_some_and(|e| expr_uses_state(&e.node))
        }
        Expr::Case {
            scrutinee,
            arms,
            else_branch,
        } => {
            expr_uses_state(&scrutinee.node)
                || arms.iter().any(|(_, a)| expr_uses_state(&a.node))
                || else_branch
                    .as_deref()
                    .is_some_and(|e| expr_uses_state(&e.node))
        }
        Expr::Cond { arms, else_branch } => {
            arms.iter()
                .any(|(c, a)| expr_uses_state(&c.node) || expr_uses_state(&a.node))
                || else_branch
                    .as_deref()
                    .is_some_and(|e| expr_uses_state(&e.node))
        }
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            expr_uses_state(&body.node)
                || catch_arms
                    .iter()
                    .any(|(c, a)| expr_uses_state(&c.node) || expr_uses_state(&a.node))
                || else_branch
                    .as_deref()
                    .is_some_and(|e| expr_uses_state(&e.node))
        }
        Expr::Split(s) => expr_uses_state(&s.collection.node) || expr_uses_state(&s.body.node),
        Expr::Loop(l) => {
            l.bindings.iter().any(|b| expr_uses_state(&b.value.node))
                || expr_uses_state(&l.body.node)
        }
        Expr::Call(call) if matches!(super::step_of(call).kind, super::StepKind::WaitForSignal) => {
            on_wait_of(call).is_some_and(|(_, body)| expr_uses_state(&body.node))
        }
        _ => false,
    }
}

fn expr_needs_durable(expr: &Expr) -> bool {
    match expr {
        Expr::Call(call)
            if matches!(
                super::step_of(call).kind,
                super::StepKind::GetState
                    | super::StepKind::SetState
                    | super::StepKind::Delay
                    | super::StepKind::WaitForSignal
                    | super::StepKind::WaitForInstances
            ) =>
        {
            true
        }
        Expr::Vector(items) | Expr::Set(items) | Expr::Do(items) => {
            items.iter().any(|i| expr_needs_durable(&i.node))
        }
        Expr::Map(entries) => entries.iter().any(|(_, v)| expr_needs_durable(&v.node)),
        Expr::HelperCall { args, inlined, .. } => {
            args.iter().any(|a| expr_needs_durable(&a.node)) || expr_needs_durable(&inlined.node)
        }
        Expr::Let { bindings, body } => {
            bindings.iter().any(|b| expr_needs_durable(&b.value.node))
                || expr_needs_durable(&body.node)
        }
        Expr::Parallel { branches } => branches.iter().any(|b| expr_needs_durable(&b.value.node)),
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expr_needs_durable(&cond.node)
                || expr_needs_durable(&then_branch.node)
                || else_branch
                    .as_deref()
                    .is_some_and(|e| expr_needs_durable(&e.node))
        }
        Expr::Case {
            scrutinee,
            arms,
            else_branch,
        } => {
            expr_needs_durable(&scrutinee.node)
                || arms.iter().any(|(_, a)| expr_needs_durable(&a.node))
                || else_branch
                    .as_deref()
                    .is_some_and(|e| expr_needs_durable(&e.node))
        }
        Expr::Cond { arms, else_branch } => {
            arms.iter()
                .any(|(c, a)| expr_needs_durable(&c.node) || expr_needs_durable(&a.node))
                || else_branch
                    .as_deref()
                    .is_some_and(|e| expr_needs_durable(&e.node))
        }
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            expr_needs_durable(&body.node)
                || catch_arms
                    .iter()
                    .any(|(c, a)| expr_needs_durable(&c.node) || expr_needs_durable(&a.node))
                || else_branch
                    .as_deref()
                    .is_some_and(|e| expr_needs_durable(&e.node))
        }
        Expr::Split(s) => expr_needs_durable(&s.body.node),
        Expr::Loop(l) => expr_needs_durable(&l.body.node),
        _ => false,
    }
}

fn collect_set_state_keys(
    expr: &Expr,
    ctx: &ReplSessionContext,
    out: &mut BTreeMap<String, DataType>,
) {
    match expr {
        Expr::Call(call) if matches!(super::step_of(call).kind, super::StepKind::SetState) => {
            let values = call.args.first().and_then(|values| values.node.as_map());
            for (k, v) in values.unwrap_or_default() {
                out.entry(k.to_string())
                    .or_insert_with(|| infer_data_type_from_expr(&v.node, ctx));
            }
        }
        Expr::Vector(items) | Expr::Set(items) | Expr::Do(items) => {
            for i in items {
                collect_set_state_keys(&i.node, ctx, out);
            }
        }
        Expr::Map(entries) => {
            for (_, v) in entries {
                collect_set_state_keys(&v.node, ctx, out);
            }
        }
        Expr::HelperCall { args, inlined, .. } => {
            for a in args {
                collect_set_state_keys(&a.node, ctx, out);
            }
            collect_set_state_keys(&inlined.node, ctx, out);
        }
        Expr::Let { bindings, body } => {
            for b in bindings {
                collect_set_state_keys(&b.value.node, ctx, out);
            }
            collect_set_state_keys(&body.node, ctx, out);
        }
        Expr::Parallel { branches } => {
            for b in branches {
                collect_set_state_keys(&b.value.node, ctx, out);
            }
        }
        Expr::If {
            then_branch,
            else_branch,
            ..
        } => {
            collect_set_state_keys(&then_branch.node, ctx, out);
            if let Some(el) = else_branch {
                collect_set_state_keys(&el.node, ctx, out);
            }
        }
        Expr::Case {
            arms, else_branch, ..
        } => {
            for (_, a) in arms {
                collect_set_state_keys(&a.node, ctx, out);
            }
            if let Some(el) = else_branch {
                collect_set_state_keys(&el.node, ctx, out);
            }
        }
        Expr::Cond { arms, else_branch } => {
            for (_, a) in arms {
                collect_set_state_keys(&a.node, ctx, out);
            }
            if let Some(el) = else_branch {
                collect_set_state_keys(&el.node, ctx, out);
            }
        }
        Expr::Try {
            body,
            catch_arms,
            else_branch,
            ..
        } => {
            collect_set_state_keys(&body.node, ctx, out);
            for (_, a) in catch_arms {
                collect_set_state_keys(&a.node, ctx, out);
            }
            if let Some(el) = else_branch {
                collect_set_state_keys(&el.node, ctx, out);
            }
        }
        Expr::Split(s) => collect_set_state_keys(&s.body.node, ctx, out),
        Expr::Loop(l) => collect_set_state_keys(&l.body.node, ctx, out),
        _ => {}
    }
}

fn write_edn_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_edn_map_key(out: &mut String, k: &str) {
    if is_valid_local_name(k) {
        out.push(':');
        out.push_str(k);
    } else {
        write_edn_str(out, k);
    }
}

fn write_edn_json(out: &mut String, v: &Value) {
    match v {
        Value::Null => out.push_str("nil"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => write_edn_str(out, s),
        Value::Array(arr) => {
            out.push('[');
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                write_edn_json(out, item);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let sorted: BTreeMap<&String, &Value> = map.iter().collect();
            out.push('{');
            for (i, (k, val)) in sorted.into_iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                write_edn_str(out, k);
                out.push(' ');
                write_edn_json(out, val);
            }
            out.push('}');
        }
    }
}

/// Convert a session's `BTreeMap<String, Value>` state into JSON bytes suitable for
/// seeding an ephemeral `RunStateHost`.
pub fn encode_initial_state(state: &BTreeMap<String, Value>) -> Option<Vec<u8>> {
    if state.is_empty() {
        return None;
    }
    let map: Map<String, Value> = state.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    serde_json::to_vec(&Value::Object(map)).ok()
}

/// Convert `ReplRequire` entries into `RequireSpec`s (e.g. for CLI `:doc` resolution).
pub fn repl_requires_to_specs(reqs: &[ReplRequire]) -> Vec<RequireSpec> {
    reqs.iter()
        .map(|r| {
            let kind = RequireKind::for_namespace(&r.namespace);
            RequireSpec {
                namespace: r.namespace.clone(),
                alias: r.alias.clone(),
                kind,
                span: Span::default(),
            }
        })
        .collect()
}

/// One lexical binding visible at a target workflow node for REPL pre-seeding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ReplScopeBinding {
    pub name: String,
    pub producer_node_id: String,
    pub kind: DataFlowKind,
}

/// Context extracted from a workflow AST at `node_id` for `"Test step in REPL ▶"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ReplStepContext {
    pub requires: Vec<ReplRequire>,
    pub helpers: Vec<String>,
    pub expression: String,
    pub in_scope_bindings: Vec<ReplScopeBinding>,
    pub state_schema: BTreeMap<String, DataType>,
    pub variables: BTreeMap<String, Value>,
}

/// Build a [`ReplStepContext`] at `node_id` using the workflow's `:require`s, helpers,
/// state schema, variables, and exact lexical scope at `node_id`.
pub fn build_repl_step_context(
    wf: &LispWorkflow,
    node_id: &str,
) -> Result<ReplStepContext, String> {
    if node_id.starts_with("merge:") {
        return Err(format!(
            "node `{node_id}` is a synthetic merge node and cannot be evaluated directly"
        ));
    }

    let ids = NodeIdMap::build(wf);
    let mut initial_scope: BTreeMap<String, ReplScopeBinding> = BTreeMap::new();

    match &wf.run_params.data {
        DataParam::Wildcard => {}
        DataParam::Ident(name) => {
            if name != "_" {
                initial_scope.insert(
                    name.clone(),
                    ReplScopeBinding {
                        name: name.clone(),
                        producer_node_id: "start".to_string(),
                        kind: DataFlowKind::WorkflowInput,
                    },
                );
            }
        }
        DataParam::Destructured { keys, .. } => {
            for k in keys {
                initial_scope.insert(
                    k.clone(),
                    ReplScopeBinding {
                        name: k.clone(),
                        producer_node_id: "start".to_string(),
                        kind: DataFlowKind::WorkflowInput,
                    },
                );
            }
        }
    }
    if let Some(ctx_param) = &wf.run_params.ctx {
        match ctx_param {
            CtxParam::Ident(name) => {
                if name != "_" {
                    initial_scope.insert(
                        name.clone(),
                        ReplScopeBinding {
                            name: name.clone(),
                            producer_node_id: "start".to_string(),
                            kind: DataFlowKind::WorkflowInput,
                        },
                    );
                }
            }
            CtxParam::Destructured(keys) => {
                for k in keys {
                    initial_scope.insert(
                        k.clone(),
                        ReplScopeBinding {
                            name: k.clone(),
                            producer_node_id: "start".to_string(),
                            kind: DataFlowKind::WorkflowInput,
                        },
                    );
                }
            }
        }
    }

    let (expression, scope_map) = if node_id == "start" {
        let expr_str = match &wf.run_params.data {
            DataParam::Ident(name) => name.clone(),
            _ => "data".to_string(),
        };
        (expr_str, initial_scope)
    } else if node_id == "finish" {
        let expr_str = tail_pure_spanned(&wf.body, |e| !e.has_flow_nodes())
            .map(|e| format_spanned_expr_in_workflow(wf, e))
            .unwrap_or_else(|| "nil".to_string());
        let tail_sc = tail_scope_in_expr(&wf.body.node, &ids, &initial_scope);
        (expr_str, tail_sc)
    } else {
        find_step_context_in_expr(wf, &ids, &wf.body, node_id, &initial_scope)
            .ok_or_else(|| format!("target node `{node_id}` not found in workflow AST"))?
    };

    let requires = wf.requires.iter().map(ReplRequire::from_spec).collect();
    let helpers = wf
        .helpers
        .iter()
        .map(|h| format_workflow_helper(wf, h))
        .collect();
    let settings = read_settings(wf).unwrap_or_default();
    let state_schema = settings
        .state
        .iter()
        .map(|(k, f)| (k.clone(), f.field_type))
        .collect();
    let variables = wf
        .variables
        .iter()
        .map(|(k, v)| (k.clone(), v.value.clone()))
        .collect();

    Ok(ReplStepContext {
        requires,
        helpers,
        expression,
        in_scope_bindings: scope_map.into_values().collect(),
        state_schema,
        variables,
    })
}

fn terminal_node_id_for_expr(expr: &Expr, ids: &NodeIdMap) -> Option<String> {
    if let Some(id) = ids.expr_node_ids.get(&(expr as *const Expr)) {
        return Some(id.clone());
    }
    match expr {
        Expr::Let { bindings, body } => terminal_node_id_for_expr(&body.node, ids).or_else(|| {
            bindings.iter().rev().find_map(|b| {
                if b.value.node.is_effectful() {
                    terminal_node_id_for_expr(&b.value.node, ids)
                } else {
                    ids.let_binding_ids.get(&(b as *const LetBinding)).cloned()
                }
            })
        }),
        Expr::Do(exprs) => exprs
            .iter()
            .rev()
            .find_map(|e| terminal_node_id_for_expr(&e.node, ids)),
        _ => None,
    }
}

fn register_effectful_binding(
    b: &LetBinding,
    ids: &NodeIdMap,
    scope: &mut BTreeMap<String, ReplScopeBinding>,
) {
    let Some(prod_id) = terminal_node_id_for_expr(&b.value.node, ids) else {
        return;
    };
    if let (LetPattern::Keys { keys, .. }, Expr::Parallel { branches }) =
        (&b.pattern, &b.value.node)
    {
        for k in keys {
            let target_id = branches
                .iter()
                .find(|br| br.name.node == k.node)
                .and_then(|br| terminal_node_id_for_expr(&br.value.node, ids))
                .unwrap_or_else(|| prod_id.clone());
            scope.insert(
                k.node.clone(),
                ReplScopeBinding {
                    name: k.node.clone(),
                    producer_node_id: target_id,
                    kind: DataFlowKind::Binding,
                },
            );
        }
    } else {
        for name in b.pattern.bound_names() {
            scope.insert(
                name.to_string(),
                ReplScopeBinding {
                    name: name.to_string(),
                    producer_node_id: prod_id.clone(),
                    kind: DataFlowKind::Binding,
                },
            );
        }
    }
}

fn tail_scope_in_expr(
    expr: &Expr,
    ids: &NodeIdMap,
    scope: &BTreeMap<String, ReplScopeBinding>,
) -> BTreeMap<String, ReplScopeBinding> {
    match expr {
        Expr::Let { bindings, body } => {
            let mut child_scope = scope.clone();
            for b in bindings {
                if b.value.node.is_effectful() {
                    register_effectful_binding(b, ids, &mut child_scope);
                } else {
                    let b_id = ids
                        .let_binding_ids
                        .get(&(b as *const LetBinding))
                        .cloned()
                        .unwrap_or_else(|| "bind".to_string());
                    for name in b.pattern.bound_names() {
                        child_scope.insert(
                            name.to_string(),
                            ReplScopeBinding {
                                name: name.to_string(),
                                producer_node_id: b_id.clone(),
                                kind: DataFlowKind::Binding,
                            },
                        );
                    }
                }
            }
            tail_scope_in_expr(&body.node, ids, &child_scope)
        }
        Expr::Do(exprs) => exprs
            .last()
            .map(|last| tail_scope_in_expr(&last.node, ids, scope))
            .unwrap_or_else(|| scope.clone()),
        _ => scope.clone(),
    }
}

fn find_step_context_in_expr(
    wf: &LispWorkflow,
    ids: &NodeIdMap,
    spanned: &Spanned<Expr>,
    target_id: &str,
    scope: &BTreeMap<String, ReplScopeBinding>,
) -> Option<(String, BTreeMap<String, ReplScopeBinding>)> {
    let expr = &spanned.node;
    match expr {
        Expr::Let { bindings, body } => {
            let mut child_scope = scope.clone();
            for b in bindings {
                if let Some(b_id) = ids.let_binding_ids.get(&(b as *const LetBinding)) {
                    if b_id == target_id {
                        return Some((format_spanned_expr_in_workflow(wf, &b.value), child_scope));
                    }
                    for name in b.pattern.bound_names() {
                        child_scope.insert(
                            name.to_string(),
                            ReplScopeBinding {
                                name: name.to_string(),
                                producer_node_id: b_id.clone(),
                                kind: DataFlowKind::Binding,
                            },
                        );
                    }
                } else {
                    if let Some(found) =
                        find_step_context_in_expr(wf, ids, &b.value, target_id, &child_scope)
                    {
                        return Some(found);
                    }
                    register_effectful_binding(b, ids, &mut child_scope);
                }
            }
            find_step_context_in_expr(wf, ids, body, target_id, &child_scope)
        }
        Expr::Do(exprs) => exprs
            .iter()
            .find_map(|e| find_step_context_in_expr(wf, ids, e, target_id, scope)),
        Expr::Parallel { branches } => {
            if ids
                .expr_node_ids
                .get(&(expr as *const Expr))
                .map(String::as_str)
                == Some(target_id)
            {
                return Some((format_spanned_expr_in_workflow(wf, spanned), scope.clone()));
            }
            branches
                .iter()
                .find_map(|br| find_step_context_in_expr(wf, ids, &br.value, target_id, scope))
        }
        Expr::If {
            then_branch,
            else_branch,
            ..
        } => {
            if ids
                .expr_node_ids
                .get(&(expr as *const Expr))
                .map(String::as_str)
                == Some(target_id)
            {
                return Some((format_spanned_expr_in_workflow(wf, spanned), scope.clone()));
            }
            find_step_context_in_expr(wf, ids, then_branch, target_id, scope).or_else(|| {
                else_branch
                    .as_deref()
                    .and_then(|el| find_step_context_in_expr(wf, ids, el, target_id, scope))
            })
        }
        Expr::Case {
            arms, else_branch, ..
        } => {
            if ids
                .expr_node_ids
                .get(&(expr as *const Expr))
                .map(String::as_str)
                == Some(target_id)
            {
                return Some((format_spanned_expr_in_workflow(wf, spanned), scope.clone()));
            }
            arms.iter()
                .find_map(|(_, a)| find_step_context_in_expr(wf, ids, a, target_id, scope))
                .or_else(|| {
                    else_branch
                        .as_deref()
                        .and_then(|el| find_step_context_in_expr(wf, ids, el, target_id, scope))
                })
        }
        Expr::Cond { arms, else_branch } => {
            if ids
                .expr_node_ids
                .get(&(expr as *const Expr))
                .map(String::as_str)
                == Some(target_id)
            {
                return Some((format_spanned_expr_in_workflow(wf, spanned), scope.clone()));
            }
            arms.iter()
                .find_map(|(_, a)| find_step_context_in_expr(wf, ids, a, target_id, scope))
                .or_else(|| {
                    else_branch
                        .as_deref()
                        .and_then(|el| find_step_context_in_expr(wf, ids, el, target_id, scope))
                })
        }
        Expr::Try {
            body,
            error_var,
            catch_arms,
            else_branch,
        } => {
            let try_id = ids
                .expr_node_ids
                .get(&(expr as *const Expr))
                .cloned()
                .unwrap_or_else(|| "try".to_string());
            if try_id == target_id {
                return Some((format_spanned_expr_in_workflow(wf, spanned), scope.clone()));
            }
            if let Some(found) = find_step_context_in_expr(wf, ids, body, target_id, scope) {
                return Some(found);
            }
            let mut catch_scope = scope.clone();
            if error_var.node != "_" {
                catch_scope.insert(
                    error_var.node.clone(),
                    ReplScopeBinding {
                        name: error_var.node.clone(),
                        producer_node_id: try_id,
                        kind: DataFlowKind::ScopeVar,
                    },
                );
            }
            catch_arms
                .iter()
                .find_map(|(_, h)| find_step_context_in_expr(wf, ids, h, target_id, &catch_scope))
                .or_else(|| {
                    else_branch.as_deref().and_then(|el| {
                        find_step_context_in_expr(wf, ids, el, target_id, &catch_scope)
                    })
                })
        }
        step if step.is_effect_step()
            || matches!(
                step,
                Expr::PureCall {
                    op: PureOp::Fail,
                    ..
                }
            ) =>
        {
            let step_id = ids
                .expr_node_ids
                .get(&(expr as *const Expr))
                .cloned()
                .unwrap_or_default();
            if step_id == target_id {
                return Some((format_spanned_expr_in_workflow(wf, spanned), scope.clone()));
            }
            match step {
                Expr::Split(s) => {
                    if let Some(found) =
                        find_step_context_in_expr(wf, ids, &s.collection, target_id, scope)
                    {
                        return Some(found);
                    }
                    let mut body_scope = scope.clone();
                    if s.item_var.node != "_" {
                        body_scope.insert(
                            s.item_var.node.clone(),
                            ReplScopeBinding {
                                name: s.item_var.node.clone(),
                                producer_node_id: step_id.clone(),
                                kind: DataFlowKind::ScopeVar,
                            },
                        );
                    }
                    if let Some(idx) = &s.index_var
                        && idx.node != "_"
                    {
                        body_scope.insert(
                            idx.node.clone(),
                            ReplScopeBinding {
                                name: idx.node.clone(),
                                producer_node_id: step_id,
                                kind: DataFlowKind::ScopeVar,
                            },
                        );
                    }
                    find_step_context_in_expr(wf, ids, &s.body, target_id, &body_scope)
                }
                Expr::Loop(l) => {
                    for b in &l.bindings {
                        if let Some(found) =
                            find_step_context_in_expr(wf, ids, &b.value, target_id, scope)
                        {
                            return Some(found);
                        }
                    }
                    let mut loop_scope = scope.clone();
                    for b in &l.bindings {
                        for name in b.pattern.bound_names() {
                            if name != "_" {
                                loop_scope.insert(
                                    name.to_string(),
                                    ReplScopeBinding {
                                        name: name.to_string(),
                                        producer_node_id: step_id.clone(),
                                        kind: DataFlowKind::ScopeVar,
                                    },
                                );
                            }
                        }
                    }
                    find_step_context_in_expr(wf, ids, &l.body, target_id, &loop_scope)
                }
                Expr::Call(call) => {
                    if let Some(found) = call
                        .args
                        .iter()
                        .find_map(|a| find_step_context_in_expr(wf, ids, a, target_id, scope))
                    {
                        return Some(found);
                    }
                    if matches!(super::step_of(call).kind, super::StepKind::WaitForSignal)
                        && let Some((signal_var, body)) = on_wait_of(call)
                    {
                        let mut ow_scope = scope.clone();
                        if signal_var.node != "_" {
                            ow_scope.insert(
                                signal_var.node.clone(),
                                ReplScopeBinding {
                                    name: signal_var.node.clone(),
                                    producer_node_id: step_id,
                                    kind: DataFlowKind::ScopeVar,
                                },
                            );
                        }
                        return find_step_context_in_expr(wf, ids, body, target_id, &ow_scope);
                    }
                    call.options
                        .iter()
                        .find_map(|(_, v)| find_step_context_in_expr(wf, ids, v, target_id, scope))
                }
                Expr::PureCall { args, .. } => args
                    .iter()
                    .find_map(|a| find_step_context_in_expr(wf, ids, a, target_id, scope)),
                _ => None,
            }
        }
        Expr::Vector(items) | Expr::Set(items) | Expr::Recur(items) => items
            .iter()
            .find_map(|item| find_step_context_in_expr(wf, ids, item, target_id, scope)),
        Expr::Map(entries) => entries
            .iter()
            .find_map(|(_, val)| find_step_context_in_expr(wf, ids, val, target_id, scope)),
        Expr::KeywordLookup {
            target, default, ..
        } => find_step_context_in_expr(wf, ids, target, target_id, scope).or_else(|| {
            default
                .as_deref()
                .and_then(|d| find_step_context_in_expr(wf, ids, d, target_id, scope))
        }),
        Expr::PureCall { args, .. } | Expr::HelperCall { args, .. } => args
            .iter()
            .find_map(|a| find_step_context_in_expr(wf, ids, a, target_id, scope)),
        Expr::Coll {
            params,
            body,
            collection,
            init,
            ..
        } => {
            if let Some(split_id) = ids.expr_node_ids.get(&(expr as *const Expr)) {
                if split_id == target_id {
                    return Some((format_spanned_expr_in_workflow(wf, spanned), scope.clone()));
                }
                if let Some(found) = init
                    .as_deref()
                    .and_then(|i| find_step_context_in_expr(wf, ids, i, target_id, scope))
                    .or_else(|| find_step_context_in_expr(wf, ids, collection, target_id, scope))
                {
                    return Some(found);
                }
                let mut body_scope = scope.clone();
                for p in params.iter().filter(|p| p.node != "_") {
                    body_scope.insert(
                        p.node.clone(),
                        ReplScopeBinding {
                            name: p.node.clone(),
                            producer_node_id: split_id.clone(),
                            kind: DataFlowKind::ScopeVar,
                        },
                    );
                }
                return find_step_context_in_expr(wf, ids, body, target_id, &body_scope);
            }
            init.as_deref()
                .and_then(|i| find_step_context_in_expr(wf, ids, i, target_id, scope))
                .or_else(|| find_step_context_in_expr(wf, ids, collection, target_id, scope))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_lisp_analysis::validate_workflow;

    #[test]
    fn wraps_plain_expr_with_data_variables_and_locals() {
        let mut ctx = ReplSessionContext {
            data: json!({"x": 10}),
            ..Default::default()
        };
        ctx.variables.insert("env".to_string(), json!("prod"));
        ctx.locals.insert("base".to_string(), json!(5));

        let wrapped = wrap_repl_input("(+ base (:x data))", &ctx).unwrap();
        assert_eq!(wrapped.kind, ReplInputKind::Expr);
        assert!(wrapped.enveloped);
        assert!(!wrapped.uses_state);
        assert!(!wrapped.durable);
        assert_eq!(wrapped.input_data["__data"]["x"], json!(10));
        assert_eq!(wrapped.input_data["__locals"]["base"], json!(5));

        let wf = parse_workflow(&wrapped.lisp_source).unwrap();
        let diags = validate_workflow(&wf, None);
        assert!(diags.is_empty(), "{diags:?}");
    }

    #[test]
    fn wraps_def_binding_and_unwraps_envelope() {
        let ctx = ReplSessionContext::default();
        let wrapped = wrap_repl_input("(def total (* 6 7))", &ctx).unwrap();
        assert_eq!(
            wrapped.kind,
            ReplInputKind::Def {
                name: "total".to_string()
            }
        );
        let outcome =
            unwrap_repl_output(json!({"__value": 42, "__bind": "total"}), &wrapped, None).unwrap();
        assert_eq!(outcome.value, json!(42));
        assert_eq!(outcome.binding, Some(("total".to_string(), json!(42))));
    }

    #[test]
    fn rejects_reserved_def_names_and_impure_helpers() {
        let ctx = ReplSessionContext::default();
        assert!(wrap_repl_input("(def data 1)", &ctx).is_err());
        assert!(wrap_repl_input("(def run 1)", &ctx).is_err());
        assert!(wrap_repl_input("(defn- bad [x] (wf/delay x))", &ctx).is_err());

        let ok = wrap_repl_input("(defn- twice [x] (* x 2))", &ctx).unwrap();
        assert!(matches!(ok.kind, ReplInputKind::Helper { name, .. } if name == "twice"));
    }

    #[test]
    fn wraps_stateful_expr_as_durable_with_inferred_state_schema() {
        let mut ctx = ReplSessionContext::default();
        ctx.state.insert("prev".to_string(), json!("hello"));

        let wrapped = wrap_repl_input("(wf/set-state {:count 1})", &ctx).unwrap();
        assert!(wrapped.uses_state);
        assert!(wrapped.durable);

        let wf = parse_workflow(&wrapped.lisp_source).unwrap();
        let settings = read_settings(&wf).unwrap();
        assert_eq!(settings.durable, Some(true));
        assert!(settings.state.contains_key("prev"));
        assert!(settings.state.contains_key("count"));
        let diags = validate_workflow(&wf, None);
        assert!(diags.is_empty(), "{diags:?}");
    }

    #[test]
    fn wraps_top_level_agent_call_passing_l032() {
        let mut ctx = ReplSessionContext::default();
        ctx.requires.push(ReplRequire {
            namespace: "common.utils".to_string(),
            alias: Some("utils".to_string()),
        });

        let wrapped = wrap_repl_input("(utils/uuid)", &ctx).unwrap();
        let wf = parse_workflow(&wrapped.lisp_source).unwrap();
        let diags = validate_workflow(&wf, None);
        assert!(diags.is_empty(), "{diags:?}");
    }

    #[test]
    fn detects_inline_workflow_and_disallowed_parking_primitives() {
        let ctx = ReplSessionContext {
            data: json!({"v": 3}),
            ..Default::default()
        };
        let src = r#"(ns demo.inline
  (:require [runtara.core :as wf]))
(defn run [{:keys [v]}] (* v 10))"#;
        let wrapped = wrap_repl_input(src, &ctx).unwrap();
        assert_eq!(wrapped.kind, ReplInputKind::InlineWorkflow);
        assert!(!wrapped.enveloped);
        assert_eq!(wrapped.input_data, json!({"v": 3}));

        let wait_wf = parse_workflow(
            &wrap_repl_input("(wf/wait-for-signal {})", &ctx)
                .unwrap()
                .lisp_source,
        )
        .unwrap();
        assert_eq!(
            find_ephemeral_disallowed_primitive(&wait_wf),
            Some("wf/wait-for-signal")
        );
    }

    #[test]
    fn step_context_reaches_step_inside_assoc_and_preserves_macro_surface() {
        let src = r#"(ns demo.nested-repl
  (:require [runtara.core :as wf]
            [conversation :as conv]))
(defn- priority? [d] (> (:total d) 200))
(defn run [data]
  (let [docs (:docs data)
        standard (remove priority? docs)
        idx (zipmap (mapv :id standard) standard)
        notices (mapv (fn [f]
                        (try
                          (fn [] (assoc (conv/reply {:text (:msg f)} {:id "erp-alert"})
                                        :notified true))
                          (fn [err] {:notified false})))
                      standard)]
    {:idx idx :notices notices}))"#;
        let wf = parse_workflow(src).unwrap();
        let ctx = build_repl_step_context(&wf, "erp-alert").expect("erp-alert step context");
        assert!(ctx.expression.contains("conv/reply"), "{}", ctx.expression);
        assert!(ctx.in_scope_bindings.iter().any(|b| b.name == "f"));
        assert!(ctx.in_scope_bindings.iter().any(|b| b.name == "standard"));

        let idx_ctx = build_repl_step_context(&wf, "idx").expect("idx step context");
        assert_eq!(idx_ctx.expression, "(zipmap (mapv :id standard) standard)");
        let std_ctx = build_repl_step_context(&wf, "standard").expect("standard step context");
        assert_eq!(std_ctx.expression, "(remove priority? docs)");
    }
}

// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Canonical, deterministic pretty-printer for the Runtara Lisp AST.
//!
//! Guarantees round-trip idempotency:
//! `parse_workflow(&format_workflow(&wf))` produces a structurally equal AST
//! and `format_workflow` produces identical bytes on repeated formatting.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde_json::Value;

use runtara_lisp::ast::*;
use runtara_lisp::span::{Span, Spanned};

struct FormatCtx<'a> {
    str_prefix: &'a str,
    math_prefix: &'a str,
    time_prefix: &'a str,
    requires: &'a [RequireSpec],
    /// Notes to print above their constructs; `None` prints none.
    notes: Option<&'a BTreeMap<usize, String>>,
    /// Keys whose note has been printed (a key can be the start of more than one record).
    emitted: RefCell<BTreeSet<usize>>,
    recorder: Option<RefCell<Recorder>>,
    /// Sugar forms as written; `None` prints every form canonically.
    surface: Option<&'a SurfaceForms>,
    /// Active `(original, sanitized)` renames for synthetic `__`-prefixed locals emitted when
    /// formatting expanded sugar forms so formatted output is always valid reparsable source.
    renames: RefCell<Vec<(String, String)>>,
    /// Identifier names already present in the workflow (plus freshly minted `_s_*` renames),
    /// ensuring `__` -> `_s_` sanitization never collides with user identifiers.
    used_names: RefCell<HashSet<String>>,
}

/// What a formatted range is: the identity the splicer matches old and new renders by, and the
/// key its note is stored under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecKind {
    Ns,
    Config(Span),
    Helper(Span),
    Run(Span),
    Expr(Span),
    /// A `let` binding; `key` is [`LetBinding::note_key`].
    Binding {
        key: usize,
        span: Span,
    },
    /// An entry of a map literal.
    Entry {
        key: Span,
        value: Span,
    },
    /// A `case` clause.
    CaseArm {
        lit: Span,
        value: Span,
    },
}

impl RecKind {
    /// The key of this construct's note in [`LispWorkflow::notes`].
    pub fn note_key(&self) -> Option<usize> {
        let key = match self {
            RecKind::Ns => return None,
            RecKind::Config(s) | RecKind::Helper(s) | RecKind::Run(s) | RecKind::Expr(s) => s.start,
            RecKind::Binding { key, .. } => *key,
            RecKind::Entry { key, .. } => key.start,
            RecKind::CaseArm { lit, .. } => lit.start,
        };
        (key != 0).then_some(key)
    }

    /// The source span of this construct (for inline trailing-comment resolution).
    pub fn source_span(&self) -> Option<Span> {
        let span = match self {
            RecKind::Ns => return None,
            RecKind::Config(s) | RecKind::Helper(s) | RecKind::Run(s) | RecKind::Expr(s) => *s,
            RecKind::Binding { span, .. } => *span,
            RecKind::Entry { key, value } => {
                if value.end > key.start {
                    key.merge(*value)
                } else {
                    *key
                }
            }
            RecKind::CaseArm { lit, value } => {
                if value.end > lit.start {
                    lit.merge(*value)
                } else {
                    *lit
                }
            }
        };
        (span.start != 0 || span.end != 0).then_some(span)
    }
}

/// One construct in a formatted text: `[outer..start]` is its note, `[start..end]` the construct.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FmtRecord {
    pub kind: RecKind,
    pub outer: usize,
    pub start: usize,
    pub end: usize,
    pub parent: Option<usize>,
}

#[derive(Debug, Default)]
struct Recorder {
    records: Vec<FmtRecord>,
    stack: Vec<usize>,
}

/// A formatted workflow with the range of every construct in it.
#[derive(Debug, Clone)]
pub struct Formatted {
    pub text: String,
    pub records: Vec<FmtRecord>,
}

impl<'a> FormatCtx<'a> {
    /// A context with the same namespace prefixes, but no note emission or record tracking
    /// (for measuring or rendering into scratch buffers).
    fn scratch(&self) -> FormatCtx<'a> {
        FormatCtx {
            str_prefix: self.str_prefix,
            math_prefix: self.math_prefix,
            time_prefix: self.time_prefix,
            requires: self.requires,
            notes: None,
            emitted: RefCell::new(BTreeSet::new()),
            recorder: None,
            surface: self.surface,
            renames: RefCell::new(self.renames.borrow().clone()),
            used_names: RefCell::new(self.used_names.borrow().clone()),
        }
    }

    fn push_rename(&self, orig: &str) -> Option<String> {
        if !orig.starts_with("__") {
            return None;
        }
        let tail = orig.trim_start_matches('_');
        let base = if tail.is_empty() {
            "_s_tmp".to_string()
        } else {
            format!("_s_{tail}")
        };
        let mut candidate = base.clone();
        let mut n = 1usize;
        {
            let mut used = self.used_names.borrow_mut();
            while used.contains(&candidate) {
                candidate = format!("{base}_{n}");
                n += 1;
            }
            used.insert(candidate.clone());
        }
        self.renames
            .borrow_mut()
            .push((orig.to_string(), candidate.clone()));
        Some(candidate)
    }

    fn effect_prefix<'b>(&'b self, call: &'b EffectCallExpr) -> &'b str {
        if let Some(req) = self
            .requires
            .iter()
            .find(|r| r.kind == RequireKind::Effects && r.namespace == call.namespace)
        {
            if req.alias.as_deref() == Some(call.invoke_alias.as_str())
                || req.namespace == call.invoke_alias
            {
                return &call.invoke_alias;
            }
            return req.call_name();
        }
        &call.invoke_alias
    }

    fn resolve_name(&self, name: &str) -> String {
        if let Some((_, renamed)) = self.renames.borrow().iter().rev().find(|(o, _)| o == name) {
            return renamed.clone();
        }
        name.to_string()
    }

    fn begin(&self, kind: RecKind, outer: usize, start: usize) -> Option<usize> {
        let mut rec = self.recorder.as_ref()?.borrow_mut();
        let idx = rec.records.len();
        let parent = rec.stack.last().copied();
        rec.records.push(FmtRecord {
            kind,
            outer,
            start,
            end: start,
            parent,
        });
        rec.stack.push(idx);
        Some(idx)
    }

    fn end(&self, idx: Option<usize>, end: usize) {
        let (Some(idx), Some(rec)) = (idx, self.recorder.as_ref()) else {
            return;
        };
        let mut rec = rec.borrow_mut();
        rec.records[idx].end = end;
        rec.stack.pop();
    }
}

impl FormatCtx<'_> {
    fn prefix_for(&self, kind: RequireKind) -> &str {
        match kind {
            RequireKind::RuntaraMath => self.math_prefix,
            RequireKind::RuntaraTime => self.time_prefix,
            _ => self.str_prefix,
        }
    }
}

impl Default for FormatCtx<'static> {
    fn default() -> Self {
        Self {
            str_prefix: "str",
            math_prefix: "math",
            time_prefix: "time",
            requires: &[],
            notes: None,
            emitted: RefCell::new(BTreeSet::new()),
            recorder: None,
            surface: None,
            renames: RefCell::new(Vec::new()),
            used_names: RefCell::new(HashSet::new()),
        }
    }
}

fn collect_pattern_idents(pat: &LetPattern, out: &mut HashSet<String>) {
    for n in pat.bound_names() {
        out.insert(n.to_string());
    }
    for d in pat.default_exprs() {
        collect_expr_idents(&d.node, out);
    }
}

fn collect_expr_idents(expr: &Expr, out: &mut HashSet<String>) {
    match expr {
        Expr::Nil
        | Expr::Bool(_)
        | Expr::Int(_)
        | Expr::BigInt(_)
        | Expr::Float(_)
        | Expr::Str(_)
        | Expr::Keyword(_) => {}
        Expr::Var(name) => {
            out.insert(name.clone());
        }
        Expr::Vector(items)
        | Expr::Set(items)
        | Expr::Do(items)
        | Expr::And(items)
        | Expr::Or(items)
        | Expr::Recur(items) => {
            for e in items {
                collect_expr_idents(&e.node, out);
            }
        }
        Expr::Map(entries) => {
            for (_, v) in entries {
                collect_expr_idents(&v.node, out);
            }
        }
        Expr::KeywordLookup {
            target, default, ..
        } => {
            collect_expr_idents(&target.node, out);
            if let Some(d) = default {
                collect_expr_idents(&d.node, out);
            }
        }
        Expr::PureCall { args, .. } | Expr::HelperCall { args, .. } => {
            for a in args {
                collect_expr_idents(&a.node, out);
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
                collect_expr_idents(&i.node, out);
            }
            collect_expr_idents(&collection.node, out);
            for p in params {
                collect_pattern_idents(p, out);
            }
            collect_expr_idents(&body.node, out);
        }
        Expr::Let { bindings, body } => {
            for b in bindings {
                collect_expr_idents(&b.value.node, out);
                collect_pattern_idents(&b.pattern, out);
            }
            collect_expr_idents(&body.node, out);
        }
        Expr::Parallel { branches } => {
            for br in branches {
                out.insert(br.name.node.clone());
                if let Some(t) = &br.timeout_ms {
                    collect_expr_idents(&t.node, out);
                }
                collect_expr_idents(&br.value.node, out);
            }
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        }
        | Expr::IfNot {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_expr_idents(&cond.node, out);
            collect_expr_idents(&then_branch.node, out);
            if let Some(el) = else_branch {
                collect_expr_idents(&el.node, out);
            }
        }
        Expr::When { cond, body } | Expr::WhenNot { cond, body } => {
            collect_expr_idents(&cond.node, out);
            collect_expr_idents(&body.node, out);
        }
        Expr::IfLet {
            binding,
            then_branch,
            else_branch,
        } => {
            collect_expr_idents(&binding.value.node, out);
            collect_pattern_idents(&binding.pattern, out);
            collect_expr_idents(&then_branch.node, out);
            if let Some(el) = else_branch {
                collect_expr_idents(&el.node, out);
            }
        }
        Expr::WhenLet { binding, body } => {
            collect_expr_idents(&binding.value.node, out);
            collect_pattern_idents(&binding.pattern, out);
            collect_expr_idents(&body.node, out);
        }
        Expr::Case {
            scrutinee,
            arms,
            else_branch,
        } => {
            collect_expr_idents(&scrutinee.node, out);
            for (_, v) in arms {
                collect_expr_idents(&v.node, out);
            }
            if let Some(el) = else_branch {
                collect_expr_idents(&el.node, out);
            }
        }
        Expr::Cond { arms, else_branch } => {
            for (c, v) in arms {
                collect_expr_idents(&c.node, out);
                collect_expr_idents(&v.node, out);
            }
            if let Some(el) = else_branch {
                collect_expr_idents(&el.node, out);
            }
        }
        Expr::Try {
            body,
            error_pattern,
            catch_arms,
            else_branch,
        } => {
            collect_expr_idents(&body.node, out);
            collect_pattern_idents(error_pattern, out);
            for (c, v) in catch_arms {
                collect_expr_idents(&c.node, out);
                collect_expr_idents(&v.node, out);
            }
            if let Some(el) = else_branch {
                collect_expr_idents(&el.node, out);
            }
        }
        Expr::Call(c) => {
            for a in &c.args {
                collect_expr_idents(&a.node, out);
            }
            for (_, v) in &c.options {
                collect_expr_idents(&v.node, out);
            }
        }
        Expr::Fn { params, body } => {
            for p in params {
                collect_pattern_idents(p, out);
            }
            collect_expr_idents(&body.node, out);
        }
        Expr::Split(s) => {
            collect_expr_idents(&s.collection.node, out);
            if let Some(t) = &s.timeout_ms {
                collect_expr_idents(&t.node, out);
            }
            if let Some(idx) = &s.index_pattern {
                collect_pattern_idents(idx, out);
            }
            collect_pattern_idents(&s.item_pattern, out);
            collect_expr_idents(&s.body.node, out);
        }
        Expr::Loop(l) => {
            if let Some(t) = &l.timeout_ms {
                collect_expr_idents(&t.node, out);
            }
            for b in &l.bindings {
                collect_expr_idents(&b.value.node, out);
                collect_pattern_idents(&b.pattern, out);
            }
            collect_expr_idents(&l.body.node, out);
        }
    }
}

fn collect_workflow_idents(wf: &LispWorkflow) -> HashSet<String> {
    let mut out = HashSet::new();
    match &wf.run_params.data {
        DataParam::Wildcard => {}
        DataParam::Ident(n) => {
            out.insert(n.clone());
        }
        DataParam::Destructured {
            keys,
            defaults,
            as_name,
        } => {
            for k in keys {
                out.insert(k.clone());
            }
            for d in defaults.values() {
                collect_expr_idents(&d.node, &mut out);
            }
            if let Some(a) = as_name {
                out.insert(a.clone());
            }
        }
    }
    if let Some(ctx) = &wf.run_params.ctx {
        match ctx {
            CtxParam::Ident(n) => {
                out.insert(n.clone());
            }
            CtxParam::Destructured(keys) => {
                for k in keys {
                    out.insert(k.clone());
                }
            }
        }
    }
    for h in &wf.helpers {
        out.insert(h.name.node.clone());
        for p in &h.params {
            collect_pattern_idents(p, &mut out);
        }
        collect_expr_idents(&h.body.node, &mut out);
    }
    collect_expr_idents(&wf.body.node, &mut out);
    out
}

fn format_workflow_ctx(wf: &LispWorkflow) -> FormatCtx<'_> {
    let prefix = |kind: RequireKind, default: &'static str| {
        wf.requires
            .iter()
            .find(|r| r.kind == kind)
            .map(RequireSpec::call_name)
            .unwrap_or(default)
    };
    FormatCtx {
        str_prefix: prefix(RequireKind::RuntaraString, "str"),
        math_prefix: prefix(RequireKind::RuntaraMath, "math"),
        time_prefix: prefix(RequireKind::RuntaraTime, "time"),
        requires: &wf.requires,
        notes: None,
        emitted: RefCell::new(BTreeSet::new()),
        recorder: None,
        surface: Some(&wf.surface),
        renames: RefCell::new(Vec::new()),
        used_names: RefCell::new(collect_workflow_idents(wf)),
    }
}

/// Format a `LispWorkflow` into canonical source text.
///
/// Every note is printed above its construct, at its column, as `;; ` lines, and the
/// workflow's own note above `(ns …)`, so formatting keeps every comment.
pub fn format_workflow(wf: &LispWorkflow) -> String {
    let mut fctx = format_workflow_ctx(wf);
    fctx.notes = Some(&wf.notes);
    write_workflow(wf, &fctx)
}

/// [`format_workflow`], also returning the output range of every construct.
pub fn format_workflow_recorded(wf: &LispWorkflow) -> Formatted {
    let mut fctx = format_workflow_ctx(wf);
    fctx.notes = Some(&wf.notes);
    fctx.recorder = Some(RefCell::new(Recorder::default()));
    let text = write_workflow(wf, &fctx);
    let records = fctx
        .recorder
        .take()
        .map(|r| r.into_inner().records)
        .unwrap_or_default();
    Formatted { text, records }
}

/// The keys a note can be printed above: one per construct the formatter writes.
pub fn note_anchors(wf: &LispWorkflow) -> BTreeSet<usize> {
    note_anchor_spans(wf).into_keys().collect()
}

/// The keys a note can be printed above, paired with the construct's source span.
pub fn note_anchor_spans(wf: &LispWorkflow) -> BTreeMap<usize, Span> {
    let mut fctx = format_workflow_ctx(wf);
    // Walk canonical forms so comments inside sugar forms find their inner construct anchors;
    // `written_form` still prints unnoted sugar forms as written and falls back to canonical
    // rendering only when an inner note was attached.
    fctx.surface = None;
    fctx.recorder = Some(RefCell::new(Recorder::default()));
    write_workflow(wf, &fctx);
    let mut out = BTreeMap::new();
    for r in fctx
        .recorder
        .take()
        .map(|r| r.into_inner().records)
        .unwrap_or_default()
    {
        if let (Some(key), Some(span)) = (r.kind.note_key(), r.kind.source_span()) {
            // Keep the first (outermost) record for each byte offset so e.g. a `let` binding
            // keeps its full binding span rather than being overwritten by its pattern/value.
            out.entry(key).or_insert(span);
        }
    }
    out
}

/// Write `text` as `;; ` comment lines ending where the construct that follows starts, at the
/// column the construct would have started at. Returns where the note block begins.
pub fn write_note_block(out: &mut String, text: &str) -> usize {
    let line_start = out.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let col = out[line_start..].chars().count();
    let outer;
    if out[line_start..].trim().is_empty() {
        outer = out.len();
    } else {
        let trimmed = out.trim_end_matches(' ').len();
        out.truncate(trimmed);
        outer = out.len();
        push_indent(out, col);
    }
    for line in text.split('\n') {
        out.push_str(";;");
        if !line.is_empty() {
            out.push(' ');
            out.push_str(line);
        }
        push_indent(out, col);
    }
    outer
}

/// Print the note stored under `key`, once, before the construct about to be written.
fn emit_note(out: &mut String, key: usize, fctx: &FormatCtx<'_>) -> usize {
    let outer = out.len();
    if key == 0 {
        return outer;
    }
    let Some(text) = fctx.notes.and_then(|n| n.get(&key)) else {
        return outer;
    };
    if !fctx.emitted.borrow_mut().insert(key) {
        return outer;
    }
    write_note_block(out, text)
}

fn write_spanned(out: &mut String, s: &Spanned<Expr>, indent: usize, fctx: &FormatCtx<'_>) {
    let outer = emit_note(out, s.span.start, fctx);
    let rec = fctx.begin(RecKind::Expr(s.span), outer, out.len());
    match written_form(s, fctx) {
        Some(sexpr) => write_sexpr(out, sexpr, indent),
        None => write_expr(out, &s.node, indent, fctx),
    }
    fctx.end(rec, out.len());
}

/// The sugar form `s` was written as, when it is unedited and has no note inside it (a note
/// inside is printed by the canonical render, which knows the constructs it belongs to).
fn written_form<'a>(
    s: &Spanned<Expr>,
    fctx: &FormatCtx<'a>,
) -> Option<&'a Spanned<runtara_lisp::sexpr::SExpr>> {
    let written = fctx.surface?.written(s.span, &s.node)?;
    if !sexpr_builtin_prefixes_match(&written.node, fctx) {
        return None;
    }
    let noted_inside = fctx.notes.is_some_and(|notes| {
        notes
            .range(s.span.start + 1..s.span.end.max(s.span.start + 1))
            .next()
            .is_some()
    });
    (!noted_inside).then_some(written)
}

/// Returns false if a recorded surface `SExpr` references a built-in pure namespace under an
/// alias that no longer matches the workflow's current `:require` prefixes (in call head or
/// point-free callback position).
fn sexpr_builtin_prefixes_match(sexpr: &runtara_lisp::sexpr::SExpr, fctx: &FormatCtx<'_>) -> bool {
    use runtara_lisp::sexpr::SExpr;
    let is_effect_prefix = |prefix: &str| {
        fctx.requires
            .iter()
            .any(|r| r.kind == RequireKind::Effects && r.call_name() == prefix)
    };
    match sexpr {
        SExpr::Symbol(sym) => {
            if let Some((prefix, member)) = sym.split_once('/')
                && !is_effect_prefix(prefix)
            {
                if PureOp::parse_string_op(member).is_some()
                    && prefix != fctx.str_prefix
                    && prefix != "runtara.string"
                {
                    return false;
                }
                if PureOp::parse_math_op(member).is_some()
                    && prefix != fctx.math_prefix
                    && prefix != "runtara.math"
                {
                    return false;
                }
                if PureOp::parse_time_op(member).is_some()
                    && prefix != fctx.time_prefix
                    && prefix != "runtara.time"
                {
                    return false;
                }
            }
            true
        }
        SExpr::List(items) | SExpr::Vector(items) | SExpr::Set(items) => items
            .iter()
            .all(|i| sexpr_builtin_prefixes_match(&i.node, fctx)),
        SExpr::Map(entries) => entries.iter().all(|(k, v)| {
            sexpr_builtin_prefixes_match(&k.node, fctx)
                && sexpr_builtin_prefixes_match(&v.node, fctx)
        }),
        SExpr::Quote(inner) => sexpr_builtin_prefixes_match(&inner.node, fctx),
        _ => true,
    }
}

/// A `^meta form` the reader expanded into `(^ meta form)`.
fn meta_form(
    spanned: &Spanned<runtara_lisp::sexpr::SExpr>,
) -> Option<(
    &Spanned<runtara_lisp::sexpr::SExpr>,
    &Spanned<runtara_lisp::sexpr::SExpr>,
)> {
    use runtara_lisp::sexpr::SExpr;
    let SExpr::List(items) = &spanned.node else {
        return None;
    };
    let [head, meta, form] = items.as_slice() else {
        return None;
    };
    matches!(&head.node, SExpr::Symbol(s) if s == "^").then_some((meta, form))
}

/// A `@x` the reader expanded into `(deref x)`.
fn deref_form(
    spanned: &Spanned<runtara_lisp::sexpr::SExpr>,
) -> Option<&Spanned<runtara_lisp::sexpr::SExpr>> {
    use runtara_lisp::sexpr::SExpr;
    let SExpr::List(items) = &spanned.node else {
        return None;
    };
    let [head, target] = items.as_slice() else {
        return None;
    };
    matches!(&head.node, SExpr::Symbol(s) if s == "deref").then_some(target)
}

const SEXPR_WIDTH: usize = 80;

/// Print a form as written: on one line when it fits, otherwise the head and first argument on
/// the first line and each further element on its own line.
fn write_sexpr(out: &mut String, spanned: &Spanned<runtara_lisp::sexpr::SExpr>, indent: usize) {
    use runtara_lisp::sexpr::SExpr;
    let sexpr = &spanned.node;
    let mut flat = String::new();
    write_sexpr_flat(&mut flat, spanned);
    if indent + flat.len() <= SEXPR_WIDTH
        || anon_fn(spanned).is_some()
        || !matches!(
            sexpr,
            SExpr::List(_) | SExpr::Vector(_) | SExpr::Map(_) | SExpr::Set(_)
        )
    {
        out.push_str(&flat);
        return;
    }
    if let Some((meta, form)) = meta_form(spanned) {
        out.push('^');
        write_sexpr(out, meta, indent + 1);
        push_indent(out, indent);
        write_sexpr(out, form, indent);
        return;
    }
    if let Some(target) = deref_form(spanned) {
        out.push('@');
        write_sexpr(out, target, indent + 1);
        return;
    }
    match sexpr {
        SExpr::List(items) => {
            out.push('(');
            let mut col = indent + 1;
            for (i, item) in items.iter().enumerate() {
                if i == 0 {
                    write_sexpr(out, item, col);
                    continue;
                }
                if i == 1 {
                    out.push(' ');
                    let mut head = String::new();
                    write_sexpr_flat(&mut head, &items[0]);
                    col = indent + 2 + head.len();
                    write_sexpr(out, item, col);
                    continue;
                }
                push_indent(out, indent + 2);
                write_sexpr(out, item, indent + 2);
            }
            out.push(')');
        }
        SExpr::Vector(items) | SExpr::Set(items) => {
            let open = if matches!(sexpr, SExpr::Set(_)) {
                "#{"
            } else {
                "["
            };
            out.push_str(open);
            let col = indent + open.len();
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    push_indent(out, col);
                }
                write_sexpr(out, item, col);
            }
            out.push(if matches!(sexpr, SExpr::Set(_)) {
                '}'
            } else {
                ']'
            });
        }
        SExpr::Map(entries) => {
            out.push('{');
            for (i, (k, v)) in entries.iter().enumerate() {
                if i > 0 {
                    push_indent(out, indent + 1);
                }
                let mut key = String::new();
                write_sexpr_flat(&mut key, k);
                out.push_str(&key);
                out.push(' ');
                write_sexpr(out, v, indent + 2 + key.len());
            }
            out.push('}');
        }
        _ => unreachable!(),
    }
}

/// A `#(...)` the reader expanded: `(fn [p1 ..] body)` whose `fn` symbol carries the whole
/// form's span (a written `fn` has a span of its own). Returns the parameter names and body.
fn anon_fn(
    spanned: &Spanned<runtara_lisp::sexpr::SExpr>,
) -> Option<(Vec<&str>, &Spanned<runtara_lisp::sexpr::SExpr>)> {
    use runtara_lisp::sexpr::SExpr;
    let SExpr::List(items) = &spanned.node else {
        return None;
    };
    let [head, params, body] = items.as_slice() else {
        return None;
    };
    if !matches!(&head.node, SExpr::Symbol(s) if s == "fn") || head.span != spanned.span {
        return None;
    }
    let SExpr::Vector(params) = &params.node else {
        return None;
    };
    let names = params
        .iter()
        .map(|p| match &p.node {
            SExpr::Symbol(s) => Some(s.as_str()),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    Some((names, body))
}

fn write_sexpr_flat(out: &mut String, spanned: &Spanned<runtara_lisp::sexpr::SExpr>) {
    write_sexpr_flat_in(out, spanned, &[]);
}

/// `params` are the parameters of the enclosing `#(...)`, printed back as `%`, `%1`, `%2`, ...
fn write_sexpr_flat_in(
    out: &mut String,
    spanned: &Spanned<runtara_lisp::sexpr::SExpr>,
    params: &[&str],
) {
    use runtara_lisp::sexpr::SExpr;
    let sexpr = &spanned.node;
    if params.is_empty()
        && let Some((names, body)) = anon_fn(spanned)
    {
        out.push('#');
        write_sexpr_flat_in(out, body, &names);
        return;
    }
    if let Some((meta, form)) = meta_form(spanned) {
        out.push('^');
        write_sexpr_flat_in(out, meta, params);
        out.push(' ');
        write_sexpr_flat_in(out, form, params);
        return;
    }
    if let Some(target) = deref_form(spanned) {
        out.push('@');
        write_sexpr_flat_in(out, target, params);
        return;
    }
    let seq = |out: &mut String, items: &[Spanned<SExpr>]| {
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            write_sexpr_flat_in(out, item, params);
        }
    };
    match sexpr {
        SExpr::Nil => out.push_str("nil"),
        SExpr::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        SExpr::Int(n) => out.push_str(&n.to_string()),
        SExpr::BigInt(s) => out.push_str(s),
        SExpr::Float(f) => write_float(out, *f),
        SExpr::Str(s) => write_str(out, s),
        SExpr::Regex(r) => write_regex(out, r),
        SExpr::Keyword(k) => {
            out.push(':');
            out.push_str(k);
        }
        SExpr::Symbol(s) => match params.iter().position(|p| p == s) {
            Some(0) if params.len() == 1 => out.push('%'),
            Some(i) => {
                out.push('%');
                out.push_str(&(i + 1).to_string());
            }
            None => out.push_str(s),
        },
        SExpr::List(items) => {
            out.push('(');
            seq(out, items);
            out.push(')');
        }
        SExpr::Vector(items) => {
            out.push('[');
            seq(out, items);
            out.push(']');
        }
        SExpr::Set(items) => {
            out.push_str("#{");
            seq(out, items);
            out.push('}');
        }
        SExpr::Map(entries) => {
            out.push('{');
            for (i, (k, v)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                write_sexpr_flat_in(out, k, params);
                out.push(' ');
                write_sexpr_flat_in(out, v, params);
            }
            out.push('}');
        }
        SExpr::Quote(inner) => {
            out.push('\'');
            write_sexpr_flat_in(out, inner, params);
        }
    }
}

fn write_workflow(wf: &LispWorkflow, fctx: &FormatCtx<'_>) -> String {
    let ns = wf.namespace.as_deref().unwrap_or("runtara.workflow");

    let mut out = String::new();
    if fctx.notes.is_some()
        && let Some(note) = &wf.note
    {
        write_note_block(&mut out, note);
    }
    let ns_rec = fctx.begin(RecKind::Ns, 0, out.len());
    out.push_str("(ns ");
    out.push_str(ns);
    if !wf.requires.is_empty() {
        out.push_str("\n  (:require ");
        for (i, req) in wf.requires.iter().enumerate() {
            if i > 0 {
                push_indent(&mut out, 12);
            }
            out.push('[');
            out.push_str(&req.namespace);
            if let Some(alias) = &req.alias {
                out.push_str(" :as ");
                out.push_str(alias);
            }
            out.push(']');
        }
        out.push(')');
    }
    out.push(')');
    fctx.end(ns_rec, out.len());

    let has_fields = has_config_fields(wf, ns);
    if has_fields || wf.config_span.is_some() {
        out.push_str("\n\n");
        let config_span = wf.config_span.unwrap_or_default();
        let outer = emit_note(&mut out, config_span.start, fctx);
        let config_rec = fctx.begin(RecKind::Config(config_span), outer, out.len());
        if !has_fields {
            out.push_str("(def config {})");
            fctx.end(config_rec, out.len());
        } else {
            out.push_str("(def config\n  {");
            let mut first = true;
            let mut sep = |out: &mut String| {
                if first {
                    first = false;
                } else {
                    push_indent(out, 3);
                }
            };
            if wf.name != ns {
                sep(&mut out);
                out.push_str(":name ");
                write_str(&mut out, &wf.name);
            }
            if let Some(desc) = &wf.description {
                sep(&mut out);
                out.push_str(":description ");
                write_str(&mut out, desc);
            }
            if !wf.inputs.is_empty() {
                sep(&mut out);
                out.push_str(":inputs ");
                write_schema_map(&mut out, &wf.inputs, 3, fctx);
            }
            if !wf.outputs.is_empty() {
                sep(&mut out);
                out.push_str(":outputs ");
                write_schema_map(&mut out, &wf.outputs, 3, fctx);
            }
            if !wf.variables.is_empty() {
                sep(&mut out);
                out.push_str(":variables ");
                write_variable_map(&mut out, &wf.variables, 3);
            }
            // The embedder's settings: as written, in the order written.
            for (key, value) in &wf.settings {
                sep(&mut out);
                out.push(':');
                out.push_str(key);
                out.push(' ');
                write_sexpr(&mut out, value, 3 + key.len() + 2);
            }
            out.push_str("})");
            fctx.end(config_rec, out.len());
        }
    }

    for helper in &wf.helpers {
        out.push_str("\n\n");
        let outer = emit_note(&mut out, helper.span.start, fctx);
        let helper_rec = fctx.begin(RecKind::Helper(helper.span), outer, out.len());
        out.push_str("(defn- ");
        out.push_str(&helper.name.node);
        out.push_str(" [");
        let rename_mark = fctx.renames.borrow().len();
        write_param_list(&mut out, &helper.params, 2, fctx);
        out.push_str("\n  ");
        write_spanned(&mut out, &helper.body, 2, fctx);
        out.push(')');
        fctx.renames.borrow_mut().truncate(rename_mark);
        fctx.end(helper_rec, out.len());
    }

    out.push_str("\n\n");
    let outer = emit_note(&mut out, wf.run_span.start, fctx);
    let run_rec = fctx.begin(RecKind::Run(wf.run_span), outer, out.len());
    out.push_str("(defn run [");
    match &wf.run_params.data {
        DataParam::Wildcard => out.push('_'),
        DataParam::Ident(name) => out.push_str(name),
        DataParam::Destructured {
            keys,
            defaults,
            as_name,
        } => {
            out.push('{');
            let mut wrote = false;
            if !keys.is_empty() {
                out.push_str(":keys [");
                for (i, k) in keys.iter().enumerate() {
                    if i > 0 {
                        out.push(' ');
                    }
                    out.push_str(k);
                }
                out.push(']');
                wrote = true;
            }
            if !defaults.is_empty() {
                let scratch = fctx.scratch();
                if wrote {
                    out.push(' ');
                }
                out.push_str(":or {");
                for (i, (k, v)) in defaults.iter().enumerate() {
                    if i > 0 {
                        out.push(' ');
                    }
                    out.push_str(k);
                    out.push(' ');
                    write_spanned(&mut out, v, 2, &scratch);
                }
                out.push('}');
                wrote = true;
            }
            if let Some(a) = as_name {
                if wrote {
                    out.push(' ');
                }
                out.push_str(":as ");
                out.push_str(a);
            }
            out.push('}');
        }
    }
    if let Some(ctx_param) = &wf.run_params.ctx {
        out.push(' ');
        match ctx_param {
            CtxParam::Ident(name) => out.push_str(name),
            CtxParam::Destructured(keys) => {
                out.push_str("{:keys [");
                for (i, k) in keys.iter().enumerate() {
                    if i > 0 {
                        out.push(' ');
                    }
                    out.push_str(k);
                }
                out.push_str("]}");
            }
        }
    }
    out.push_str("]\n  ");
    write_spanned(&mut out, &wf.body, 2, fctx);
    out.push(')');
    fctx.end(run_rec, out.len());
    out
}

fn has_config_fields(wf: &LispWorkflow, ns: &str) -> bool {
    wf.name != ns
        || wf.description.is_some()
        || !wf.inputs.is_empty()
        || !wf.outputs.is_empty()
        || !wf.variables.is_empty()
        || !wf.settings.is_empty()
}

/// Format a standalone `Expr` into canonical source text.
pub fn format_expr(expr: &Expr) -> String {
    let mut out = String::new();
    let fctx = FormatCtx::default();
    write_expr(&mut out, expr, 0, &fctx);
    out
}

/// Format an `Expr` using the `:require` prefixes declared on `wf`.
pub fn format_expr_in_workflow(wf: &LispWorkflow, expr: &Expr) -> String {
    let mut out = String::new();
    let fctx = format_workflow_ctx(wf);
    write_expr(&mut out, expr, 0, &fctx);
    out
}

/// Format a `Spanned<Expr>` using `wf`'s `:require` prefixes and recorded surface forms,
/// preserving sugar syntax such as `zipmap`, `remove`, threading macros, and point-free callbacks.
pub fn format_spanned_expr_in_workflow(wf: &LispWorkflow, expr: &Spanned<Expr>) -> String {
    let mut out = String::new();
    let fctx = format_workflow_ctx(wf);
    write_spanned(&mut out, expr, 0, &fctx);
    out
}

/// Format a top-level `(defn- ...)` helper declaration using `wf`'s `:require` prefixes.
pub fn format_workflow_helper(wf: &LispWorkflow, helper: &LispHelper) -> String {
    let fctx = format_workflow_ctx(wf);
    let mut out = String::new();
    out.push_str("(defn- ");
    out.push_str(&helper.name.node);
    out.push_str(" [");
    write_param_list(&mut out, &helper.params, 2, &fctx);
    out.push_str("\n  ");
    write_spanned(&mut out, &helper.body, 2, &fctx);
    out.push(')');
    out
}

fn write_map_entry(
    out: &mut String,
    k: &Spanned<MapKey>,
    v: &Spanned<Expr>,
    value_indent: usize,
    fctx: &FormatCtx<'_>,
) {
    let outer = emit_note(out, k.span.start, fctx);
    let rec = fctx.begin(
        RecKind::Entry {
            key: k.span,
            value: v.span,
        },
        outer,
        out.len(),
    );
    write_map_key(out, &k.node);
    out.push(' ');
    write_spanned(out, v, value_indent, fctx);
    fctx.end(rec, out.len());
}

fn push_indent(out: &mut String, indent: usize) {
    out.push('\n');
    for _ in 0..indent {
        out.push(' ');
    }
}

fn write_implicit_do_body(
    out: &mut String,
    body: &Spanned<Expr>,
    indent: usize,
    fctx: &FormatCtx<'_>,
) {
    match &body.node {
        Expr::Do(forms) if forms.len() > 1 => {
            for form in forms {
                push_indent(out, indent);
                write_spanned(out, form, indent, fctx);
            }
        }
        _ => {
            push_indent(out, indent);
            write_spanned(out, body, indent, fctx);
        }
    }
}

fn write_regex(out: &mut String, pat: &str) {
    out.push_str("#\"");
    for ch in pat.chars() {
        if ch == '"' {
            out.push_str("\\\"");
        } else {
            out.push(ch);
        }
    }
    out.push('"');
}

/// Write parameter patterns followed by `]`.
fn write_param_list(out: &mut String, params: &[LetPattern], indent: usize, fctx: &FormatCtx<'_>) {
    for (i, p) in params.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        write_let_pattern(out, p, indent, fctx);
    }
    out.push(']');
}

/// Write `(fn [params]` for a callback.
fn write_fn_open(out: &mut String, params: &[&LetPattern], indent: usize, fctx: &FormatCtx<'_>) {
    out.push_str("(fn [");
    for (i, p) in params.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        write_let_pattern(out, p, indent, fctx);
    }
    out.push(']');
}

fn write_binding_pair(
    out: &mut String,
    pattern: &LetPattern,
    value: &Spanned<Expr>,
    pat_indent: usize,
    val_indent: usize,
    fctx: &FormatCtx<'_>,
) {
    let before = fctx.renames.borrow().len();
    write_let_pattern(out, pattern, pat_indent, fctx);
    let added: Vec<_> = fctx.renames.borrow_mut().drain(before..).collect();
    out.push(' ');
    write_spanned(out, value, val_indent, fctx);
    fctx.renames.borrow_mut().extend(added);
}

fn write_let_pattern(out: &mut String, pattern: &LetPattern, indent: usize, fctx: &FormatCtx<'_>) {
    match pattern {
        LetPattern::Wildcard(_) => out.push('_'),
        LetPattern::Ident(n) => {
            if let Some(safe) = fctx.push_rename(&n.node) {
                out.push_str(&safe);
            } else {
                out.push_str(&n.node);
            }
        }
        LetPattern::Keys {
            keys,
            defaults,
            as_name,
            ..
        } => {
            out.push('{');
            let mut wrote = false;
            if !keys.is_empty() {
                out.push_str(":keys [");
                for (j, k) in keys.iter().enumerate() {
                    if j > 0 {
                        out.push(' ');
                    }
                    out.push_str(&k.node);
                }
                out.push(']');
                wrote = true;
            }
            if !defaults.is_empty() {
                let scratch = fctx.scratch();
                if wrote {
                    out.push(' ');
                }
                out.push_str(":or {");
                for (j, (k, v)) in defaults.iter().enumerate() {
                    if j > 0 {
                        out.push(' ');
                    }
                    out.push_str(k);
                    out.push(' ');
                    write_spanned(out, v, indent + 2, &scratch);
                }
                out.push('}');
                wrote = true;
            }
            if let Some(name) = as_name {
                if wrote {
                    out.push(' ');
                }
                out.push_str(":as ");
                out.push_str(&name.node);
            }
            out.push('}');
        }
        LetPattern::Vector {
            items,
            rest,
            as_name,
            ..
        } => {
            out.push('[');
            for (j, item) in items.iter().enumerate() {
                if j > 0 {
                    out.push(' ');
                }
                write_let_pattern(out, item, indent + 1, fctx);
            }
            if let Some(r) = rest {
                if !items.is_empty() {
                    out.push(' ');
                }
                out.push_str("& ");
                write_let_pattern(out, r, indent + 1, fctx);
            }
            if let Some(name) = as_name {
                if !items.is_empty() || rest.is_some() {
                    out.push(' ');
                }
                out.push_str(":as ");
                out.push_str(&name.node);
            }
            out.push(']');
        }
    }
}

fn write_expr(out: &mut String, expr: &Expr, indent: usize, fctx: &FormatCtx<'_>) {
    match expr {
        Expr::Nil => out.push_str("nil"),
        Expr::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Expr::Int(n) => out.push_str(&n.to_string()),
        Expr::BigInt(s) => out.push_str(s),
        Expr::Float(f) => write_float(out, *f),
        Expr::Str(s) => write_str(out, s),
        Expr::Keyword(k) => {
            out.push(':');
            out.push_str(k);
        }
        Expr::Var(name) => {
            out.push_str(&fctx.resolve_name(name));
        }
        Expr::Vector(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                write_spanned(out, item, indent + 1, fctx);
            }
            out.push(']');
        }
        Expr::Set(items) => {
            out.push_str("#{");
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                write_spanned(out, item, indent + 2, fctx);
            }
            out.push('}');
        }
        Expr::Map(entries) => {
            if entries.is_empty() {
                out.push_str("{}");
            } else if entries.len() <= 2 && entries.iter().all(|(_, v)| is_simple(&v.node)) {
                out.push('{');
                for (i, (k, v)) in entries.iter().enumerate() {
                    if i > 0 {
                        out.push(' ');
                    }
                    write_map_entry(out, k, v, indent + 1, fctx);
                }
                out.push('}');
            } else {
                out.push('{');
                for (i, (k, v)) in entries.iter().enumerate() {
                    if i > 0 {
                        push_indent(out, indent + 1);
                    }
                    write_map_entry(out, k, v, indent + 2, fctx);
                }
                out.push('}');
            }
        }
        Expr::KeywordLookup {
            key,
            target,
            default,
        } => {
            out.push_str("(:");
            out.push_str(key);
            out.push(' ');
            write_spanned(out, target, indent + 2, fctx);
            if let Some(def) = default {
                out.push(' ');
                write_spanned(out, def, indent + 2, fctx);
            }
            out.push(')');
        }
        // `@x`: the read of future `x`'s branch off its group, as written.
        Expr::PureCall {
            op: PureOp::Deref,
            args,
        } if args.len() == 1 => {
            out.push('@');
            match &args[0].node {
                Expr::KeywordLookup { key, .. } => out.push_str(key),
                _ => write_spanned(out, &args[0], indent + 1, fctx),
            }
        }
        Expr::PureCall { op, args } => {
            out.push('(');
            match op.namespaced_member() {
                Some((kind, member)) => {
                    out.push_str(fctx.prefix_for(kind));
                    out.push('/');
                    out.push_str(member);
                }
                None => out.push_str(op.as_symbol()),
            }
            for (idx, arg) in args.iter().enumerate() {
                out.push(' ');
                if *op == PureOp::StrSplit
                    && idx == 1
                    && let Expr::Str(pat) = &arg.node
                {
                    write_regex(out, pat);
                } else {
                    write_spanned(out, arg, indent + 2, fctx);
                }
            }
            out.push(')');
        }
        Expr::HelperCall { name, args, .. } => {
            out.push('(');
            out.push_str(name);
            for arg in args {
                out.push(' ');
                write_spanned(out, arg, indent + 2, fctx);
            }
            out.push(')');
        }
        Expr::Coll {
            op,
            params,
            body,
            collection,
            init,
        } => {
            let vector = matches!(op, CollOp::MapIndexed { vector: true });
            if vector {
                out.push_str("(vec ");
            }
            out.push('(');
            out.push_str(match op {
                CollOp::Mapv { lazy: false } => "mapv",
                other => other.symbol(),
            });
            out.push(' ');
            let rename_mark = fctx.renames.borrow().len();
            let refs: Vec<&LetPattern> = params.iter().collect();
            write_fn_open(out, &refs, indent + 2, fctx);
            out.push(' ');
            write_spanned(out, body, indent + 2, fctx);
            out.push(')');
            fctx.renames.borrow_mut().truncate(rename_mark);
            if let Some(init_expr) = init {
                out.push(' ');
                write_spanned(out, init_expr, indent + 2, fctx);
            }
            out.push(' ');
            write_spanned(out, collection, indent + 2, fctx);
            out.push(')');
            if vector {
                out.push(')');
            }
        }
        Expr::Let { bindings, body } => {
            let rename_mark = fctx.renames.borrow().len();
            out.push_str("(let [");
            for (i, b) in bindings.iter().enumerate() {
                if i > 0 {
                    push_indent(out, indent + 6);
                }
                // A futures group prints back as the `(future ...)` bindings it was.
                if let (Some(name), Expr::Parallel { branches }) =
                    (b.pattern.single_name(), &b.value.node)
                    && name.starts_with(runtara_lisp::parse::FUTURES_PREFIX)
                {
                    for (j, br) in branches.iter().enumerate() {
                        if j > 0 {
                            push_indent(out, indent + 6);
                        }
                        let key = br.name.span.start;
                        let end = if br.form_span.start < br.form_span.end {
                            br.form_span
                        } else {
                            br.value.span
                        };
                        let span = if br.name.span.start < br.name.span.end && end.start < end.end {
                            br.name.span.merge(end)
                        } else {
                            end
                        };
                        let outer = emit_note(out, key, fctx);
                        let rec = fctx.begin(RecKind::Binding { key, span }, outer, out.len());
                        out.push_str(&br.name.node);
                        out.push(' ');
                        write_future_binding(out, br, indent + 8, fctx);
                        fctx.end(rec, out.len());
                    }
                    continue;
                }
                let key = b.note_key();
                let outer = emit_note(out, key, fctx);
                let rec = fctx.begin(
                    RecKind::Binding {
                        key,
                        span: b.span(),
                    },
                    outer,
                    out.len(),
                );
                write_binding_pair(out, &b.pattern, &b.value, indent + 6, indent + 8, fctx);
                fctx.end(rec, out.len());
            }
            out.push(']');
            // A `let` body is an implicit `do`: print its forms one after another.
            match &body.node {
                Expr::Do(forms) if forms.len() > 1 => {
                    for form in forms {
                        push_indent(out, indent + 2);
                        write_spanned(out, form, indent + 2, fctx);
                    }
                }
                _ => {
                    push_indent(out, indent + 2);
                    write_spanned(out, body, indent + 2, fctx);
                }
            }
            out.push(')');
            fctx.renames.borrow_mut().truncate(rename_mark);
        }
        Expr::Do(exprs) => {
            out.push_str("(do");
            for e in exprs {
                push_indent(out, indent + 2);
                write_spanned(out, e, indent + 2, fctx);
            }
            out.push(')');
        }
        Expr::Parallel { branches } => {
            out.push_str("(let [");
            for (i, b) in branches.iter().enumerate() {
                if i > 0 {
                    push_indent(out, indent + 6);
                }
                out.push_str(&b.name.node);
                out.push(' ');
                write_future_binding(out, b, indent + 8, fctx);
            }
            out.push(']');
            push_indent(out, indent + 2);
            out.push('{');
            for (i, b) in branches.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                write_identifier_or_str_key(out, &b.name.node);
                out.push_str(" @");
                out.push_str(&b.name.node);
            }
            out.push_str("})");
        }
        Expr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            out.push_str("(if ");
            write_spanned(out, cond, indent + 4, fctx);
            push_indent(out, indent + 2);
            write_spanned(out, then_branch, indent + 2, fctx);
            if let Some(el) = else_branch {
                push_indent(out, indent + 2);
                write_spanned(out, el, indent + 2, fctx);
            }
            out.push(')');
        }
        Expr::When { cond, body } => {
            out.push_str("(when ");
            write_spanned(out, cond, indent + 6, fctx);
            write_implicit_do_body(out, body, indent + 2, fctx);
            out.push(')');
        }
        Expr::WhenNot { cond, body } => {
            out.push_str("(when-not ");
            write_spanned(out, cond, indent + 10, fctx);
            write_implicit_do_body(out, body, indent + 2, fctx);
            out.push(')');
        }
        Expr::IfNot {
            cond,
            then_branch,
            else_branch,
        } => {
            out.push_str("(if-not ");
            write_spanned(out, cond, indent + 8, fctx);
            push_indent(out, indent + 2);
            write_spanned(out, then_branch, indent + 2, fctx);
            if let Some(el) = else_branch {
                push_indent(out, indent + 2);
                write_spanned(out, el, indent + 2, fctx);
            }
            out.push(')');
        }
        Expr::IfLet {
            binding,
            then_branch,
            else_branch,
        } => {
            let rename_mark = fctx.renames.borrow().len();
            out.push_str("(if-let [");
            write_binding_pair(
                out,
                &binding.pattern,
                &binding.value,
                indent + 9,
                indent + 11,
                fctx,
            );
            out.push(']');
            push_indent(out, indent + 2);
            write_spanned(out, then_branch, indent + 2, fctx);
            fctx.renames.borrow_mut().truncate(rename_mark);
            if let Some(el) = else_branch {
                push_indent(out, indent + 2);
                write_spanned(out, el, indent + 2, fctx);
            }
            out.push(')');
        }
        Expr::WhenLet { binding, body } => {
            let rename_mark = fctx.renames.borrow().len();
            out.push_str("(when-let [");
            write_binding_pair(
                out,
                &binding.pattern,
                &binding.value,
                indent + 11,
                indent + 13,
                fctx,
            );
            out.push(']');
            write_implicit_do_body(out, body, indent + 2, fctx);
            out.push(')');
            fctx.renames.borrow_mut().truncate(rename_mark);
        }
        Expr::And(items) => {
            out.push_str("(and");
            for item in items {
                out.push(' ');
                write_spanned(out, item, indent + 5, fctx);
            }
            out.push(')');
        }
        Expr::Or(items) => {
            out.push_str("(or");
            for item in items {
                out.push(' ');
                write_spanned(out, item, indent + 4, fctx);
            }
            out.push(')');
        }
        Expr::Case {
            scrutinee,
            arms,
            else_branch,
        } => {
            out.push_str("(case ");
            write_spanned(out, scrutinee, indent + 6, fctx);
            for (lit, expr) in arms {
                push_indent(out, indent + 2);
                let outer = emit_note(out, lit.span.start, fctx);
                let rec = fctx.begin(
                    RecKind::CaseArm {
                        lit: lit.span,
                        value: expr.span,
                    },
                    outer,
                    out.len(),
                );
                write_case_literal(out, &lit.node);
                push_indent(out, indent + 2);
                write_spanned(out, expr, indent + 2, fctx);
                fctx.end(rec, out.len());
            }
            if let Some(el) = else_branch {
                push_indent(out, indent + 2);
                write_spanned(out, el, indent + 2, fctx);
            }
            out.push(')');
        }
        Expr::Cond { arms, else_branch } => {
            if arms.is_empty() && else_branch.is_none() {
                out.push_str("nil");
                return;
            }
            out.push_str("(cond");
            for (test, expr) in arms {
                push_indent(out, indent + 2);
                write_spanned(out, test, indent + 2, fctx);
                push_indent(out, indent + 2);
                write_spanned(out, expr, indent + 2, fctx);
            }
            if let Some(el) = else_branch {
                push_indent(out, indent + 2);
                let _ = emit_note(out, el.span.start, fctx);
                out.push_str(":else");
                push_indent(out, indent + 2);
                write_spanned(out, el, indent + 2, fctx);
            }
            out.push(')');
        }
        Expr::Try {
            body,
            error_pattern,
            catch_arms,
            else_branch,
        } => {
            out.push_str("(try");
            push_indent(out, indent + 2);
            out.push_str("(fn []");
            push_indent(out, indent + 4);
            write_spanned(out, body, indent + 4, fctx);
            out.push(')');
            push_indent(out, indent + 2);
            if catch_arms.is_empty() && else_branch.is_none() {
                out.push_str("(fn [_] nil");
            } else if catch_arms.is_empty()
                && let Some(el) = else_branch
            {
                let rename_mark = fctx.renames.borrow().len();
                write_fn_open(out, &[error_pattern], indent + 4, fctx);
                push_indent(out, indent + 4);
                write_spanned(out, el, indent + 4, fctx);
                fctx.renames.borrow_mut().truncate(rename_mark);
            } else {
                let rename_mark = fctx.renames.borrow().len();
                write_fn_open(out, &[error_pattern], indent + 4, fctx);
                push_indent(out, indent + 4);
                out.push_str("(cond");
                for (cond, handler) in catch_arms {
                    push_indent(out, indent + 6);
                    write_spanned(out, cond, indent + 6, fctx);
                    push_indent(out, indent + 6);
                    write_spanned(out, handler, indent + 6, fctx);
                }
                if let Some(el) = else_branch {
                    push_indent(out, indent + 6);
                    let _ = emit_note(out, el.span.start, fctx);
                    out.push_str(":else");
                    push_indent(out, indent + 6);
                    write_spanned(out, el, indent + 6, fctx);
                }
                out.push(')');
                fctx.renames.borrow_mut().truncate(rename_mark);
            }
            out.push_str("))");
        }
        Expr::Call(call) => write_call(out, call, indent, fctx),
        Expr::Fn { params, body } => {
            let rename_mark = fctx.renames.borrow().len();
            let refs: Vec<&LetPattern> = params.iter().collect();
            write_fn_open(out, &refs, indent + 2, fctx);
            out.push(' ');
            write_spanned(out, body, indent + 2, fctx);
            out.push(')');
            fctx.renames.borrow_mut().truncate(rename_mark);
        }
        Expr::Split(s) => write_split(out, s, indent, fctx),
        Expr::Loop(l) => write_loop(out, l, indent, fctx),
        Expr::Recur(args) => {
            out.push_str("(recur");
            for a in args {
                out.push(' ');
                write_spanned(out, a, indent + 2, fctx);
            }
            out.push(')');
        }
    }
}

/// Whether `s` carries an option the form writes as metadata. `pmap` runs its items in
/// parallel without being told, so `:parallelism :unlimited` is its default.
fn has_split_meta(s: &SplitExpr, syntax: SplitSyntax) -> bool {
    let default_parallelism = match syntax {
        SplitSyntax::Pmap => Some(Parallelism::Unlimited),
        _ => None,
    };
    let explicit_parallelism = s.parallelism.is_some() && s.parallelism != default_parallelism;
    explicit_parallelism || s.id.is_some() || s.name.is_some() || s.timeout_ms.is_some()
}

/// The split's options as an EDN map, `{:parallelism 4 ...}`; continuation lines at `cont`.
fn write_split_opts(
    out: &mut String,
    s: &SplitExpr,
    cont: usize,
    fctx: &FormatCtx<'_>,
    skip_parallelism: Option<Parallelism>,
) {
    out.push('{');
    let mut first = true;
    let mut sep = |out: &mut String| {
        if first {
            first = false;
        } else {
            push_indent(out, cont);
        }
    };
    if let Some(id) = &s.id {
        sep(out);
        out.push_str(":id ");
        write_str(out, id);
    }
    if let Some(name) = &s.name {
        sep(out);
        out.push_str(":name ");
        write_str(out, name);
    }
    if let Some(p) = s.parallelism
        && Some(p) != skip_parallelism
    {
        sep(out);
        match p {
            Parallelism::Bounded(n) => out.push_str(&format!(":parallelism {}", n.get())),
            Parallelism::Unlimited => out.push_str(":parallelism :unlimited"),
        }
    }
    if let Some(t) = &s.timeout_ms {
        sep(out);
        out.push_str(":timeout-ms ");
        write_spanned(out, t, cont + 2, fctx);
    }
    out.push('}');
}

fn write_split(out: &mut String, s: &SplitExpr, indent: usize, fctx: &FormatCtx<'_>) {
    // The form (`mapv`, `pmap`, `map-indexed`) carries its options as reader metadata,
    // `^{:parallelism 4} (pmap f coll)`.
    // The index decides between `map-indexed` and `mapv`/`pmap`, so an edit that adds
    // or drops it keeps a valid form.
    let syntax = match (s.syntax, s.index_pattern.is_some(), s.parallelism) {
        (SplitSyntax::Mapv | SplitSyntax::Pmap, true, _) => SplitSyntax::MapIndexed,
        (SplitSyntax::MapIndexed | SplitSyntax::VecMapIndexed, false, _) => SplitSyntax::Mapv,
        // `pmap` without `:parallelism` reparses as `Parallelism::Unlimited`, so if an edit
        // cleared `parallelism` to `None`, emit `mapv` (sequential) instead of `pmap`.
        (SplitSyntax::Pmap, false, None) => SplitSyntax::Mapv,
        (other, _, _) => other,
    };

    if has_split_meta(s, syntax) {
        out.push('^');
        let skip = match syntax {
            SplitSyntax::Pmap => Some(Parallelism::Unlimited),
            _ => None,
        };
        write_split_opts(out, s, indent + 2, fctx, skip);
        push_indent(out, indent);
    }
    let (open, close, inner) = match syntax {
        SplitSyntax::Mapv => ("(mapv ", ")", 2),
        SplitSyntax::Pmap => ("(pmap ", ")", 2),
        SplitSyntax::MapIndexed => ("(map-indexed ", ")", 2),
        _ => ("(vec (map-indexed ", "))", 4),
    };
    out.push_str(open);
    let rename_mark = fctx.renames.borrow().len();
    let mut params = Vec::new();
    params.extend(s.index_pattern.as_ref());
    params.push(&s.item_pattern);
    write_fn_open(out, &params, indent + inner + 2, fctx);
    push_indent(out, indent + inner + 2);
    write_spanned(out, &s.body, indent + inner + 2, fctx);
    out.push(')');
    fctx.renames.borrow_mut().truncate(rename_mark);
    push_indent(out, indent + inner);
    write_spanned(out, &s.collection, indent + inner, fctx);
    out.push_str(close);
}

/// `(loop [b init ...] body)`, its options as metadata.
fn write_loop(out: &mut String, l: &LoopExpr, indent: usize, fctx: &FormatCtx<'_>) {
    let has_meta = l.id.is_some() || l.name.is_some() || l.timeout_ms.is_some();
    if has_meta {
        out.push_str("^{");
        let mut first = true;
        let mut sep = |out: &mut String| {
            if !std::mem::take(&mut first) {
                out.push(' ');
            }
        };
        if let Some(id) = &l.id {
            sep(out);
            out.push_str(":id ");
            write_str(out, id);
        }
        if let Some(name) = &l.name {
            sep(out);
            out.push_str(":name ");
            write_str(out, name);
        }
        if let Some(t) = &l.timeout_ms {
            sep(out);
            out.push_str(":timeout-ms ");
            write_spanned(out, t, indent + 2, fctx);
        }
        out.push('}');
        push_indent(out, indent);
    }
    let rename_mark = fctx.renames.borrow().len();
    out.push_str("(loop [");
    for (i, b) in l.bindings.iter().enumerate() {
        if i > 0 {
            push_indent(out, indent + 7);
        }
        let key = b.note_key();
        let outer = emit_note(out, key, fctx);
        let rec = fctx.begin(
            RecKind::Binding {
                key,
                span: b.span(),
            },
            outer,
            out.len(),
        );
        write_binding_pair(out, &b.pattern, &b.value, indent + 7, indent + 9, fctx);
        fctx.end(rec, out.len());
    }
    out.push(']');
    match &l.body.node {
        Expr::Do(forms) if forms.len() > 1 => {
            for form in forms {
                push_indent(out, indent + 2);
                write_spanned(out, form, indent + 2, fctx);
            }
        }
        _ => {
            push_indent(out, indent + 2);
            write_spanned(out, &l.body, indent + 2, fctx);
        }
    }
    out.push(')');
    fctx.renames.borrow_mut().truncate(rename_mark);
}

/// Format a `future` binding's RHS, with optional prefix `^{...}` metadata.
fn write_future_binding(
    out: &mut String,
    br: &ParallelBinding,
    indent: usize,
    fctx: &FormatCtx<'_>,
) {
    let has_meta = br.id.is_some() || br.step_name.is_some() || br.timeout_ms.is_some();
    if has_meta {
        out.push_str("^{");
        let mut first = true;
        let mut sep = |out: &mut String| {
            if !std::mem::take(&mut first) {
                out.push(' ');
            }
        };
        if let Some(id) = &br.id {
            sep(out);
            out.push_str(":id ");
            write_str(out, id);
        }
        if let Some(name) = &br.step_name {
            sep(out);
            out.push_str(":name ");
            write_str(out, name);
        }
        if let Some(t) = &br.timeout_ms {
            sep(out);
            out.push_str(":timeout-ms ");
            write_spanned(out, t, indent + 2, fctx);
        }
        out.push_str("} ");
    }
    out.push_str("(future ");
    write_spanned(out, &br.value, indent, fctx);
    out.push(')');
}

/// A call of an effect: optional prefix `^{...}` metadata (the step's `:id` and `:name` first,
/// followed by other options), then `(prefix/member args...)`.
fn write_call(out: &mut String, call: &EffectCallExpr, indent: usize, fctx: &FormatCtx<'_>) {
    let has_options = call.id.is_some() || call.name.is_some() || !call.options.is_empty();
    if has_options {
        let entry_count =
            usize::from(call.id.is_some()) + usize::from(call.name.is_some()) + call.options.len();
        let multiline = entry_count > 1
            || call
                .options
                .iter()
                .any(|(_, v)| matches!(v.node, Expr::Fn { .. }));
        out.push_str("^{");
        let mut first = true;
        let mut sep = |out: &mut String| {
            if first {
                first = false;
            } else if multiline {
                push_indent(out, indent + 2);
            } else {
                out.push(' ');
            }
        };
        if let Some(id) = &call.id {
            sep(out);
            out.push_str(":id ");
            write_str(out, id);
        }
        if let Some(name) = &call.name {
            sep(out);
            out.push_str(":name ");
            write_str(out, name);
        }
        for (key, value) in &call.options {
            sep(out);
            out.push(':');
            out.push_str(key);
            out.push(' ');
            write_spanned(out, value, indent + 4 + key.len(), fctx);
        }
        out.push('}');
        if multiline {
            push_indent(out, indent);
        } else {
            out.push(' ');
        }
    }
    out.push('(');
    out.push_str(fctx.effect_prefix(call));
    out.push('/');
    out.push_str(&call.member);
    for arg in &call.args {
        out.push(' ');
        write_spanned(out, arg, indent + 2, fctx);
    }
    out.push(')');
}

fn write_schema_map(
    out: &mut String,
    map: &BTreeMap<String, LispSchemaField>,
    indent: usize,
    fctx: &FormatCtx<'_>,
) {
    if map.is_empty() {
        out.push_str("{}");
        return;
    }
    out.push('{');
    for (i, (k, f)) in map.iter().enumerate() {
        if i > 0 {
            push_indent(out, indent + 1);
        }
        write_identifier_or_str_key(out, k);
        out.push(' ');
        write_schema_field(out, f, indent + 2, fctx);
    }
    out.push('}');
}

fn write_schema_field(out: &mut String, f: &LispSchemaField, indent: usize, fctx: &FormatCtx<'_>) {
    out.push_str("{:type :");
    out.push_str(f.field_type.as_str());
    if f.required {
        out.push_str(" :required true");
    }
    if let Some(n) = f.nullable {
        out.push_str(&format!(" :nullable {n}"));
    }
    if let Some(desc) = &f.description {
        out.push_str(" :description ");
        write_str(out, desc);
    }
    if let Some(def) = &f.default {
        out.push_str(" :default ");
        write_json_value(out, def);
    }
    if let Some(ex) = &f.example {
        out.push_str(" :example ");
        write_json_value(out, ex);
    }
    if let Some(items) = &f.items {
        out.push_str(" :items ");
        write_schema_field(out, items, indent + 2, fctx);
    }
    if let Some(enums) = &f.enum_values {
        out.push_str(" :enum [");
        for (i, v) in enums.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            write_json_value(out, v);
        }
        out.push(']');
    }
    if let Some(int) = &f.integration {
        out.push_str(" :integration ");
        write_str(out, int);
    }
    if let Some(props) = &f.properties {
        out.push_str(" :properties ");
        write_schema_map(out, props, indent + 2, fctx);
    }
    if let Some(lbl) = &f.label {
        out.push_str(" :label ");
        write_str(out, lbl);
    }
    if let Some(ph) = &f.placeholder {
        out.push_str(" :placeholder ");
        write_str(out, ph);
    }
    if let Some(ord) = f.order {
        out.push_str(&format!(" :order {ord}"));
    }
    if let Some(fmt) = &f.format {
        out.push_str(" :format ");
        write_str(out, fmt);
    }
    if let Some(min) = f.min {
        out.push_str(" :min ");
        write_float(out, min);
    }
    if let Some(max) = f.max {
        out.push_str(" :max ");
        write_float(out, max);
    }
    if let Some(pat) = &f.pattern {
        out.push_str(" :pattern ");
        write_str(out, pat);
    }
    if let Some(vw) = &f.visible_when {
        let scratch = fctx.scratch();
        out.push_str(" :visible-when ");
        write_fn_open(out, &[&vw.param], indent + 2, &scratch);
        out.push(' ');
        write_spanned(out, &vw.body, indent + 2, &scratch);
        out.push(')');
    }
    if let Some(rw) = &f.required_when {
        let scratch = fctx.scratch();
        out.push_str(" :required-when ");
        write_fn_open(out, &[&rw.param], indent + 2, &scratch);
        out.push(' ');
        write_spanned(out, &rw.body, indent + 2, &scratch);
        out.push(')');
    }
    out.push('}');
}

fn write_variable_map(out: &mut String, map: &BTreeMap<String, LispVariable>, indent: usize) {
    out.push('{');
    for (i, (k, v)) in map.iter().enumerate() {
        if i > 0 {
            push_indent(out, indent + 1);
        }
        write_identifier_or_str_key(out, k);
        out.push_str(" {:type :");
        out.push_str(v.var_type.as_str());
        out.push_str(" :value ");
        write_json_value(out, &v.value);
        if let Some(d) = &v.description {
            out.push_str(" :description ");
            write_str(out, d);
        }
        out.push('}');
    }
    out.push('}');
}

fn write_case_literal(out: &mut String, lit: &CaseLiteral) {
    match lit {
        CaseLiteral::Nil => out.push_str("nil"),
        CaseLiteral::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        CaseLiteral::Int(n) => out.push_str(&n.to_string()),
        CaseLiteral::BigInt(s) => out.push_str(s),
        CaseLiteral::Float(f) => write_float(out, *f),
        CaseLiteral::Str(s) => write_str(out, s),
        CaseLiteral::Keyword(k) => {
            out.push(':');
            out.push_str(k);
        }
    }
}

fn write_map_key(out: &mut String, key: &MapKey) {
    match key {
        MapKey::Keyword(k) => {
            out.push(':');
            out.push_str(k);
        }
        MapKey::Str(s) => write_str(out, s),
    }
}

fn write_identifier_or_str_key(out: &mut String, key: &str) {
    let safe_keyword = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && !key.starts_with(':');
    if safe_keyword {
        out.push(':');
        out.push_str(key);
    } else {
        write_str(out, key);
    }
}

fn write_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_float(out: &mut String, f: f64) {
    if !f.is_finite() {
        out.push_str("nil");
        return;
    }
    let s = f.to_string();
    out.push_str(&s);
    if !s.contains('.') && !s.contains('e') && !s.contains('E') {
        out.push_str(".0");
    }
}

fn write_json_value(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("nil"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.push_str(&i.to_string());
            } else if let Some(u) = n.as_u64() {
                out.push_str(&u.to_string());
            } else if let Some(f) = n.as_f64() {
                write_float(out, f);
            }
        }
        Value::String(s) => write_str(out, s),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                write_json_value(out, item);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                write_identifier_or_str_key(out, k);
                out.push(' ');
                write_json_value(out, v);
            }
            out.push('}');
        }
    }
}

fn is_simple(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Nil
            | Expr::Bool(_)
            | Expr::Int(_)
            | Expr::BigInt(_)
            | Expr::Float(_)
            | Expr::Str(_)
            | Expr::Keyword(_)
            | Expr::Var(_)
            | Expr::KeywordLookup { .. }
    )
}

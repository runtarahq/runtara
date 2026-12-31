// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Raw S-expression parser for the EDN syntax.

use crate::lexer::{Comment, Token, tokenize, tokenize_with_comments};
use crate::span::{Diagnostic, FixKind, Span, Spanned};

/// Untyped S-expression tree produced directly from tokens.
#[derive(Debug, Clone, PartialEq)]
pub enum SExpr {
    Nil,
    Bool(bool),
    Int(i64),
    BigInt(String),
    Float(f64),
    Str(String),
    Regex(String),
    Keyword(String),
    Symbol(String),
    List(Vec<Spanned<SExpr>>),
    Vector(Vec<Spanned<SExpr>>),
    Map(Vec<(Spanned<SExpr>, Spanned<SExpr>)>),
    Set(Vec<Spanned<SExpr>>),
    Quote(Box<Spanned<SExpr>>),
}

impl SExpr {
    pub fn kind_name(&self) -> &'static str {
        match self {
            SExpr::Nil => "nil",
            SExpr::Bool(_) => "boolean",
            SExpr::Int(_) | SExpr::BigInt(_) => "integer",
            SExpr::Float(_) => "float",
            SExpr::Str(_) => "string",
            SExpr::Regex(_) => "regex",
            SExpr::Keyword(_) => "keyword",
            SExpr::Symbol(_) => "symbol",
            SExpr::List(_) => "list",
            SExpr::Vector(_) => "vector",
            SExpr::Map(_) => "map",
            SExpr::Set(_) => "set",
            SExpr::Quote(_) => "quote",
        }
    }
}

/// How an atom is written, for a message that names it; `None` for a form that is not one.
fn atom_text(expr: &SExpr) -> Option<String> {
    Some(match expr {
        SExpr::Nil => "nil".to_string(),
        SExpr::Bool(b) => b.to_string(),
        SExpr::Int(n) => n.to_string(),
        SExpr::BigInt(digits) => digits.clone(),
        SExpr::Keyword(k) => format!(":{k}"),
        SExpr::Symbol(name) => name.clone(),
        SExpr::Str(text) => format!("{text:?}"),
        _ => return None,
    })
}

/// Parse a source string containing exactly one top-level S-expression.
pub fn parse_single_sexpr(src: &str) -> Result<Spanned<SExpr>, Diagnostic> {
    let tokens = tokenize(src)?;
    let mut parser = SExprParser::new(tokens);
    let first = parser.parse_one()?.ok_or_else(|| {
        Diagnostic::error("L005", "There is no expression here", Span::new(0, 0, 1, 1))
            .with_hint("write the expression")
    })?;
    if let Some(extra) = parser.peek() {
        // A closing delimiter left over closes nothing: say that of it.
        if matches!(extra.node, Token::RParen | Token::RBracket | Token::RBrace) {
            parser.parse_one()?;
        }
        let extra = parser.peek().map(|t| t.span).unwrap_or_default();
        return Err(Diagnostic::error(
            "L005",
            "Only one expression is expected here, and another follows it",
            extra,
        )
        .with_hint("remove what follows the expression, or put both inside one form"));
    }
    Ok(first)
}

/// Parse a source string containing one or more top-level S-expressions (e.g. a `.rt` file).
pub fn parse_many_sexprs(src: &str) -> Result<Vec<Spanned<SExpr>>, Diagnostic> {
    parse_many_sexprs_with_comments(src).map(|(forms, _)| forms)
}

/// [`parse_many_sexprs`], also returning the source's `;` comments in source order.
pub fn parse_many_sexprs_with_comments(
    src: &str,
) -> Result<(Vec<Spanned<SExpr>>, Vec<Comment>), Diagnostic> {
    let (tokens, comments) = tokenize_with_comments(src)?;
    let forms = parse_forms(tokens)?;
    Ok((forms, comments))
}

/// Recovery S-expression parser: parses as many forms as possible, collecting multiple reader
/// diagnostics (`L005`, `L006`, `L010`, `L011`) instead of stopping at the first error.
pub fn parse_many_sexprs_recover(
    src: &str,
) -> (Vec<Spanned<SExpr>>, Vec<Comment>, Vec<Diagnostic>) {
    let (tokens, comments) = match tokenize_with_comments(src) {
        Ok(pair) => pair,
        Err(diag) => return (Vec::new(), Vec::new(), vec![diag]),
    };
    let mut parser = SExprParser::new(tokens);
    let mut forms = Vec::new();
    let mut diagnostics = Vec::new();
    while parser.peek().is_some() {
        let before = parser.pos;
        match parser.parse_one_recover(&mut diagnostics) {
            Some(form) => forms.push(form),
            None => {
                if parser.pos == before {
                    parser.bump();
                }
            }
        }
    }
    if forms.is_empty() && diagnostics.is_empty() {
        diagnostics.push(
            Diagnostic::error("L005", "The source is empty", Span::new(0, 0, 1, 1))
                .with_hint("a workflow starts with `(ns ...)` and has a `(defn run ...)`"),
        );
    }
    (forms, comments, diagnostics)
}

fn parse_forms(tokens: Vec<Spanned<Token>>) -> Result<Vec<Spanned<SExpr>>, Diagnostic> {
    let mut parser = SExprParser::new(tokens);
    let mut forms = Vec::new();
    while let Some(form) = parser.parse_one()? {
        forms.push(form);
    }
    if forms.is_empty() {
        return Err(
            Diagnostic::error("L005", "The source is empty", Span::new(0, 0, 1, 1))
                .with_hint("a workflow starts with `(ns ...)` and has a `(defn run ...)`"),
        );
    }
    Ok(forms)
}

/// Call `f(enclosing, children)` for every collection form in `forms` (and for the top level, with
/// `enclosing = None`), with its child forms in source order. Map entries are flattened to
/// `key, value, key, value, …` and a quote's child is its quoted form.
pub fn for_each_collection<'a>(
    forms: &'a [Spanned<SExpr>],
    f: &mut impl FnMut(Option<Span>, &[&'a Spanned<SExpr>]),
) {
    let top: Vec<&Spanned<SExpr>> = forms.iter().collect();
    f(None, &top);
    for form in forms {
        visit_collections(form, f);
    }
}

fn visit_collections<'a>(
    form: &'a Spanned<SExpr>,
    f: &mut impl FnMut(Option<Span>, &[&'a Spanned<SExpr>]),
) {
    let children: Vec<&Spanned<SExpr>> = match &form.node {
        SExpr::List(items) | SExpr::Vector(items) | SExpr::Set(items) => items.iter().collect(),
        SExpr::Map(entries) => entries.iter().flat_map(|(k, v)| [k, v]).collect(),
        SExpr::Quote(inner) => vec![inner.as_ref()],
        _ => return,
    };
    f(Some(form.span), &children);
    for child in children {
        visit_collections(child, f);
    }
}

const MAX_NESTING_DEPTH: usize = 64;
const MAX_ANON_FN_PARAMS: usize = 64;

struct SExprParser {
    tokens: Vec<Spanned<Token>>,
    pos: usize,
    in_anon_fn: bool,
    depth: usize,
}

impl SExprParser {
    fn new(tokens: Vec<Spanned<Token>>) -> Self {
        Self {
            tokens,
            pos: 0,
            in_anon_fn: false,
            depth: 0,
        }
    }

    fn peek(&self) -> Option<&Spanned<Token>> {
        self.tokens.get(self.pos)
    }

    fn bump(&mut self) -> Option<Spanned<Token>> {
        let tok = self.tokens.get(self.pos)?.clone();
        self.pos += 1;
        Some(tok)
    }

    fn parse_one(&mut self) -> Result<Option<Spanned<SExpr>>, Diagnostic> {
        let Some(tok) = self.bump() else {
            return Ok(None);
        };
        let span = tok.span;
        if self.depth >= MAX_NESTING_DEPTH {
            return Err(Diagnostic::error(
                "L005",
                "expression nesting exceeds maximum depth",
                span,
            ));
        }
        self.depth += 1;
        let result = self.parse_token(tok);
        self.depth -= 1;
        result.map(Some)
    }

    fn parse_token(&mut self, tok: Spanned<Token>) -> Result<Spanned<SExpr>, Diagnostic> {
        let span = tok.span;
        let expr = match tok.node {
            Token::Nil => Spanned::new(SExpr::Nil, span),
            Token::Bool(b) => Spanned::new(SExpr::Bool(b), span),
            Token::Int(n) => Spanned::new(SExpr::Int(n), span),
            Token::BigInt(s) => Spanned::new(SExpr::BigInt(s), span),
            Token::Float(n) => Spanned::new(SExpr::Float(n), span),
            Token::Str(s) => Spanned::new(SExpr::Str(s), span),
            Token::Regex(r) => Spanned::new(SExpr::Regex(r), span),
            Token::Keyword(k) => Spanned::new(SExpr::Keyword(k), span),
            Token::Symbol(s) => Spanned::new(SExpr::Symbol(s), span),
            Token::AnonFnStart => {
                if self.in_anon_fn {
                    return Err(Diagnostic::error(
                        "L010",
                        "nested anonymous function shorthand `#(...)` is not allowed",
                        span,
                    )
                    .with_hint("replace the inner `#(...)` with an explicit `(fn [x] ...)`"));
                }
                self.in_anon_fn = true;
                let parsed = self.parse_delimited(Token::RParen, span, "#(", ")");
                self.in_anon_fn = false;
                let (items, end_span) = parsed?;
                let full_span = span.merge(end_span);
                if items.is_empty() {
                    return Err(Diagnostic::error(
                        "L011",
                        "empty anonymous function `#()` is not a valid expression",
                        full_span,
                    ));
                }
                expand_anon_fn(items, full_span)?
            }
            Token::Quote => {
                let inner = self.parse_one()?.ok_or_else(|| {
                    Diagnostic::error("L005", "expected a form after quote `'`", span)
                })?;
                let full_span = span.merge(inner.span);
                Spanned::new(SExpr::Quote(Box::new(inner)), full_span)
            }
            // `@x` reads as `(deref x)`.
            Token::Deref => {
                let form = self
                    .parse_one()?
                    .ok_or_else(|| Diagnostic::error("L005", "expected a form after `@`", span))?;
                let full_span = span.merge(form.span);
                Spanned::new(
                    SExpr::List(vec![
                        Spanned::new(SExpr::Symbol("deref".to_string()), span),
                        form,
                    ]),
                    full_span,
                )
            }
            // `^{...} form` reads as `(^ {...} form)`. The parser decides which forms take metadata.
            Token::Meta => {
                let meta = self.parse_one()?.ok_or_else(|| {
                    Diagnostic::error("L005", "expected metadata after `^`", span)
                })?;
                let form = self.parse_one()?.ok_or_else(|| {
                    Diagnostic::error("L005", "expected a form after its metadata", meta.span)
                })?;
                let full_span = span.merge(form.span);
                Spanned::new(
                    SExpr::List(vec![
                        Spanned::new(SExpr::Symbol("^".to_string()), span),
                        meta,
                        form,
                    ]),
                    full_span,
                )
            }
            Token::LParen => {
                let (items, end_span) = self.parse_delimited(Token::RParen, span, "(", ")")?;
                Spanned::new(SExpr::List(items), span.merge(end_span))
            }
            Token::LBracket => {
                let (items, end_span) = self.parse_delimited(Token::RBracket, span, "[", "]")?;
                Spanned::new(SExpr::Vector(items), span.merge(end_span))
            }
            Token::LBrace => {
                let (items, end_span) = self.parse_delimited(Token::RBrace, span, "{", "}")?;
                if items.len() % 2 != 0 {
                    let last = items.last();
                    let key = last.and_then(|i| atom_text(&i.node));
                    let message = match &key {
                        Some(key) => format!("The key `{key}` has no value in this map"),
                        None => "The last key in this map has no value".to_string(),
                    };
                    let mut diagnostic =
                        Diagnostic::error("L006", message, last.map(|i| i.span).unwrap_or(span))
                            .with_hint("give the key a value after it, or remove the key")
                            .with_fix(FixKind::CompleteMap);
                    if let Some(key) = key {
                        diagnostic = diagnostic.with_param("key", key);
                    }
                    return Err(diagnostic);
                }
                let mut pairs = Vec::with_capacity(items.len() / 2);
                let mut iter = items.into_iter();
                while let (Some(k), Some(v)) = (iter.next(), iter.next()) {
                    pairs.push((k, v));
                }
                Spanned::new(SExpr::Map(pairs), span.merge(end_span))
            }
            Token::HashLBrace => {
                let (items, end_span) = self.parse_delimited(Token::RBrace, span, "#{", "}")?;
                Spanned::new(SExpr::Set(items), span.merge(end_span))
            }
            Token::RParen | Token::RBracket | Token::RBrace => {
                let found = match tok.node {
                    Token::RParen => ")",
                    Token::RBracket => "]",
                    _ => "}",
                };
                return Err(Diagnostic::error(
                    "L005",
                    format!("This `{found}` closes nothing that was opened"),
                    span,
                )
                .with_hint("remove it, or add the opening one it was meant to close")
                .with_param("found", found)
                .with_fix(FixKind::RemoveDelimiter));
            }
        };
        Ok(expr)
    }

    fn parse_delimited(
        &mut self,
        closing: Token,
        open_span: Span,
        open: &str,
        close: &str,
    ) -> Result<(Vec<Spanned<SExpr>>, Span), Diagnostic> {
        let mut items = Vec::new();
        loop {
            match self.peek() {
                None => {
                    return Err(Diagnostic::error(
                        "L005",
                        format!("This `{open}` is never closed"),
                        open_span,
                    )
                    .with_hint(format!("add `{close}` where what it opens ends"))
                    .with_param("open", open)
                    .with_param("close", close)
                    .with_fix(FixKind::CloseForm));
                }
                Some(tok) if tok.node == closing => {
                    let end = self.bump().unwrap().span;
                    return Ok((items, end));
                }
                Some(_) => {
                    if let Some(expr) = self.parse_one()? {
                        items.push(expr);
                    }
                }
            }
        }
    }

    fn parse_one_recover(&mut self, diagnostics: &mut Vec<Diagnostic>) -> Option<Spanned<SExpr>> {
        let tok = self.bump()?;
        let span = tok.span;
        if self.depth >= MAX_NESTING_DEPTH {
            diagnostics.push(Diagnostic::error(
                "L005",
                "expression nesting exceeds maximum depth",
                span,
            ));
            return None;
        }
        self.depth += 1;
        let out = self.parse_token_recover(tok, diagnostics);
        self.depth -= 1;
        out
    }

    fn parse_token_recover(
        &mut self,
        tok: Spanned<Token>,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Option<Spanned<SExpr>> {
        let span = tok.span;
        let expr = match tok.node {
            Token::Nil => Spanned::new(SExpr::Nil, span),
            Token::Bool(b) => Spanned::new(SExpr::Bool(b), span),
            Token::Int(n) => Spanned::new(SExpr::Int(n), span),
            Token::BigInt(s) => Spanned::new(SExpr::BigInt(s), span),
            Token::Float(n) => Spanned::new(SExpr::Float(n), span),
            Token::Str(s) => Spanned::new(SExpr::Str(s), span),
            Token::Regex(r) => Spanned::new(SExpr::Regex(r), span),
            Token::Keyword(k) => Spanned::new(SExpr::Keyword(k), span),
            Token::Symbol(s) => Spanned::new(SExpr::Symbol(s), span),
            Token::AnonFnStart => {
                if self.in_anon_fn {
                    diagnostics.push(
                        Diagnostic::error(
                            "L010",
                            "nested anonymous function shorthand `#(...)` is not allowed",
                            span,
                        )
                        .with_hint("replace the inner `#(...)` with an explicit `(fn [x] ...)`"),
                    );
                    let _ =
                        self.parse_delimited_recover(Token::RParen, span, "#(", ")", diagnostics);
                    return Some(Spanned::new(SExpr::Nil, span));
                }
                self.in_anon_fn = true;
                let (items, end_span) =
                    self.parse_delimited_recover(Token::RParen, span, "#(", ")", diagnostics);
                self.in_anon_fn = false;
                let full_span = span.merge(end_span);
                if items.is_empty() {
                    diagnostics.push(Diagnostic::error(
                        "L011",
                        "empty anonymous function `#()` is not a valid expression",
                        full_span,
                    ));
                    Spanned::new(SExpr::Nil, full_span)
                } else {
                    match expand_anon_fn(items, full_span) {
                        Ok(expanded) => expanded,
                        Err(d) => {
                            diagnostics.push(d);
                            Spanned::new(SExpr::Nil, full_span)
                        }
                    }
                }
            }
            Token::Quote => {
                let Some(inner) = self.parse_one_recover(diagnostics) else {
                    diagnostics.push(Diagnostic::error(
                        "L005",
                        "expected a form after quote `'`",
                        span,
                    ));
                    return Some(Spanned::new(SExpr::Nil, span));
                };
                let full_span = span.merge(inner.span);
                Spanned::new(SExpr::Quote(Box::new(inner)), full_span)
            }
            Token::Deref => {
                let Some(form) = self.parse_one_recover(diagnostics) else {
                    diagnostics.push(Diagnostic::error("L005", "expected a form after `@`", span));
                    return Some(Spanned::new(SExpr::Nil, span));
                };
                let full_span = span.merge(form.span);
                Spanned::new(
                    SExpr::List(vec![
                        Spanned::new(SExpr::Symbol("deref".to_string()), span),
                        form,
                    ]),
                    full_span,
                )
            }
            Token::Meta => {
                let Some(meta) = self.parse_one_recover(diagnostics) else {
                    diagnostics.push(Diagnostic::error(
                        "L005",
                        "expected metadata after `^`",
                        span,
                    ));
                    return Some(Spanned::new(SExpr::Nil, span));
                };
                let Some(form) = self.parse_one_recover(diagnostics) else {
                    diagnostics.push(Diagnostic::error(
                        "L005",
                        "expected a form after its metadata",
                        meta.span,
                    ));
                    return Some(Spanned::new(SExpr::Nil, span.merge(meta.span)));
                };
                let full_span = span.merge(form.span);
                Spanned::new(
                    SExpr::List(vec![
                        Spanned::new(SExpr::Symbol("^".to_string()), span),
                        meta,
                        form,
                    ]),
                    full_span,
                )
            }
            Token::LParen => {
                let (items, end_span) =
                    self.parse_delimited_recover(Token::RParen, span, "(", ")", diagnostics);
                Spanned::new(SExpr::List(items), span.merge(end_span))
            }
            Token::LBracket => {
                let (items, end_span) =
                    self.parse_delimited_recover(Token::RBracket, span, "[", "]", diagnostics);
                Spanned::new(SExpr::Vector(items), span.merge(end_span))
            }
            Token::LBrace => {
                let (mut items, end_span) =
                    self.parse_delimited_recover(Token::RBrace, span, "{", "}", diagnostics);
                if items.len() % 2 != 0 {
                    let last = items.last();
                    let key = last.and_then(|i| atom_text(&i.node));
                    let message = match &key {
                        Some(key) => format!("The key `{key}` has no value in this map"),
                        None => "The last key in this map has no value".to_string(),
                    };
                    let last_span = last.map(|i| i.span).unwrap_or(span);
                    let mut diagnostic = Diagnostic::error("L006", message, last_span)
                        .with_hint("give the key a value after it, or remove the key")
                        .with_fix(FixKind::CompleteMap);
                    if let Some(key) = key {
                        diagnostic = diagnostic.with_param("key", key);
                    }
                    diagnostics.push(diagnostic);
                    items.push(Spanned::new(SExpr::Nil, last_span));
                }
                let mut pairs = Vec::with_capacity(items.len() / 2);
                let mut iter = items.into_iter();
                while let (Some(k), Some(v)) = (iter.next(), iter.next()) {
                    pairs.push((k, v));
                }
                Spanned::new(SExpr::Map(pairs), span.merge(end_span))
            }
            Token::HashLBrace => {
                let (items, end_span) =
                    self.parse_delimited_recover(Token::RBrace, span, "#{", "}", diagnostics);
                Spanned::new(SExpr::Set(items), span.merge(end_span))
            }
            Token::RParen | Token::RBracket | Token::RBrace => {
                let found = match tok.node {
                    Token::RParen => ")",
                    Token::RBracket => "]",
                    _ => "}",
                };
                diagnostics.push(
                    Diagnostic::error(
                        "L005",
                        format!("This `{found}` closes nothing that was opened"),
                        span,
                    )
                    .with_hint("remove it, or add the opening one it was meant to close")
                    .with_param("found", found)
                    .with_fix(FixKind::RemoveDelimiter),
                );
                return None;
            }
        };
        Some(expr)
    }

    fn parse_delimited_recover(
        &mut self,
        closing: Token,
        open_span: Span,
        open: &str,
        close: &str,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> (Vec<Spanned<SExpr>>, Span) {
        let mut items = Vec::new();
        let mut last_span = open_span;
        loop {
            match self.peek() {
                None => {
                    diagnostics.push(
                        Diagnostic::error(
                            "L005",
                            format!("This `{open}` is never closed"),
                            open_span,
                        )
                        .with_hint(format!("add `{close}` where what it opens ends"))
                        .with_param("open", open)
                        .with_param("close", close)
                        .with_fix(FixKind::CloseForm),
                    );
                    return (items, last_span);
                }
                Some(tok) if tok.node == closing => {
                    let end = self.bump().unwrap().span;
                    return (items, end);
                }
                // Mismatched closer (e.g. `]` when expecting `)` or `)` when expecting `]`):
                // report unclosed inner form without consuming the outer closer so the parent
                // form can still close cleanly.
                Some(tok)
                    if matches!(tok.node, Token::RParen | Token::RBracket | Token::RBrace) =>
                {
                    diagnostics.push(
                        Diagnostic::error(
                            "L005",
                            format!("This `{open}` is never closed"),
                            open_span,
                        )
                        .with_hint(format!("add `{close}` where what it opens ends"))
                        .with_param("open", open)
                        .with_param("close", close)
                        .with_fix(FixKind::CloseForm),
                    );
                    return (items, last_span);
                }
                Some(_) => {
                    let before = self.pos;
                    if let Some(expr) = self.parse_one_recover(diagnostics) {
                        last_span = expr.span;
                        items.push(expr);
                    } else if self.pos == before {
                        self.bump();
                    }
                }
            }
        }
    }
}

/// Expand `#(...)` reader syntax into `(fn [p1 ... pN] (...))`.
fn expand_anon_fn(
    mut body_items: Vec<Spanned<SExpr>>,
    span: Span,
) -> Result<Spanned<SExpr>, Diagnostic> {
    let mut max_param: usize = 0;
    let mut used_syms = std::collections::HashSet::new();
    for item in &body_items {
        scan_anon_fn_placeholders(item, &mut max_param, &mut used_syms)?;
    }

    let mut param_names = Vec::with_capacity(max_param);
    for idx in 1..=max_param {
        let mut candidate = format!("p{idx}");
        let mut suffix = 1usize;
        while used_syms.contains(&candidate) {
            candidate = format!("p{idx}_{suffix}");
            suffix += 1;
        }
        used_syms.insert(candidate.clone());
        param_names.push(candidate);
    }

    if max_param > 0 {
        for item in &mut body_items {
            replace_anon_fn_placeholders(item, &param_names);
        }
    }

    let params_vec = Spanned::new(
        SExpr::Vector(
            param_names
                .into_iter()
                .map(|name| Spanned::new(SExpr::Symbol(name), span))
                .collect(),
        ),
        span,
    );
    let call_body = Spanned::new(SExpr::List(body_items), span);
    Ok(Spanned::new(
        SExpr::List(vec![
            Spanned::new(SExpr::Symbol("fn".to_string()), span),
            params_vec,
            call_body,
        ]),
        span,
    ))
}

fn parse_anon_placeholder(sym: &str, span: Span) -> Result<Option<usize>, Diagnostic> {
    if sym == "%" {
        return Ok(Some(1));
    }
    let Some(rest) = sym.strip_prefix('%') else {
        return Ok(None);
    };
    if rest == "&" {
        return Err(Diagnostic::error(
            "L010",
            "variadic rest parameter `%&` in `#(...)` is not supported",
            span,
        )
        .with_hint(
            "use fixed positional parameters `%`, `%1`, `%2`, or explicit `(fn [...] ...)`",
        ));
    }
    if rest.is_empty() || rest.starts_with('0') || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Diagnostic::error(
            "L005",
            format!("invalid `#(...)` parameter placeholder `{sym}`"),
            span,
        )
        .with_hint("use `%` or `%1`, `%2`, ... inside `#(...)`"));
    }
    match rest.parse::<usize>() {
        Ok(n) if n > MAX_ANON_FN_PARAMS => Err(Diagnostic::error(
            "L010",
            format!(
                "`#(...)` parameter placeholder `{sym}` exceeds maximum of {MAX_ANON_FN_PARAMS} parameters"
            ),
            span,
        )
        .with_hint("use explicit `(fn [...] ...)` or pass a map")),
        Ok(n) if n >= 1 => Ok(Some(n)),
        _ => Err(Diagnostic::error(
            "L005",
            format!("invalid `#(...)` parameter placeholder `{sym}`"),
            span,
        )
        .with_hint("use `%` or `%1`, `%2`, ... inside `#(...)`")),
    }
}

fn scan_anon_fn_placeholders(
    sexpr: &Spanned<SExpr>,
    max_param: &mut usize,
    used_syms: &mut std::collections::HashSet<String>,
) -> Result<(), Diagnostic> {
    match &sexpr.node {
        SExpr::Symbol(s) => {
            if let Some(n) = parse_anon_placeholder(s, sexpr.span)? {
                *max_param = (*max_param).max(n);
            } else {
                used_syms.insert(s.clone());
            }
        }
        SExpr::List(items) | SExpr::Vector(items) | SExpr::Set(items) => {
            for item in items {
                scan_anon_fn_placeholders(item, max_param, used_syms)?;
            }
        }
        SExpr::Map(entries) => {
            for (k, v) in entries {
                scan_anon_fn_placeholders(k, max_param, used_syms)?;
                scan_anon_fn_placeholders(v, max_param, used_syms)?;
            }
        }
        SExpr::Quote(_)
        | SExpr::Nil
        | SExpr::Bool(_)
        | SExpr::Int(_)
        | SExpr::BigInt(_)
        | SExpr::Float(_)
        | SExpr::Str(_)
        | SExpr::Regex(_)
        | SExpr::Keyword(_) => {}
    }
    Ok(())
}

fn replace_anon_fn_placeholders(sexpr: &mut Spanned<SExpr>, param_names: &[String]) {
    match &mut sexpr.node {
        SExpr::Symbol(s) => {
            if s == "%" {
                *s = param_names[0].clone();
            } else if let Some(rest) = s.strip_prefix('%')
                && !rest.is_empty()
                && !rest.starts_with('0')
                && rest.bytes().all(|b| b.is_ascii_digit())
                && let Ok(n) = rest.parse::<usize>()
                && n >= 1
                && n <= param_names.len()
            {
                *s = param_names[n - 1].clone();
            }
        }
        SExpr::List(items) | SExpr::Vector(items) | SExpr::Set(items) => {
            for item in items {
                replace_anon_fn_placeholders(item, param_names);
            }
        }
        SExpr::Map(entries) => {
            for (k, v) in entries {
                replace_anon_fn_placeholders(k, param_names);
                replace_anon_fn_placeholders(v, param_names);
            }
        }
        SExpr::Quote(_)
        | SExpr::Nil
        | SExpr::Bool(_)
        | SExpr::Int(_)
        | SExpr::BigInt(_)
        | SExpr::Float(_)
        | SExpr::Str(_)
        | SExpr::Regex(_)
        | SExpr::Keyword(_) => {}
    }
}

// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Raw S-expression parser for the EDN syntax.

use super::lexer::{Comment, Token, tokenize, tokenize_with_comments};
use super::span::{Diagnostic, Span, Spanned};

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

/// Parse a source string containing exactly one top-level S-expression.
pub fn parse_single_sexpr(src: &str) -> Result<Spanned<SExpr>, Diagnostic> {
    let tokens = tokenize(src)?;
    let mut parser = SExprParser::new(tokens);
    let first = parser.parse_one()?.ok_or_else(|| {
        Diagnostic::error(
            "L005",
            "expected an S-expression, found empty input",
            Span::new(0, 0, 1, 1),
        )
    })?;
    if let Some(extra) = parser.peek() {
        return Err(Diagnostic::error(
            "L005",
            "unexpected trailing tokens after top-level expression",
            extra.span,
        ));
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

fn parse_forms(tokens: Vec<Spanned<Token>>) -> Result<Vec<Spanned<SExpr>>, Diagnostic> {
    let mut parser = SExprParser::new(tokens);
    let mut forms = Vec::new();
    while let Some(form) = parser.parse_one()? {
        forms.push(form);
    }
    if forms.is_empty() {
        return Err(Diagnostic::error(
            "L005",
            "expected at least one top-level form, found empty input",
            Span::new(0, 0, 1, 1),
        ));
    }
    Ok(forms)
}

/// Call `f(enclosing, children)` for every collection form in `forms` (and for the top level, with
/// `enclosing = None`), with its child forms in source order. Map entries are flattened to
/// `key, value, key, value, …` and a quote's child is its quoted form.
pub(crate) fn for_each_collection<'a>(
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

struct SExprParser {
    tokens: Vec<Spanned<Token>>,
    pos: usize,
    in_anon_fn: bool,
}

impl SExprParser {
    fn new(tokens: Vec<Spanned<Token>>) -> Self {
        Self {
            tokens,
            pos: 0,
            in_anon_fn: false,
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
                let parsed = self.parse_delimited(Token::RParen, span, "anonymous function `#(`");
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
            // `^meta form` reads as `(^ meta form)`; `^:k` is `^{:k true}`. The parser decides
            // which forms take metadata.
            Token::Meta => {
                let meta = self.parse_one()?.ok_or_else(|| {
                    Diagnostic::error("L005", "expected metadata after `^`", span)
                })?;
                let meta = match meta.node {
                    SExpr::Keyword(_) => Spanned::new(
                        SExpr::Map(vec![(
                            meta.clone(),
                            Spanned::new(SExpr::Bool(true), meta.span),
                        )]),
                        meta.span,
                    ),
                    _ => meta,
                };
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
                let (items, end_span) = self.parse_delimited(Token::RParen, span, "list `(`")?;
                Spanned::new(SExpr::List(items), span.merge(end_span))
            }
            Token::LBracket => {
                let (items, end_span) =
                    self.parse_delimited(Token::RBracket, span, "vector `[`")?;
                Spanned::new(SExpr::Vector(items), span.merge(end_span))
            }
            Token::LBrace => {
                let (items, end_span) = self.parse_delimited(Token::RBrace, span, "map `{`")?;
                if items.len() % 2 != 0 {
                    let last_span = items.last().map(|i| i.span).unwrap_or(span);
                    return Err(Diagnostic::error(
                        "L006",
                        "map literal must contain an even number of forms (key/value pairs)",
                        last_span,
                    ));
                }
                let mut pairs = Vec::with_capacity(items.len() / 2);
                let mut iter = items.into_iter();
                while let (Some(k), Some(v)) = (iter.next(), iter.next()) {
                    pairs.push((k, v));
                }
                Spanned::new(SExpr::Map(pairs), span.merge(end_span))
            }
            Token::HashLBrace => {
                let (items, end_span) = self.parse_delimited(Token::RBrace, span, "set `#{`")?;
                Spanned::new(SExpr::Set(items), span.merge(end_span))
            }
            Token::RParen | Token::RBracket | Token::RBrace => {
                return Err(Diagnostic::error(
                    "L005",
                    "unexpected closing delimiter",
                    span,
                ));
            }
        };
        Ok(Some(expr))
    }

    fn parse_delimited(
        &mut self,
        closing: Token,
        open_span: Span,
        label: &str,
    ) -> Result<(Vec<Spanned<SExpr>>, Span), Diagnostic> {
        let mut items = Vec::new();
        loop {
            match self.peek() {
                None => {
                    return Err(Diagnostic::error(
                        "L005",
                        format!("unclosed {label}"),
                        open_span,
                    ));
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
    match rest.parse::<usize>() {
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
        SExpr::Quote(inner) => {
            scan_anon_fn_placeholders(inner, max_param, used_syms)?;
        }
        SExpr::Nil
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
        SExpr::Quote(inner) => replace_anon_fn_placeholders(inner, param_names),
        SExpr::Nil
        | SExpr::Bool(_)
        | SExpr::Int(_)
        | SExpr::BigInt(_)
        | SExpr::Float(_)
        | SExpr::Str(_)
        | SExpr::Regex(_)
        | SExpr::Keyword(_) => {}
    }
}

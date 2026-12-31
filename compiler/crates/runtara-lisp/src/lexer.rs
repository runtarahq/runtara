// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Zero-dependency EDN lexer with exact line/column spans.

use crate::span::{Diagnostic, Span, Spanned};

/// Token produced by the EDN lexer.
#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    /// Set literal opener `#{`.
    HashLBrace,
    /// Quote prefix `'`.
    Quote,
    /// Reader metadata prefix `^`: `^{:k v} form`.
    Meta,
    /// Deref prefix `@`: `@x` reads as `(deref x)`.
    Deref,
    /// Anonymous function reader macro `#(`.
    AnonFnStart,
    /// Regex literal `#"..."` (restricted to simple delimiters in `str/split`).
    Regex(String),
    Nil,
    Bool(bool),
    Int(i64),
    /// An integer literal beyond 64 bits, or one written with `N`: a `BigInt`, as written.
    BigInt(String),
    Float(f64),
    Str(String),
    Keyword(String),
    Symbol(String),
}

/// One `;` line comment: its span runs from the first `;` to the end of the line (the newline
/// excluded), and `text` is the line with the leading semicolons and one following space removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    pub span: Span,
    pub text: String,
    /// Whether only whitespace precedes the comment on its line.
    pub starts_line: bool,
}

thread_local! {
    static SPAN_BASE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Run `f` with every byte offset the lexer produces shifted by `base`.
///
/// UI edits parse fragments (an expression, a pattern) while the workflow they edit holds the
/// original source's spans, and a note is keyed by the byte offset of the construct it belongs to.
/// Shifting fragments past the end of the source keeps a new construct from sharing an offset
/// with an original one, so it never inherits a note, and lets the splicer tell new from old.
pub fn with_span_base<R>(base: usize, f: impl FnOnce() -> R) -> R {
    let prev = SPAN_BASE.with(|c| c.replace(base));
    let out = f();
    SPAN_BASE.with(|c| c.set(prev));
    out
}

pub fn span_base() -> usize {
    SPAN_BASE.with(std::cell::Cell::get)
}

/// Tokenize a Runtara Lisp source string.
pub fn tokenize(src: &str) -> Result<Vec<Spanned<Token>>, Diagnostic> {
    tokenize_with_comments(src).map(|(tokens, _)| tokens)
}

/// Tokenize a Runtara Lisp source string, also returning its `;` comments in source order.
pub fn tokenize_with_comments(
    src: &str,
) -> Result<(Vec<Spanned<Token>>, Vec<Comment>), Diagnostic> {
    let mut lexer = Lexer::new(src);
    let base = span_base();
    let shift = |span: Span| Span::new(span.start + base, span.end + base, span.line, span.col);
    match lexer.tokenize_all() {
        Ok(mut tokens) => {
            let mut comments = std::mem::take(&mut lexer.comments);
            if base != 0 {
                for t in &mut tokens {
                    t.span = shift(t.span);
                }
                for c in &mut comments {
                    c.span = shift(c.span);
                }
            }
            Ok((tokens, comments))
        }
        Err(mut d) => {
            if base != 0 {
                d.span = shift(d.span);
            }
            Err(d)
        }
    }
}

struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    col: usize,
    comments: Vec<Comment>,
    /// Whether anything but whitespace has been seen on the current line.
    line_has_code: bool,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
            col: 1,
            comments: Vec::new(),
            line_has_code: false,
        }
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn peek_next(&self) -> Option<char> {
        let mut iter = self.src[self.pos..].chars();
        iter.next()?;
        iter.next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.col = 1;
            self.line_has_code = false;
        } else {
            self.col += 1;
            if !ch.is_whitespace() && ch != ',' {
                self.line_has_code = true;
            }
        }
        Some(ch)
    }

    fn skip_ws_and_comments(&mut self) {
        while let Some(ch) = self.peek() {
            if ch.is_whitespace() || ch == ',' {
                self.bump();
            } else if ch == ';' {
                let starts_line = !self.line_has_code;
                let (start, line, col) = (self.pos, self.line, self.col);
                while let Some(c) = self.peek() {
                    if c == '\n' {
                        break;
                    }
                    self.bump();
                }
                let raw = &self.src[start..self.pos];
                let body = raw.trim_start_matches(';');
                let body = body.strip_prefix(' ').unwrap_or(body);
                let body = body.strip_suffix('\r').unwrap_or(body);
                let end = start + raw.trim_end_matches('\r').len();
                self.comments.push(Comment {
                    span: Span::new(start, end, line, col),
                    text: body.to_string(),
                    starts_line,
                });
            } else {
                break;
            }
        }
    }

    fn tokenize_all(&mut self) -> Result<Vec<Spanned<Token>>, Diagnostic> {
        let mut tokens = Vec::new();
        loop {
            self.skip_ws_and_comments();
            let Some(ch) = self.peek() else {
                break;
            };
            let start = self.pos;
            let line = self.line;
            let col = self.col;

            match ch {
                '(' => {
                    self.bump();
                    tokens.push(Spanned::new(
                        Token::LParen,
                        Span::new(start, self.pos, line, col),
                    ));
                }
                ')' => {
                    self.bump();
                    tokens.push(Spanned::new(
                        Token::RParen,
                        Span::new(start, self.pos, line, col),
                    ));
                }
                '[' => {
                    self.bump();
                    tokens.push(Spanned::new(
                        Token::LBracket,
                        Span::new(start, self.pos, line, col),
                    ));
                }
                ']' => {
                    self.bump();
                    tokens.push(Spanned::new(
                        Token::RBracket,
                        Span::new(start, self.pos, line, col),
                    ));
                }
                '{' => {
                    self.bump();
                    tokens.push(Spanned::new(
                        Token::LBrace,
                        Span::new(start, self.pos, line, col),
                    ));
                }
                '}' => {
                    self.bump();
                    tokens.push(Spanned::new(
                        Token::RBrace,
                        Span::new(start, self.pos, line, col),
                    ));
                }
                '"' => {
                    let s = self.read_string(start, line, col)?;
                    tokens.push(Spanned::new(
                        Token::Str(s),
                        Span::new(start, self.pos, line, col),
                    ));
                }
                ':' => {
                    let kw = self.read_keyword(start, line, col)?;
                    tokens.push(Spanned::new(
                        Token::Keyword(kw),
                        Span::new(start, self.pos, line, col),
                    ));
                }
                '#' => {
                    self.bump();
                    if self.peek() == Some('(') {
                        self.bump();
                        tokens.push(Spanned::new(
                            Token::AnonFnStart,
                            Span::new(start, self.pos, line, col),
                        ));
                    } else if self.peek() == Some('{') {
                        self.bump();
                        tokens.push(Spanned::new(
                            Token::HashLBrace,
                            Span::new(start, self.pos, line, col),
                        ));
                    } else if self.peek() == Some('"') {
                        let pat = self.read_regex(start, line, col)?;
                        tokens.push(Spanned::new(
                            Token::Regex(pat),
                            Span::new(start, self.pos, line, col),
                        ));
                    } else {
                        return Err(Diagnostic::error(
                            "L001",
                            "unsupported reader macro `#`",
                            Span::new(start, self.pos, line, col),
                        )
                        .with_hint("Runtara Lisp supports standard EDN literals, maps, vectors, sets `#{...}`, `#(...)`, `str/split` `#\"...\"` delimiters, and lists"));
                    }
                }
                '\'' => {
                    self.bump();
                    tokens.push(Spanned::new(
                        Token::Quote,
                        Span::new(start, self.pos, line, col),
                    ));
                }
                '^' => {
                    self.bump();
                    tokens.push(Spanned::new(
                        Token::Meta,
                        Span::new(start, self.pos, line, col),
                    ));
                }
                '@' => {
                    self.bump();
                    tokens.push(Spanned::new(
                        Token::Deref,
                        Span::new(start, self.pos, line, col),
                    ));
                }
                '`' | '~' => {
                    self.bump();
                    return Err(Diagnostic::error(
                        "L001",
                        format!("unsupported reader syntax `{ch}`"),
                        Span::new(start, self.pos, line, col),
                    )
                    .with_hint("syntax-quote and unquote are not part of the language"));
                }
                _ => {
                    let tok = self.read_atom(start, line, col)?;
                    tokens.push(Spanned::new(tok, Span::new(start, self.pos, line, col)));
                }
            }
        }
        Ok(tokens)
    }

    fn read_string(&mut self, start: usize, line: usize, col: usize) -> Result<String, Diagnostic> {
        self.bump(); // opening quote
        let mut out = String::new();
        while let Some(ch) = self.bump() {
            match ch {
                '"' => return Ok(out),
                '\\' => {
                    let esc_start = self.pos;
                    let esc_line = self.line;
                    let esc_col = self.col;
                    let Some(esc) = self.bump() else {
                        return Err(Diagnostic::error(
                            "L002",
                            "unterminated string escape",
                            Span::new(start, self.pos, line, col),
                        ));
                    };
                    match esc {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let hex_start = self.pos;
                            for _ in 0..4 {
                                if self.bump().is_none() {
                                    return Err(Diagnostic::error(
                                        "L002",
                                        "incomplete \\uXXXX unicode escape",
                                        Span::new(esc_start, self.pos, esc_line, esc_col),
                                    ));
                                }
                            }
                            let hex = &self.src[hex_start..self.pos];
                            let code = u32::from_str_radix(hex, 16).map_err(|_| {
                                Diagnostic::error(
                                    "L002",
                                    format!("invalid unicode escape `\\u{hex}`"),
                                    Span::new(esc_start, self.pos, esc_line, esc_col),
                                )
                            })?;
                            let decoded = char::from_u32(code).ok_or_else(|| {
                                Diagnostic::error(
                                    "L002",
                                    format!("invalid unicode scalar value `\\u{hex}`"),
                                    Span::new(esc_start, self.pos, esc_line, esc_col),
                                )
                            })?;
                            out.push(decoded);
                        }
                        other => {
                            return Err(Diagnostic::error(
                                "L002",
                                format!("unknown string escape `\\{other}`"),
                                Span::new(esc_start, self.pos, esc_line, esc_col),
                            ));
                        }
                    }
                }
                c => out.push(c),
            }
        }
        Err(Diagnostic::error(
            "L002",
            "unterminated string literal",
            Span::new(start, self.pos, line, col),
        ))
    }

    fn read_regex(&mut self, start: usize, line: usize, col: usize) -> Result<String, Diagnostic> {
        self.bump(); // opening quote after '#'
        let mut out = String::new();
        while let Some(ch) = self.bump() {
            match ch {
                '"' => return Ok(out),
                '\\' => {
                    let Some(esc) = self.bump() else {
                        return Err(Diagnostic::error(
                            "L002",
                            "unterminated regex literal escape",
                            Span::new(start, self.pos, line, col),
                        ));
                    };
                    if esc == '"' {
                        out.push('"');
                    } else {
                        out.push('\\');
                        out.push(esc);
                    }
                }
                c => out.push(c),
            }
        }
        Err(Diagnostic::error(
            "L002",
            "unterminated regex literal `#\"`",
            Span::new(start, self.pos, line, col),
        ))
    }

    fn read_keyword(
        &mut self,
        start: usize,
        line: usize,
        col: usize,
    ) -> Result<String, Diagnostic> {
        self.bump(); // leading ':'
        let name_start = self.pos;
        while let Some(ch) = self.peek() {
            if is_atom_delimiter(ch) {
                break;
            }
            self.bump();
        }
        let name = &self.src[name_start..self.pos];
        if name.is_empty() {
            return Err(Diagnostic::error(
                "L003",
                "empty keyword `:`",
                Span::new(start, self.pos, line, col),
            ));
        }
        if name.starts_with(':') {
            return Err(Diagnostic::error(
                "L003",
                format!("namespaced keyword `:{name}` is not supported"),
                Span::new(start, self.pos, line, col),
            )
            .with_hint("use a plain single-colon keyword like `:status`"));
        }
        if name.contains(':') {
            return Err(Diagnostic::error(
                "L003",
                format!("malformed keyword `:{name}` cannot contain `:`"),
                Span::new(start, self.pos, line, col),
            )
            .with_hint("use a plain single-colon keyword like `:status`"));
        }
        Ok(name.to_string())
    }

    fn read_atom(&mut self, start: usize, line: usize, col: usize) -> Result<Token, Diagnostic> {
        let is_number_start = match self.peek() {
            Some(c) if c.is_ascii_digit() => true,
            Some('-') | Some('+') => self.peek_next().is_some_and(|n| n.is_ascii_digit()),
            _ => false,
        };

        while let Some(ch) = self.peek() {
            if is_atom_delimiter(ch) {
                break;
            }
            self.bump();
        }
        let raw = &self.src[start..self.pos];

        if is_number_start {
            if raw.contains('_') {
                return Err(Diagnostic::error(
                    "L004",
                    format!("underscores are not allowed in EDN numbers (`{raw}`)"),
                    Span::new(start, self.pos, line, col),
                )
                .with_hint(format!("write `{}`", raw.replace('_', ""))));
            }
            if raw.contains('.') || raw.contains('e') || raw.contains('E') {
                let n = raw.parse::<f64>().map_err(|_| {
                    Diagnostic::error(
                        "L004",
                        format!("invalid floating-point literal `{raw}`"),
                        Span::new(start, self.pos, line, col),
                    )
                })?;
                if !n.is_finite() {
                    return Err(Diagnostic::error(
                        "L004",
                        format!("non-finite floating-point literal `{raw}`"),
                        Span::new(start, self.pos, line, col),
                    ));
                }
                return Ok(Token::Float(n));
            }
            let digits = raw.strip_suffix('N').unwrap_or(raw);
            let unsigned = digits.strip_prefix(['+', '-']).unwrap_or(digits);
            let all_digits = !unsigned.is_empty() && unsigned.bytes().all(|b| b.is_ascii_digit());
            if all_digits && (raw.ends_with('N') || digits.parse::<i64>().is_err()) {
                return Ok(Token::BigInt(raw.to_string()));
            }
            let n = raw.parse::<i64>().map_err(|_| {
                Diagnostic::error(
                    "L004",
                    format!("invalid integer literal `{raw}`"),
                    Span::new(start, self.pos, line, col),
                )
            })?;
            return Ok(Token::Int(n));
        }

        // Check for stray characters not allowed in identifiers/symbols
        let _ = self.bytes;
        Ok(match raw {
            "nil" => Token::Nil,
            "true" => Token::Bool(true),
            "false" => Token::Bool(false),
            _ => Token::Symbol(raw.to_string()),
        })
    }
}

fn is_atom_delimiter(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            ',' | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '"'
                | ';'
                | '\''
                | '^'
                | '@'
                | '#'
                | '`'
                | '~'
        )
}

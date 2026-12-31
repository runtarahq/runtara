// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `runtara.string` functions that take a pattern: `str/split` and
//! `str/replace`.

use crate::error::OpError;
use crate::value::{RValue, as_i64};

fn str_arg<'a>(
    v: &'a RValue,
    op: &'static str,
    expected: &'static str,
) -> Result<&'a str, OpError> {
    match v {
        RValue::Str(s) => Ok(s),
        other => Err(OpError::TypeError {
            op,
            expected,
            got: other.type_name(),
        }),
    }
}

fn strings(parts: Vec<String>) -> RValue {
    RValue::Vector(
        parts
            .into_iter()
            .map(|part| RValue::Str(part.into()))
            .collect(),
    )
}

/// `(str/replace s match replacement)`: every occurrence of the literal `match`.
pub fn replace(vals: &[RValue]) -> Result<RValue, OpError> {
    let s = str_arg(&vals[0], "str/replace", "a string")?;
    let pat = str_arg(&vals[1], "str/replace", "a string match pattern")?;
    let rep = str_arg(&vals[2], "str/replace", "a string replacement")?;
    Ok(RValue::Str(s.replace(pat, rep).into()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SplitDelimiter {
    Literal(String),
    WhitespaceRun,
    SingleWhitespace,
    CrlfOrLf,
}

impl SplitDelimiter {
    fn parse(pat: &str) -> Result<Self, String> {
        match pat {
            "" => return Ok(Self::Literal(String::new())),
            r"\s+" => return Ok(Self::WhitespaceRun),
            r"\s" => return Ok(Self::SingleWhitespace),
            r"\r?\n" => return Ok(Self::CrlfOrLf),
            _ => {}
        }
        let mut lit = String::with_capacity(pat.len());
        let mut chars = pat.chars();
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => {
                    let Some(esc) = chars.next() else {
                        return Err("dangling trailing backslash in `str/split` pattern".into());
                    };
                    match esc {
                        '.' | '*' | '+' | '?' | '|' | '(' | ')' | '[' | ']' | '{' | '}' | '^'
                        | '$' | '\\' | '/' | '-' => lit.push(esc),
                        'n' => lit.push('\n'),
                        'r' => lit.push('\r'),
                        't' => lit.push('\t'),
                        other => {
                            return Err(format!(
                                "unsupported regex escape `\\{other}` in `str/split`; supported patterns are literal/escaped delimiters, `\\s+`, `\\s`, `\\n`, `\\t`, and `\\r?\\n`"
                            ));
                        }
                    }
                }
                '.' | '*' | '+' | '?' | '|' | '(' | ')' | '[' | ']' | '{' | '}' | '^' | '$' => {
                    return Err(format!(
                        "unsupported regex metacharacter `{ch}` in `str/split`; escape it (`\\{ch}`) for a literal delimiter"
                    ));
                }
                other => lit.push(other),
            }
        }
        Ok(Self::Literal(lit))
    }

    fn find_next(&self, s: &str, from: usize) -> Option<(usize, usize)> {
        let tail = &s[from..];
        match self {
            Self::Literal(delim) => {
                if delim.is_empty() {
                    if from <= s.len() {
                        Some((from, from))
                    } else {
                        None
                    }
                } else {
                    tail.find(delim.as_str())
                        .map(|off| (from + off, from + off + delim.len()))
                }
            }
            Self::WhitespaceRun => {
                let mut iter = tail.char_indices();
                let (start_off, _) = iter.find(|(_, c)| c.is_whitespace())?;
                let mut end_off = start_off + tail[start_off..].chars().next()?.len_utf8();
                for (off, c) in iter {
                    if c.is_whitespace() {
                        end_off = off + c.len_utf8();
                    } else {
                        break;
                    }
                }
                Some((from + start_off, from + end_off))
            }
            Self::SingleWhitespace => {
                let (off, c) = tail.char_indices().find(|(_, c)| c.is_whitespace())?;
                Some((from + off, from + off + c.len_utf8()))
            }
            Self::CrlfOrLf => {
                for (off, c) in tail.char_indices() {
                    if c == '\r' && tail[off + 1..].starts_with('\n') {
                        return Some((from + off, from + off + 2));
                    }
                    if c == '\n' {
                        return Some((from + off, from + off + 1));
                    }
                }
                None
            }
        }
    }
}

/// Validate that `pat` is a supported zero-dependency `str/split` delimiter pattern.
pub fn validate_split_pattern(pat: &str) -> Result<(), String> {
    SplitDelimiter::parse(pat).map(|_| ())
}

/// `(str/split s pattern)` / `(str/split s pattern limit)`.
pub fn split(vals: &[RValue]) -> Result<RValue, OpError> {
    let s = str_arg(&vals[0], "str/split", "a string")?;
    let pat = str_arg(&vals[1], "str/split", "a delimiter pattern")?;
    let limit = match vals.get(2) {
        None => 0i64,
        Some(v) => as_i64(v).ok_or_else(|| OpError::TypeError {
            op: "str/split",
            expected: "an integer limit",
            got: v.type_name(),
        })?,
    };
    let delim = SplitDelimiter::parse(pat).map_err(|_| OpError::TypeError {
        op: "str/split",
        expected: "a supported delimiter pattern",
        got: "unsupported regex",
    })?;

    if matches!(&delim, SplitDelimiter::Literal(d) if d.is_empty()) {
        // `(str/split "abc" #"")` gives `["a" "b" "c"]`
        if s.is_empty() {
            return Ok(strings(vec![String::new()]));
        }
        let mut parts: Vec<String> = Vec::new();
        if limit == 1 {
            parts.push(s.to_string());
        } else {
            let max_pieces = if limit > 0 {
                limit as usize
            } else {
                usize::MAX
            };
            let mut byte_idx = 0;
            for (idx, ch) in s.char_indices() {
                if parts.len() + 1 >= max_pieces {
                    break;
                }
                parts.push(ch.to_string());
                byte_idx = idx + ch.len_utf8();
            }
            if byte_idx < s.len() {
                parts.push(s[byte_idx..].to_string());
            } else if limit < 0 {
                parts.push(String::new());
            }
        }
        return Ok(strings(parts));
    }

    let max_matches = if limit > 0 {
        (limit - 1) as usize
    } else {
        usize::MAX
    };
    let mut parts: Vec<String> = Vec::new();
    let mut cursor = 0usize;
    let mut matched = false;
    while parts.len() < max_matches {
        let Some((m_start, m_end)) = delim.find_next(s, cursor) else {
            break;
        };
        matched = true;
        parts.push(s[cursor..m_start].to_string());
        cursor = m_end;
    }
    if !matched {
        return Ok(strings(vec![s.to_string()]));
    }
    parts.push(s[cursor..].to_string());
    if limit == 0 {
        while parts.last().is_some_and(String::is_empty) {
            parts.pop();
        }
    }
    Ok(strings(parts))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(text: &str) -> RValue {
        RValue::Str(text.to_string().into())
    }

    fn split_of(args: &[RValue]) -> Vec<String> {
        match split(args).unwrap() {
            RValue::Vector(items) => items
                .to_vec()
                .into_iter()
                .map(|item| match item {
                    RValue::Str(text) => text.to_string(),
                    other => panic!("not a string: {other:?}"),
                })
                .collect(),
            other => panic!("not a vector: {other:?}"),
        }
    }

    #[test]
    fn split_on_a_literal_drops_trailing_empty_parts() {
        assert_eq!(split_of(&[s("a,b,,"), s(",")]), ["a", "b"]);
        assert_eq!(
            split_of(&[s("a,b,,"), s(","), RValue::Long(-1)]),
            ["a", "b", "", ""]
        );
        assert_eq!(
            split_of(&[s("a,b,c"), s(","), RValue::Long(2)]),
            ["a", "b,c"]
        );
        assert_eq!(split_of(&[s("abc"), s(",")]), ["abc"]);
    }

    #[test]
    fn split_on_the_empty_pattern_gives_characters() {
        assert_eq!(split_of(&[s("abc"), s("")]), ["a", "b", "c"]);
        assert_eq!(split_of(&[s(""), s("")]), [""]);
        assert_eq!(split_of(&[s("abc"), s(""), RValue::Long(2)]), ["a", "bc"]);
    }

    #[test]
    fn split_on_whitespace_and_line_ends() {
        assert_eq!(split_of(&[s("a  b\tc"), s(r"\s+")]), ["a", "b", "c"]);
        assert_eq!(split_of(&[s("a  b"), s(r"\s")]), ["a", "", "b"]);
        assert_eq!(split_of(&[s("a\r\nb\nc"), s(r"\r?\n")]), ["a", "b", "c"]);
        assert_eq!(split_of(&[s("a.b"), s(r"\.")]), ["a", "b"]);
    }

    #[test]
    fn split_refuses_what_it_cannot_take() {
        assert!(split(&[RValue::Long(1), s(",")]).is_err());
        assert!(split(&[s("a"), s("a.b")]).is_err());
        assert!(split(&[s("a"), s(","), RValue::Double(1.0)]).is_err());
        assert!(validate_split_pattern(r"\d").is_err());
        assert!(validate_split_pattern(r"\|").is_ok());
    }

    #[test]
    fn replace_is_literal_and_takes_strings_only() {
        assert_val!(replace(&[s("a.b.c"), s("."), s("-")]).unwrap(), s("a-b-c"));
        assert_val!(replace(&[s("abc"), s("x"), s("y")]).unwrap(), s("abc"));
        assert!(replace(&[s("abc"), s("b"), RValue::Long(1)]).is_err());
    }
}

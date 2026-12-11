// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Reference-path tokenization — how a reference path (`data.order.id`,
//! `steps.fetch.outputs[0]`, `variables["a.b"]`) splits into lookup segments.

/// Split a reference path into lookup segments.
///
/// A dot separates segments; empty segments are dropped. A `[..]` body is one
/// segment: quoted (`'..'` or `".."`) means an **opaque key** that runs to its
/// closing quote — dots and brackets inside it are part of the key, so
/// `data["a]b"]` names the key `a]b` — while an unquoted body ends at the first
/// `]` and is taken verbatim, covering both index tokens (`0`, `-1`) and bare
/// keys. There is no escaping: a key containing one quote character is written
/// with the other (`data['say "hi"']`).
pub fn reference_segments(path: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut chars = path.chars();

    while let Some(ch) = chars.next() {
        match ch {
            '.' => {
                if !current.is_empty() {
                    segments.push(std::mem::take(&mut current));
                }
            }
            '[' => {
                if !current.is_empty() {
                    segments.push(std::mem::take(&mut current));
                }

                if let Some((key, rest)) = quoted_key(chars.as_str()) {
                    if !key.is_empty() {
                        segments.push(key.to_string());
                    }
                    chars = rest.chars();
                    continue;
                }

                // An unterminated `[` consumes the rest of the path.
                let mut body = String::new();
                for next in chars.by_ref() {
                    if next == ']' {
                        break;
                    }
                    body.push(next);
                }

                if let Some(segment) = bracket_segment(body.trim()) {
                    segments.push(segment);
                }
            }
            _ => current.push(ch),
        }
    }

    if !current.is_empty() {
        segments.push(current);
    }

    segments
}

/// The roots a workflow reference resolves from.
const WORKFLOW_REFERENCE_ROOTS: &[&str] = &[
    "data",
    "variables",
    "workflow",
    "steps",
    "iteration",
    "loop",
    "item",
];

/// The first segment of a reference path, read with [`reference_segments`], so
/// a bracketed root is the same root as its dotted spelling: `steps["a"].x`
/// and `["steps"].a.x` are both rooted at `steps`. `None` for a path with no
/// segments (`""`).
fn reference_root(path: &str) -> Option<String> {
    reference_segments(path).into_iter().next()
}

/// True when `path` is rooted at one of the workflow reference roots.
pub fn is_workflow_reference(path: &str) -> bool {
    reference_root(path).is_some_and(|root| WORKFLOW_REFERENCE_ROOTS.contains(&root.as_str()))
}

/// True when a `[..]` body is an array index — an optional leading `-` followed
/// by one or more ASCII digits (e.g. `0`, `12`, `-1`).
pub fn is_array_index_token(token: &str) -> bool {
    let digits = token.strip_prefix('-').unwrap_or(token);
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

/// Resolve an index segment against an array of length `len`, supporting
/// Python-style negative suffix indexing: `-1` is the last element, `-2` the
/// second-to-last. Non-numeric segments and out-of-range negatives return
/// `None`.
pub fn array_index(segment: &str, len: usize) -> Option<usize> {
    let raw: i64 = segment.parse().ok()?;
    if raw >= 0 {
        usize::try_from(raw).ok()
    } else {
        // `unsigned_abs` avoids overflow at `i64::MIN`.
        len.checked_sub(usize::try_from(raw.unsigned_abs()).ok()?)
    }
}

/// Read the body after a `[` as a well-formed quoted key closed by its quote
/// and then `]` (whitespace allowed on either side of the quotes).
fn quoted_key(after_bracket: &str) -> Option<(&str, &str)> {
    let body = after_bracket.trim_start();
    let mut chars = body.chars();
    let quote @ ('\'' | '"') = chars.next()? else {
        return None;
    };
    let inner = chars.as_str();
    let end = inner.find(quote)?;
    let after_quote = inner[end + quote.len_utf8()..].trim_start();
    let rest = after_quote.strip_prefix(']')?;
    Some((&inner[..end], rest))
}

/// Reduce a trimmed `[..]` body to its segment, dropping an empty one.
fn bracket_segment(body: &str) -> Option<String> {
    let key = strip_matching_quotes(body).unwrap_or(body);
    (!key.is_empty()).then(|| key.to_string())
}

/// Strip one layer of quotes when the body opens and closes with the *same*
/// quote character. A lone or mismatched quote is left in place.
fn strip_matching_quotes(body: &str) -> Option<&str> {
    let mut chars = body.chars();
    let quote = chars.next()?;
    if quote != '\'' && quote != '"' {
        return None;
    }
    chars.as_str().strip_suffix(quote)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segments(path: &str) -> Vec<String> {
        reference_segments(path)
    }

    #[test]
    fn splits_dotted_paths() {
        assert_eq!(segments("data.order.id"), ["data", "order", "id"]);
        assert_eq!(segments("data"), ["data"]);
        assert_eq!(segments(""), Vec::<String>::new());
    }

    #[test]
    fn bracket_quoted_body_is_one_opaque_key() {
        assert_eq!(segments(r#"data["a.b"]"#), ["data", "a.b"]);
        assert_eq!(segments("data['a.b']"), ["data", "a.b"]);
        assert_eq!(segments(r#"data["plain"]"#), ["data", "plain"]);
        assert_eq!(
            segments(r#"data["a.b"]["c.d"]"#),
            ["data", "a.b", "c.d"],
            "consecutive quoted keys each stay whole"
        );
    }

    #[test]
    fn index_tokens_survive_as_raw_segments() {
        assert_eq!(segments("items[0]"), ["items", "0"]);
        assert_eq!(segments("items[-1]"), ["items", "-1"]);
        assert_eq!(segments("items.0"), ["items", "0"]);
        assert!(is_array_index_token("0"));
        assert!(is_array_index_token("-1"));
        assert!(!is_array_index_token("a"));
        assert!(!is_array_index_token("-"));
        assert!(!is_array_index_token(""));
    }

    #[test]
    fn array_index_resolves_negatives_from_the_end() {
        assert_eq!(array_index("0", 3), Some(0));
        assert_eq!(array_index("2", 3), Some(2));
        assert_eq!(array_index("-1", 3), Some(2));
        assert_eq!(array_index("-3", 3), Some(0));
        assert_eq!(array_index("-4", 3), None);
        assert_eq!(array_index("a", 3), None);
    }

    #[test]
    fn negative_indices_are_index_tokens_not_keys() {
        for token in ["-1", "-2", "-10"] {
            assert!(is_array_index_token(token), "{token}");
            assert!(token.parse::<usize>().is_err(), "{token}");
        }
    }

    #[test]
    fn unquoted_non_numeric_body_is_a_plain_key() {
        assert_eq!(segments("foo[bar]"), ["foo", "bar"]);
        assert_eq!(segments("foo[ bar ]"), ["foo", "bar"], "body is trimmed");
    }

    #[test]
    fn mixes_dots_brackets_and_indices() {
        assert_eq!(segments(r#"a["b.c"][0].d"#), ["a", "b.c", "0", "d"]);
        assert_eq!(
            segments(r#"steps.fetch.outputs[0]["order.id"]"#),
            ["steps", "fetch", "outputs", "0", "order.id"]
        );
    }

    #[test]
    fn drops_empty_segments() {
        assert_eq!(segments("data..order"), ["data", "order"]);
        assert_eq!(segments("data."), ["data"]);
        assert_eq!(segments(".data.a"), ["data", "a"]);
        assert_eq!(segments("data[]"), ["data"]);
        assert_eq!(segments(r#"data[""]"#), ["data"]);
    }

    #[test]
    fn keeps_mismatched_quotes_as_key_text() {
        assert_eq!(segments("foo['a\"]"), ["foo", "'a\""]);
        assert_eq!(segments("foo[\"]"), ["foo", "\""]);
        assert_eq!(segments(r#"data["a]"#), ["data", "\"a"]);
        assert_eq!(segments("data['a\"].b"), ["data", "'a\"", "b"]);
        assert_eq!(segments(r#"data["a""#), ["data", "a"]);
        assert_eq!(segments(r#"data["a"b"]"#), ["data", "a\"b"]);
        assert_eq!(segments(r#"data["a].b["c"]"#), ["data", "\"a", "b", "c"]);
    }

    #[test]
    fn quoted_key_runs_to_its_closing_quote() {
        for (path, expected) in [
            (r#"data["a]b"]"#, vec!["data", "a]b"]),
            ("data['a]b']", vec!["data", "a]b"]),
            (r#"data["]"]"#, vec!["data", "]"]),
            (r#"data["a[0]"].b"#, vec!["data", "a[0]", "b"]),
            (r#"data[ "a]b" ].c"#, vec!["data", "a]b", "c"]),
            (r#"data["a]b"]["c]d"][0]"#, vec!["data", "a]b", "c]d", "0"]),
            (r#"data['say "hi"']"#, vec!["data", r#"say "hi""#]),
            (r#"data["it's"]"#, vec!["data", "it's"]),
            (r#"data[" a ]"]"#, vec!["data", " a ]"]),
            (r#"data["a..b"]"#, vec!["data", "a..b"]),
        ] {
            assert_eq!(segments(path), expected, "{path}");
        }
    }

    #[test]
    fn malformed_brackets_keep_fallback_segments() {
        assert_eq!(segments("foo[bar"), ["foo", "bar"]);
        assert_eq!(segments("data[a..b"), ["data", "a..b"]);
        assert_eq!(segments("data.a]"), ["data", "a]"]);
        assert_eq!(segments("items[0]]"), ["items", "0", "]"]);
        assert_eq!(segments(r#"data["a]b""#), ["data", "\"a", "b\""]);
        assert_eq!(segments(r#"data["a]""#), ["data", "\"a", "\""]);
        assert_eq!(segments(r#"data["].a""#), ["data", "\"", "a\""]);
        assert_eq!(segments("data['a]b' "), ["data", "'a", "b' "]);
    }

    #[test]
    fn root_is_read_by_the_tokenizer_not_by_spelling() {
        assert_eq!(
            reference_root("steps.fetch.outputs").as_deref(),
            Some("steps")
        );
        assert_eq!(
            reference_root(r#"steps["fetch"].outputs"#).as_deref(),
            Some("steps")
        );
        assert_eq!(reference_root("data['a.b']").as_deref(), Some("data"));
        assert_eq!(reference_root(r#"["data"].x"#).as_deref(), Some("data"));
        assert_eq!(reference_root("item[0]").as_deref(), Some("item"));
        assert_eq!(reference_root("data").as_deref(), Some("data"));
        assert_eq!(reference_root(""), None);
    }

    #[test]
    fn workflow_references_are_classified_by_root() {
        for path in [
            "data.a",
            r#"data["a.b"]"#,
            "variables['threshold']",
            r#"steps["fetch"].outputs.q"#,
            "workflow.inputs.data",
            "iteration",
            "loop.index",
            "item[0]",
        ] {
            assert!(
                is_workflow_reference(path),
                "{path} is a workflow reference"
            );
        }
        for path in [
            "commodity_title",
            r#"meta["k"]"#,
            "dataset.x",
            "items[0]",
            "",
        ] {
            assert!(
                !is_workflow_reference(path),
                "{path} is not a workflow reference"
            );
        }
    }
}

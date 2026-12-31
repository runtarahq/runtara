// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Fuzzy "did you mean?" name suggestion for diagnostics.
//!
//! Pure Rust with no dependencies: prioritizes case/separator-normalized matches
//! (`order_id` ↔ `orderId` ↔ `order-id`), then bounded Damerau-Levenshtein distance
//! with deterministic tie-breaking.

use std::collections::BTreeSet;

/// Suggest up to 3 close matches for `query` from `candidates`.
pub(crate) fn suggest<'a>(
    query: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Vec<String> {
    if query.is_empty() {
        return Vec::new();
    }
    let q_lower = query.to_ascii_lowercase();
    let q_canon = canonicalize(query);
    let q_chars: Vec<char> = q_lower.chars().collect();
    let max_dist = max_edit_distance(q_chars.len());

    // Deduplicate candidates deterministically before scoring.
    let unique: BTreeSet<&str> = candidates.into_iter().filter(|c| !c.is_empty()).collect();
    let mut scored: Vec<(usize, &str)> = Vec::new();

    for cand in unique {
        if cand == query {
            continue;
        }
        let c_canon = canonicalize(cand);
        if !q_canon.is_empty() && q_canon == c_canon {
            scored.push((0, cand));
            continue;
        }
        if max_dist == 0 {
            continue;
        }
        let c_lower = cand.to_ascii_lowercase();
        let c_chars: Vec<char> = c_lower.chars().collect();
        if q_chars.len().abs_diff(c_chars.len()) <= max_dist {
            let dist = damerau_levenshtein(&q_chars, &c_chars);
            if dist > 0 && dist <= max_dist {
                scored.push((dist, cand));
                continue;
            }
        }
        if !q_canon.is_empty() && !c_canon.is_empty() {
            let qc: Vec<char> = q_canon.chars().collect();
            let cc: Vec<char> = c_canon.chars().collect();
            let c_max = max_edit_distance(qc.len());
            if c_max > 0 && qc.len().abs_diff(cc.len()) <= c_max {
                let c_dist = damerau_levenshtein(&qc, &cc);
                if c_dist > 0 && c_dist <= c_max {
                    scored.push((c_dist, cand));
                    continue;
                }
            }
            // Catch common shorthand/suffix omissions such as `status` -> `status_code`
            // or `order` -> `order_id` when the query has at least 4 canonical chars.
            if q_canon.len() >= 4
                && c_canon.len() >= 4
                && ((c_canon.starts_with(&q_canon) && c_canon.len() <= q_canon.len() * 2 + 2)
                    || (q_canon.starts_with(&c_canon) && q_canon.len() <= c_canon.len() * 2 + 2))
            {
                scored.push((max_dist + 1, cand));
            }
        }
    }

    scored.sort_by(|(da, a), (db, b)| da.cmp(db).then_with(|| a.cmp(b)));
    scored
        .into_iter()
        .take(3)
        .map(|(_, s)| s.to_string())
        .collect()
}

/// Format a human-readable suffix like `did you mean \`foo\`?` or `did you mean \`foo\` or \`bar\`?`.
pub(crate) fn format_did_you_mean(suggestions: &[String]) -> Option<String> {
    match suggestions {
        [] => None,
        [one] => Some(format!("did you mean `{one}`?")),
        [a, b] => Some(format!("did you mean `{a}` or `{b}`?")),
        many => {
            let formatted: Vec<String> = many.iter().map(|s| format!("`{s}`")).collect();
            let (last, head) = formatted.split_last()?;
            Some(format!("did you mean {}, or {last}?", head.join(", ")))
        }
    }
}

fn canonicalize(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '-' | '_' | '.'))
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn max_edit_distance(len: usize) -> usize {
    match len {
        0..=2 => 0,
        3..=4 => 1,
        5..=8 => 2,
        _ => 3,
    }
}

/// Optimal string alignment (restricted Damerau-Levenshtein) distance.
fn damerau_levenshtein(a: &[char], b: &[char]) -> usize {
    let m = a.len();
    let n = b.len();
    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }
    let mut prev2 = vec![0usize; n + 1];
    let mut prev1: Vec<usize> = (0..=n).collect();
    let mut cur = vec![0usize; n + 1];

    for i in 1..=m {
        cur[0] = i;
        for j in 1..=n {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (prev1[j] + 1).min(cur[j - 1] + 1).min(prev1[j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(prev2[j - 2] + 1);
            }
            cur[j] = best;
        }
        std::mem::swap(&mut prev2, &mut prev1);
        std::mem::swap(&mut prev1, &mut cur);
    }
    prev1[n]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_separator_and_case_matches_rank_first() {
        let out = suggest("orderId", ["order-id", "order", "orders", "other-id"]);
        assert_eq!(out.first().map(String::as_str), Some("order-id"));

        let out2 = suggest("status_code", ["statusCode", "status"]);
        assert_eq!(out2.first().map(String::as_str), Some("statusCode"));
    }

    #[test]
    fn transposition_counts_as_one_edit() {
        assert_eq!(suggest("totla", ["total", "other"]), vec!["total"]);
        assert_eq!(
            suggest("get-oredr", ["get-order", "create-order"]),
            vec!["get-order"]
        );
        assert_eq!(
            suggest("status", ["status_code", "headers", "body", "success"]),
            vec!["status_code"]
        );
    }

    #[test]
    fn short_names_avoid_noisy_suggestions() {
        assert!(suggest("x", ["a", "b", "c"]).is_empty());
        assert!(suggest("id", ["to", "at", "in"]).is_empty());
        assert_eq!(suggest("ID", ["id"]), vec!["id"]);
    }

    #[test]
    fn caps_at_three_and_breaks_ties_deterministically() {
        let out = suggest("cat", ["bat", "hat", "mat", "rat", "sat"]);
        assert_eq!(out, vec!["bat", "hat", "mat"]);
    }

    #[test]
    fn formats_did_you_mean_cleanly() {
        assert_eq!(format_did_you_mean(&[]), None);
        assert_eq!(
            format_did_you_mean(&["total".into()]),
            Some("did you mean `total`?".into())
        );
        assert_eq!(
            format_did_you_mean(&["a".into(), "b".into()]),
            Some("did you mean `a` or `b`?".into())
        );
        assert_eq!(
            format_did_you_mean(&["a".into(), "b".into(), "c".into()]),
            Some("did you mean `a`, `b`, or `c`?".into())
        );
    }
}

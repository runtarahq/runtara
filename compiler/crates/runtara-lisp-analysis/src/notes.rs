// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Comments as notes.
//!
//! A comment is the note of the nearest construct below it:
//!
//! - a run of `;` comment lines on consecutive lines is one note (a blank line, or a comment that
//!   follows code on its line, starts a new run); its text is the lines with the leading
//!   semicolons and one following space removed, joined with newlines;
//! - a run attaches to the first construct that starts after it inside the same enclosing form,
//!   where a construct is anything the formatter can print a note above ([`note_anchors`]): a
//!   form, a `let` binding, a map entry, a `case` clause, a helper, `(def config …)` or
//!   `(defn run …)`;
//! - where nothing follows inside the enclosing form, the run attaches to the enclosing form (the
//!   nearest enclosing construct);
//! - a run before `(ns …)`, inside it, after the last form, or with no enclosing construct is the
//!   workflow's note;
//! - several runs on one construct are joined, in source order, with a blank line.
//!
//! [`note_anchors`]: crate::format::note_anchors

use std::collections::{BTreeMap, BTreeSet};

use runtara_lisp::ast::LispWorkflow;
use runtara_lisp::lexer::Comment;
use runtara_lisp::sexpr::{SExpr, for_each_collection};
use runtara_lisp::span::{Span, Spanned};

/// One note's comments in the source, and the construct they were attached to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRun {
    /// From the first comment's `;` to the end of the last comment line.
    pub span: Span,
    /// Each comment line's span, and whether it begins its line.
    pub lines: Vec<(Span, bool)>,
    pub text: String,
    /// The construct's key ([`LispWorkflow::notes`]); `None` for the workflow's own note.
    pub key: Option<usize>,
}

/// Group comments into runs: consecutive lines, each after the first starting its line. The
/// runs are not resolved yet (`key` is `None`).
pub fn group_runs(comments: &[Comment]) -> Vec<ResolvedRun> {
    let mut runs: Vec<ResolvedRun> = Vec::new();
    let mut last_line = 0usize;
    for c in comments {
        let prev_starts_line = runs
            .last()
            .and_then(|r| r.lines.last())
            .is_some_and(|(_, starts)| *starts);
        let joins = c.starts_line && prev_starts_line && c.span.line == last_line + 1;
        match runs.last_mut() {
            Some(run) if joins => {
                run.span = Span::new(run.span.start, c.span.end, run.span.line, run.span.col);
                run.lines.push((c.span, c.starts_line));
                run.text.push('\n');
                run.text.push_str(&c.text);
            }
            _ => runs.push(ResolvedRun {
                span: c.span,
                lines: vec![(c.span, c.starts_line)],
                text: c.text.clone(),
                key: None,
            }),
        }
        last_line = c.span.line;
    }
    runs
}

/// Attach `comments` to `wf` as notes, returning where each note came from.
pub fn attach(
    wf: &mut LispWorkflow,
    forms: &[Spanned<SExpr>],
    comments: &[Comment],
) -> Vec<ResolvedRun> {
    if comments.is_empty() {
        return Vec::new();
    }
    let anchor_spans = crate::format::note_anchor_spans(wf);
    let runs = resolve_with_spans(forms, comments, &anchor_spans);
    for run in &runs {
        let slot = match run.key {
            Some(key) => wf.notes.entry(key).or_default(),
            None => wf.note.get_or_insert_with(String::new),
        };
        if !slot.is_empty() {
            slot.push_str("\n\n");
        }
        slot.push_str(&run.text);
    }
    runs
}

/// Resolve each comment run to the key of the construct it belongs to.
pub fn resolve(
    forms: &[Spanned<SExpr>],
    comments: &[Comment],
    anchors: &BTreeSet<usize>,
) -> Vec<ResolvedRun> {
    let spans: BTreeMap<usize, Span> = anchors.iter().map(|&k| (k, Span::default())).collect();
    resolve_with_spans(forms, comments, &spans)
}

/// Resolve each comment run using anchor spans so inline trailing comments (`!starts_line`)
/// stay attached to the construct on their own line.
pub fn resolve_with_spans(
    forms: &[Spanned<SExpr>],
    comments: &[Comment],
    anchor_spans: &BTreeMap<usize, Span>,
) -> Vec<ResolvedRun> {
    let mut collections: Vec<Span> = Vec::new();
    for_each_collection(forms, &mut |enclosing, _| {
        if let Some(span) = enclosing {
            collections.push(span);
        }
    });
    let top_starts: Vec<usize> = forms.iter().map(|f| f.span.start).collect();

    let mut runs = group_runs(comments);
    for run in &mut runs {
        let starts_line = run.lines.first().is_none_or(|(_, s)| *s);
        run.key = resolve_one(
            run.span,
            starts_line,
            &collections,
            &top_starts,
            anchor_spans,
        );
    }
    runs
}

fn resolve_one(
    run: Span,
    starts_line: bool,
    collections: &[Span],
    top_starts: &[usize],
    anchor_spans: &BTreeMap<usize, Span>,
) -> Option<usize> {
    let mut chain: Vec<Span> = collections
        .iter()
        .copied()
        .filter(|c| c.start < run.start && run.start < c.end)
        .collect();
    chain.sort_by_key(|c| c.end - c.start);

    let Some(innermost) = chain.first() else {
        if !starts_line {
            let mut last_outer: Option<(usize, Span)> = None;
            for (&k, &sp) in anchor_spans.range(..run.start) {
                if sp.line == run.line && sp.line != 0 {
                    if let Some((_, prev_sp)) = last_outer
                        && sp.start >= prev_sp.start
                        && sp.end <= prev_sp.end
                    {
                        continue;
                    }
                    last_outer = Some((k, sp));
                }
            }
            if let Some((prev, _)) = last_outer {
                return Some(prev);
            }
        }
        // Between top-level forms: the next form, when it can carry a note.
        let next = top_starts.iter().copied().find(|s| *s >= run.end)?;
        return anchor_spans.contains_key(&next).then_some(next);
    };
    if !starts_line {
        // Inline trailing comment (`code ; note`): attach to the last outermost anchor inside
        // the same enclosing collection that starts on the same line before the comment.
        let mut last_outer: Option<(usize, Span)> = None;
        for (&k, &sp) in anchor_spans.range((innermost.start + 1)..run.start) {
            if sp.line == run.line && sp.line != 0 {
                if let Some((_, prev_sp)) = last_outer
                    && sp.start >= prev_sp.start
                    && sp.end <= prev_sp.end
                {
                    continue;
                }
                last_outer = Some((k, sp));
            }
        }
        if let Some((same_line, _)) = last_outer {
            return Some(same_line);
        }
    }
    if let Some((&next, _)) = anchor_spans.range(run.end..innermost.end).next() {
        return Some(next);
    }
    chain
        .iter()
        .map(|c| c.start)
        .find(|start| *start != 0 && anchor_spans.contains_key(start))
}

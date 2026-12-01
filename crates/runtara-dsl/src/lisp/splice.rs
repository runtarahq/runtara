// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Turning an edited workflow back into text by splicing only what changed.
//!
//! A UI edit is applied to the parsed tree. Instead of re-rendering the whole workflow, the
//! splicer formats the tree before and after the edit (recording the range of every construct),
//! walks both renders top-down matching constructs by their original spans, and rewrites only the
//! smallest forms that differ:
//!
//! - a construct whose render is unchanged keeps its original text byte for byte;
//! - inside a changed construct whose own text (everything but its children) is unchanged, only
//!   the children that changed are rewritten, deleted children are cut out with the note above
//!   them, and inserted children are spliced in next to their neighbours;
//! - otherwise the construct is replaced by its new render, re-indented to the column where it
//!   started. Notes inside it come back with it, printed by the formatter.
//!
//! The result is checked: it must parse and format to exactly what formatting the edited tree
//! gives. If it does not, the whole canonical render is returned instead, so a splice can never
//! change what the edit means or lose a note.

use std::collections::HashMap;

use super::ast::LispWorkflow;
use super::format::{FmtRecord, Formatted, RecKind, format_workflow_recorded};
use super::notes::ResolvedRun;
use super::sexpr::{for_each_collection, parse_many_sexprs};

/// Whether a splice kept the source outside the edited forms, or fell back to a full format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SpliceOutcome {
    Unchanged,
    Spliced,
    Reformatted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Edit {
    start: usize,
    end: usize,
    text: String,
}

/// Render `new` as an edit of `source` (which parsed to `old`, with `runs` its notes' comments).
pub(crate) fn splice(
    source: &str,
    runs: &[ResolvedRun],
    old: &LispWorkflow,
    new: &LispWorkflow,
) -> (String, SpliceOutcome) {
    let old_f = format_workflow_recorded(old);
    let new_f = format_workflow_recorded(new);
    if old_f.text == new_f.text {
        return (source.to_string(), SpliceOutcome::Unchanged);
    }
    let Some(ctx) = Ctx::new(source, runs, old, &old_f, &new_f) else {
        return (new_f.text, SpliceOutcome::Reformatted);
    };
    let mut edits = Vec::new();
    if !ctx.node(None, None, &mut edits) {
        return (new_f.text, SpliceOutcome::Reformatted);
    }
    let Some(result) = apply(source, edits) else {
        return (new_f.text, SpliceOutcome::Reformatted);
    };
    match super::parse::parse_workflow(&result) {
        Ok(wf) if super::format::format_workflow(&wf) == new_f.text => {
            (result, SpliceOutcome::Spliced)
        }
        _ => (new_f.text, SpliceOutcome::Reformatted),
    }
}

/// Where the construct whose note is stored under `key` starts in `source` (for a binding, its
/// pattern), so a note can be written above it.
pub(crate) fn construct_source_start(source: &str, wf: &LispWorkflow, key: usize) -> Option<usize> {
    let formatted = format_workflow_recorded(wf);
    let ctx = Ctx::new(source, &[], wf, &formatted, &formatted)?;
    let idx = formatted
        .records
        .iter()
        .position(|r| r.kind.note_key() == Some(key))?;
    ctx.src_pos[idx].map(|p| p.start)
}

/// Where an old construct is in some text: its note's start, its own start, and its end.
#[derive(Debug, Clone, Copy)]
struct Pos {
    outer: usize,
    start: usize,
    end: usize,
}

struct Ctx<'a> {
    src: &'a str,
    runs: &'a [ResolvedRun],
    old: &'a Formatted,
    new: &'a Formatted,
    old_children: Vec<Vec<usize>>,
    new_children: Vec<Vec<usize>>,
    old_roots: Vec<usize>,
    new_roots: Vec<usize>,
    /// Each old record's position in the source, when it can be found.
    src_pos: Vec<Option<Pos>>,
}

type Ident = (u8, usize, usize);

impl<'a> Ctx<'a> {
    fn new(
        src: &'a str,
        runs: &'a [ResolvedRun],
        old_wf: &LispWorkflow,
        old: &'a Formatted,
        new: &'a Formatted,
    ) -> Option<Self> {
        let forms = parse_many_sexprs(src).ok()?;
        // The span of the form before each form, within the same collection: a binding's
        // pattern is the form before its value.
        let mut prev: HashMap<usize, usize> = HashMap::new();
        for_each_collection(&forms, &mut |_, children| {
            for pair in children.windows(2) {
                prev.insert(pair[1].span.start, pair[0].span.start);
            }
        });

        let (old_children, old_roots) = children_of(&old.records);
        let (new_children, new_roots) = children_of(&new.records);

        let src_pos = old
            .records
            .iter()
            .map(|r| {
                let (start, end) = match r.kind {
                    RecKind::Ns => (old_wf.ns_span.start, old_wf.ns_span.end),
                    RecKind::Config(s)
                    | RecKind::Helper(s)
                    | RecKind::Run(s)
                    | RecKind::Expr(s) => (s.start, s.end),
                    RecKind::Binding { key, value } => {
                        (prev.get(&value.start).copied().unwrap_or(key), value.end)
                    }
                    RecKind::Entry { key, value } => (key.start, value.end),
                    RecKind::CaseArm { lit, value } => (lit.start, value.end),
                };
                if start >= end || end > src.len() {
                    return None;
                }
                let key = r.kind.note_key();
                let outer = runs
                    .iter()
                    .filter(|run| {
                        run.span.end <= start
                            && match r.kind {
                                RecKind::Ns => run.key.is_none(),
                                _ => key.is_some() && run.key == key,
                            }
                    })
                    .map(|run| run.span.start)
                    .min()
                    .unwrap_or(start);
                Some(Pos { outer, start, end })
            })
            .collect();

        Some(Self {
            src,
            runs,
            old,
            new,
            old_children,
            new_children,
            old_roots,
            new_roots,
            src_pos,
        })
    }

    fn old_text(&self, o: Option<usize>) -> &str {
        match o {
            Some(i) => &self.old.text[self.old.records[i].start..self.old.records[i].end],
            None => &self.old.text,
        }
    }

    fn new_text(&self, n: Option<usize>) -> &str {
        match n {
            Some(i) => &self.new.text[self.new.records[i].start..self.new.records[i].end],
            None => &self.new.text,
        }
    }

    fn ident(&self, rec: &FmtRecord) -> Option<Ident> {
        let original = |s: usize, e: usize| s < e && e <= self.src.len();
        match rec.kind {
            RecKind::Ns => Some((0, 0, 0)),
            RecKind::Config(_) => Some((1, 0, 0)),
            RecKind::Run(_) => Some((3, 0, 0)),
            RecKind::Helper(s) => original(s.start, s.end).then_some((2, s.start, s.end)),
            RecKind::Expr(s) => original(s.start, s.end).then_some((4, s.start, s.end)),
            RecKind::Binding { key, .. } => {
                (key != 0 && key < self.src.len()).then_some((5, key, 0))
            }
            RecKind::Entry { key, .. } => {
                original(key.start, key.end).then_some((6, key.start, key.end))
            }
            RecKind::CaseArm { lit, .. } => {
                original(lit.start, lit.end).then_some((7, lit.start, lit.end))
            }
        }
    }

    /// Add the edits that turn old construct `o` into new construct `n` (`None` = the whole
    /// file). Returns `false` when the change cannot be placed in the source.
    fn node(&self, o: Option<usize>, n: Option<usize>, edits: &mut Vec<Edit>) -> bool {
        if self.old_text(o) == self.new_text(n) {
            return true;
        }
        let mut child_edits = Vec::new();
        if self.children(o, n, &mut child_edits) {
            edits.extend(child_edits);
            return true;
        }
        match (o, n) {
            (Some(o), Some(n)) => match self.replace(o, n) {
                Some(edit) => {
                    edits.push(edit);
                    true
                }
                None => false,
            },
            _ => false,
        }
    }

    /// Replace old construct `o` by the render of `n`, keeping the comments inside `o` that
    /// belong to `o` itself (or to the workflow) above it.
    fn replace(&self, o: usize, n: usize) -> Option<Edit> {
        let pos = self.src_pos[o]?;
        let rec = &self.old.records[o];
        let key = rec.kind.note_key();
        let delta = col(self.src, pos.start) as isize
            - col(&self.new.text, self.new.records[n].start) as isize;
        let body = reindent(self.new_text(Some(n)), delta);

        let kept: Vec<&ResolvedRun> = self
            .runs
            .iter()
            .filter(|run| {
                run.span.start >= pos.start
                    && run.span.end <= pos.end
                    && (run.key.is_none() || run.key == key)
            })
            .collect();
        if kept.is_empty() {
            return Some(Edit {
                start: pos.start,
                end: pos.end,
                text: body,
            });
        }
        let note = kept
            .iter()
            .map(|r| r.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut prefix = self.src[..pos.start].to_string();
        let outer = super::format::write_note_block(&mut prefix, &note);
        let start = outer.min(pos.start);
        let block = prefix[start..].to_string();
        Some(Edit {
            start,
            end: pos.end,
            text: format!("{block}{body}"),
        })
    }

    /// Rewrite only the children of `o` that changed, when its own text is otherwise unchanged.
    fn children(&self, o: Option<usize>, n: Option<usize>, edits: &mut Vec<Edit>) -> bool {
        let oc: &[usize] = match o {
            Some(i) => &self.old_children[i],
            None => &self.old_roots,
        };
        let nc: &[usize] = match n {
            Some(i) => &self.new_children[i],
            None => &self.new_roots,
        };
        if oc.is_empty() && nc.is_empty() {
            return false;
        }
        let oi: Vec<Option<Ident>> = oc
            .iter()
            .map(|&i| self.ident(&self.old.records[i]))
            .collect();
        let ni: Vec<Option<Ident>> = nc
            .iter()
            .map(|&i| self.ident(&self.new.records[i]))
            .collect();
        let unique = |ids: &[Option<Ident>]| {
            let mut counts: HashMap<Ident, usize> = HashMap::new();
            for id in ids.iter().flatten() {
                *counts.entry(*id).or_default() += 1;
            }
            counts
        };
        let (oc_counts, nc_counts) = (unique(&oi), unique(&ni));
        let matchable = |id: &Option<Ident>| {
            id.is_some_and(|id| oc_counts.get(&id) == Some(&1) && nc_counts.get(&id) == Some(&1))
        };
        let pairs = lcs(&oi, &ni, &matchable);

        // Simulate the plan on the old render; it must give the new render exactly.
        let old_base = o.map(|i| self.old.records[i].start).unwrap_or(0);
        let canon_pos = |i: usize| {
            let r = &self.old.records[i];
            Pos {
                outer: r.outer,
                start: r.start,
                end: r.end,
            }
        };
        let Some(sim_edits) = self.simulated(oc, nc, &pairs, &canon_pos) else {
            return false;
        };
        let mut sim = self.old_text(o).to_string();
        let mut shifted: Vec<Edit> = sim_edits
            .into_iter()
            .map(|e| Edit {
                start: e.start - old_base,
                end: e.end - old_base,
                text: e.text,
            })
            .collect();
        shifted.sort_by_key(|e| std::cmp::Reverse(e.start));
        for e in shifted {
            sim.replace_range(e.start..e.end, &e.text);
        }
        if sim != self.new_text(n) {
            return false;
        }

        let src_pos = |i: usize| self.src_pos[i];
        let Some(plan) = self.gaps(oc, nc, &pairs, self.src, &src_pos) else {
            return false;
        };
        edits.extend(plan);
        for &(a, b) in &pairs {
            let (o_child, n_child) = (oc[a], nc[b]);
            if self.old_text(Some(o_child)) != self.new_text(Some(n_child))
                && !self.node(Some(o_child), Some(n_child), edits)
            {
                return false;
            }
        }
        true
    }

    /// The child-level plan in the old render: insertions and deletions between matched
    /// children, and each matched child that changed replaced by its new render.
    fn simulated(
        &self,
        oc: &[usize],
        nc: &[usize],
        pairs: &[(usize, usize)],
        pos: &dyn Fn(usize) -> Pos,
    ) -> Option<Vec<Edit>> {
        let mut edits = Vec::new();
        for &(a, b) in pairs {
            if self.old_text(Some(oc[a])) != self.new_text(Some(nc[b])) {
                let p = pos(oc[a]);
                edits.push(Edit {
                    start: p.start,
                    end: p.end,
                    text: self.new_text(Some(nc[b])).to_string(),
                });
            }
        }
        edits.extend(self.gaps(oc, nc, pairs, &self.old.text, &|i| Some(pos(i)))?);
        Some(edits)
    }

    /// The edits for the children between matched neighbours: cut deleted ones out with their
    /// notes, splice inserted ones in, taking their text (and separators) from the new render.
    fn gaps(
        &self,
        oc: &[usize],
        nc: &[usize],
        pairs: &[(usize, usize)],
        text: &str,
        pos: &dyn Fn(usize) -> Option<Pos>,
    ) -> Option<Vec<Edit>> {
        let new_rec = |i: usize| &self.new.records[nc[i]];
        let mut edits = Vec::new();
        let mut prev: Option<(usize, usize)> = None;
        let bounds = pairs.iter().copied().map(Some).chain(std::iter::once(None));
        for next in bounds {
            let del_from = prev.map(|(a, _)| a + 1).unwrap_or(0);
            let del_to = next.map(|(a, _)| a).unwrap_or(oc.len());
            let ins_from = prev.map(|(_, b)| b + 1).unwrap_or(0);
            let ins_to = next.map(|(_, b)| b).unwrap_or(nc.len());
            let dels = del_from..del_to;
            let ins = ins_from..ins_to;
            if dels.is_empty() && ins.is_empty() {
                prev = next;
                continue;
            }
            if let Some((la, lb)) = prev {
                let l = pos(oc[la])?;
                let end = if dels.is_empty() {
                    l.end
                } else {
                    pos(oc[del_to - 1])?.end
                };
                let body = if ins.is_empty() {
                    String::new()
                } else {
                    let delta = col(text, l.start) as isize
                        - col(&self.new.text, new_rec(lb).start) as isize;
                    reindent(
                        &self.new.text[new_rec(lb).end..new_rec(ins_to - 1).end],
                        delta,
                    )
                };
                edits.push(Edit {
                    start: l.end,
                    end,
                    text: body,
                });
            } else if let Some((ra, rb)) = next {
                let r = pos(oc[ra])?;
                let start = if dels.is_empty() {
                    r.outer
                } else {
                    pos(oc[del_from])?.outer
                };
                let body = if ins.is_empty() {
                    String::new()
                } else {
                    let delta = col(text, r.start) as isize
                        - col(&self.new.text, new_rec(rb).start) as isize;
                    reindent(
                        &self.new.text[new_rec(ins_from).outer..new_rec(rb).outer],
                        delta,
                    )
                };
                edits.push(Edit {
                    start,
                    end: r.outer,
                    text: body,
                });
            } else {
                return None;
            }
            prev = next;
        }
        Some(edits)
    }
}

/// Each record's children, and the records with no parent.
fn children_of(records: &[FmtRecord]) -> (Vec<Vec<usize>>, Vec<usize>) {
    let mut children = vec![Vec::new(); records.len()];
    let mut roots = Vec::new();
    for (i, r) in records.iter().enumerate() {
        match r.parent {
            Some(p) => children[p].push(i),
            None => roots.push(i),
        }
    }
    (children, roots)
}

/// Longest common subsequence of the matchable idents, as index pairs in order.
fn lcs(
    a: &[Option<Ident>],
    b: &[Option<Ident>],
    matchable: &dyn Fn(&Option<Ident>) -> bool,
) -> Vec<(usize, usize)> {
    let (n, m) = (a.len(), b.len());
    let mut dp = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] && matchable(&a[i]) {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < n && j < m {
        if a[i] == b[j] && matchable(&a[i]) {
            out.push((i, j));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

/// The column (in characters) of byte offset `pos` in `text`.
fn col(text: &str, pos: usize) -> usize {
    let line_start = text[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    text[line_start..pos].chars().count()
}

/// Shift every line after the first by `delta` columns (removing at most the spaces there are).
fn reindent(text: &str, delta: isize) -> String {
    if delta == 0 || !text.contains('\n') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
            if delta > 0 {
                if !line.is_empty() {
                    out.extend(std::iter::repeat_n(' ', delta.unsigned_abs()));
                }
                out.push_str(line);
            } else {
                let spaces = line.len() - line.trim_start_matches(' ').len();
                out.push_str(&line[spaces.min(delta.unsigned_abs())..]);
            }
        } else {
            out.push_str(line);
        }
    }
    out
}

/// Apply non-overlapping edits to `source`.
fn apply(source: &str, mut edits: Vec<Edit>) -> Option<String> {
    edits.sort_by_key(|e| (e.start, e.end));
    for pair in edits.windows(2) {
        if pair[1].start < pair[0].end {
            return None;
        }
    }
    let mut out = source.to_string();
    for e in edits.iter().rev() {
        if e.start > e.end || e.end > out.len() {
            return None;
        }
        out.replace_range(e.start..e.end, &e.text);
    }
    Some(out)
}

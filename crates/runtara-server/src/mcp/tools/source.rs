// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Source editing tools: a workflow is one Lisp source file, read with line
//! numbers, edited by exact text replacement, checked by the compiler, and
//! saved with optimistic concurrency.
//!
//! The tools drive the REST source routes (`/api/runtime/workflows/{id}/source`,
//! `/api/runtime/workflows/source/search`) through the internal API bridge, so
//! the caller's auth, the validation gate and the row-locked base check are
//! the routes' own.

use axum::http::{Method, StatusCode};
use rmcp::model::CallToolResult;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::super::server::SmoMcpServer;
use super::internal_api::{answer_result, api_request_raw, encode_path_param, validate_path_param};

/// Lines returned by `read_source` when no `limit` is given and the source
/// is longer.
const DEFAULT_READ_LINES: usize = 2000;

// ============================================================================
// Pure text helpers
// ============================================================================

/// `text` rendered as `read_source` renders it: `"{n:>6}\t{line}"` per line,
/// from line `offset` (1-based) for `limit` lines.
pub fn number_lines(text: &str, offset: usize, limit: Option<usize>) -> (String, usize, bool) {
    let lines: Vec<&str> = split_lines(text);
    let total = lines.len();
    let start = offset.max(1);
    let (take, truncated) = match limit {
        Some(limit) => (limit, false),
        None if total.saturating_sub(start - 1) > DEFAULT_READ_LINES => (DEFAULT_READ_LINES, true),
        None => (usize::MAX, false),
    };
    let mut out = String::new();
    for (idx, line) in lines.iter().enumerate().skip(start - 1).take(take) {
        out.push_str(&format!("{:>6}\t{}\n", idx + 1, line));
    }
    (out, total, truncated)
}

/// The lines of `text`, without a final empty line for a trailing newline.
fn split_lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.len() > 1 && lines.last() == Some(&"") {
        lines.pop();
    }
    lines
}

/// One exact-text replacement.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceEdit {
    #[schemars(
        description = "Exact text to replace. Must occur exactly once in the source as it stands after the previous edits, unless replace_all."
    )]
    pub old: String,
    #[schemars(description = "Replacement text")]
    pub new: String,
    #[schemars(description = "Replace every occurrence of `old` (default false)")]
    #[serde(default)]
    pub replace_all: bool,
}

/// Why an edit could not be applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditFailure {
    /// `old` was empty.
    EmptyOld { index: usize },
    /// `old` does not occur. `near` lists lines where it occurs once
    /// whitespace is ignored, when it does.
    NoMatch { index: usize, near: Vec<usize> },
    /// `old` occurs more than once; the lines where it starts.
    Ambiguous { index: usize, lines: Vec<usize> },
}

/// Apply `edits` in order, each to the text as it stands after the previous
/// one, all or nothing. CRLF in `old`/`new` is normalised to LF first, as
/// the stored source is.
pub fn apply_edits(text: &str, edits: &[SourceEdit]) -> Result<String, EditFailure> {
    let mut current = text.to_string();
    for (index, edit) in edits.iter().enumerate() {
        let old = edit.old.replace("\r\n", "\n");
        let new = edit.new.replace("\r\n", "\n");
        if old.is_empty() {
            return Err(EditFailure::EmptyOld { index });
        }
        let starts: Vec<usize> = current.match_indices(&old).map(|(i, _)| i).collect();
        match starts.len() {
            0 => {
                return Err(EditFailure::NoMatch {
                    index,
                    near: whitespace_insensitive_lines(&current, &old),
                });
            }
            1 => current.replace_range(starts[0]..starts[0] + old.len(), &new),
            _ if edit.replace_all => current = current.replace(&old, &new),
            _ => {
                return Err(EditFailure::Ambiguous {
                    index,
                    lines: starts.iter().map(|&s| line_of(&current, s)).collect(),
                });
            }
        }
    }
    Ok(current)
}

/// 1-based line of byte offset `at`.
fn line_of(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}

/// Lines where `needle` would match if runs of whitespace were ignored.
fn whitespace_insensitive_lines(text: &str, needle: &str) -> Vec<usize> {
    let squash = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let wanted = squash(needle);
    if wanted.is_empty() {
        return Vec::new();
    }
    let first = needle.split_whitespace().next().unwrap_or("");
    let mut out = Vec::new();
    for (at, _) in text.match_indices(first) {
        // Compare the squashed text starting here.
        let tail = &text[at..];
        if squash(tail).starts_with(&wanted) {
            out.push(line_of(text, at));
            if out.len() >= 5 {
                break;
            }
        }
    }
    out
}

/// The numbered lines `first..=last` of `text`, as `read_source` renders them.
fn excerpt_lines(text: &str, first: usize, last: usize) -> String {
    let lines = split_lines(text);
    let first = first.max(1);
    let last = last.min(lines.len());
    let mut out = String::new();
    for n in first..=last {
        out.push_str(&format!("{:>6}\t{}\n", n, lines[n - 1]));
    }
    out
}

/// A unified diff of `from` → `to`.
pub fn unified_diff(
    from: &str,
    to: &str,
    from_label: &str,
    to_label: &str,
    context: usize,
) -> (String, usize, usize) {
    let diff = similar::TextDiff::from_lines(from, to);
    let mut added = 0;
    let mut removed = 0;
    for change in diff.iter_all_changes() {
        match change.tag() {
            similar::ChangeTag::Insert => added += 1,
            similar::ChangeTag::Delete => removed += 1,
            similar::ChangeTag::Equal => {}
        }
    }
    let unified = diff
        .unified_diff()
        .context_radius(context)
        .header(from_label, to_label)
        .to_string();
    (unified, added, removed)
}

// ============================================================================
// Tools
// ============================================================================

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceBaseParam {
    #[schemars(description = "The version read_source returned")]
    pub version: i32,
    #[schemars(description = "The checksum read_source returned")]
    pub checksum: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadSourceParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(description = "Version to read (default: the latest)")]
    pub version: Option<i32>,
    #[schemars(description = "First line to return, 1-based (default 1)")]
    pub offset: Option<usize>,
    #[schemars(description = "How many lines to return (default: all, or 2000 when longer)")]
    pub limit: Option<usize>,
}

/// The stored source as the routes return it.
struct Stored {
    version: i32,
    checksum: String,
    source: String,
    data: Value,
}

async fn fetch_source(
    server: &SmoMcpServer,
    workflow_id: &str,
    version: Option<i32>,
) -> Result<Result<Stored, Value>, rmcp::ErrorData> {
    validate_path_param("workflow_id", workflow_id)?;
    let mut path = format!(
        "/api/runtime/workflows/{}/source",
        encode_path_param(workflow_id)
    );
    if let Some(v) = version {
        path.push_str(&format!("?version={v}"));
    }
    let (status, body) = api_request_raw(server, Method::GET, &path, None).await?;
    if !status.is_success() {
        return Ok(Err(body));
    }
    let data = body.get("data").cloned().unwrap_or(Value::Null);
    Ok(Ok(Stored {
        version: data["version"].as_i64().unwrap_or(0) as i32,
        checksum: data["checksum"].as_str().unwrap_or_default().to_string(),
        source: data["source"].as_str().unwrap_or_default().to_string(),
        data,
    }))
}

pub async fn read_source(
    server: &SmoMcpServer,
    params: ReadSourceParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let stored = match fetch_source(server, &params.workflow_id, params.version).await? {
        Ok(stored) => stored,
        Err(refusal) => return answer_result(refusal),
    };
    let (text, total, truncated) =
        number_lines(&stored.source, params.offset.unwrap_or(1), params.limit);
    let d = &stored.data;
    answer_result(json!({
        "workflowId": params.workflow_id,
        "version": stored.version,
        "isLatest": d["isLatest"],
        "isCurrent": d["isCurrent"],
        "latestVersion": d["latestVersion"],
        "currentVersion": d["currentVersion"],
        "checksum": stored.checksum,
        "compiled": d["compiled"],
        "memoryMb": d["memoryMb"],
        "layoutSidecar": d["layoutSidecar"],
        "totalLines": total,
        "truncated": truncated,
        "text": text,
    }))
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditSourceParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(description = "{version, checksum} from read_source (or a previous edit)")]
    pub base: SourceBaseParam,
    #[schemars(
        description = "Exact-text replacements, applied in order, all or nothing. Only the final text has to validate."
    )]
    pub edits: Vec<SourceEdit>,
    #[schemars(description = "Validate without saving (default false)")]
    #[serde(default)]
    pub check_only: bool,
    #[schemars(description = "Return the full new source (default false)")]
    #[serde(default)]
    pub return_text: bool,
    #[schemars(
        description = "Optional linear memory limit in MiB for runs of this version (keeps existing when omitted)"
    )]
    pub memory_mb: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WriteSourceParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(
        description = "{version, checksum} from read_source. Required unless the workflow has no version yet."
    )]
    pub base: Option<SourceBaseParam>,
    #[schemars(description = "The whole workflow source")]
    pub source: String,
    #[schemars(description = "Validate without saving (default false)")]
    #[serde(default)]
    pub check_only: bool,
    #[schemars(
        description = "Optional linear memory limit in MiB for runs of this version (keeps existing when omitted)"
    )]
    pub memory_mb: Option<u32>,
}

/// A conflict's answer: the current version, checksum and source, so the
/// edit can be redone without another read.
fn conflict_answer(current: &Value) -> Value {
    let source = current["source"].as_str().unwrap_or_default();
    let (text, total, _) = number_lines(source, 1, None);
    json!({
        "success": false,
        "error": "conflict",
        "message": "The source changed since it was read. Redo the edit against `current` (its version and checksum are the new base).",
        "current": {
            "version": current["version"],
            "checksum": current["checksum"],
            "totalLines": total,
            "text": text,
        }
    })
}

/// Save `source` through the source route and shape the answer.
#[allow(clippy::too_many_arguments)]
async fn save(
    server: &SmoMcpServer,
    workflow_id: &str,
    base: Option<&SourceBaseParam>,
    source: &str,
    check_only: bool,
    return_text: bool,
    memory_mb: Option<u32>,
) -> Result<CallToolResult, rmcp::ErrorData> {
    validate_path_param("workflow_id", workflow_id)?;
    let mut body = json!({ "source": source, "checkOnly": check_only });
    if let Some(base) = base {
        body["base"] = json!({ "version": base.version, "checksum": base.checksum });
    }
    if let Some(mb) = memory_mb {
        body["memoryMb"] = json!(mb);
    }
    let (status, answer) = api_request_raw(
        server,
        Method::PUT,
        &format!(
            "/api/runtime/workflows/{}/source",
            encode_path_param(workflow_id)
        ),
        Some(body),
    )
    .await?;

    if status == StatusCode::CONFLICT {
        return answer_result(conflict_answer(&answer["current"]));
    }
    if status == StatusCode::BAD_REQUEST && answer.get("validationErrors").is_some() {
        let diagnostics = answer["validationErrors"].clone();
        let excerpt = diagnostics
            .as_array()
            .and_then(|d| d.iter().find_map(|e| e["excerpt"].as_str()))
            .map(str::to_string);
        return answer_result(json!({
            "success": false,
            "error": "invalid",
            "message": answer["message"],
            "diagnostics": diagnostics,
            "excerpt": excerpt,
        }));
    }
    if !status.is_success() {
        let mut refusal = answer;
        refusal["success"] = json!(false);
        return answer_result(refusal);
    }

    let data = &answer["data"];
    let mut out = json!({
        "success": true,
        "saved": data["saved"],
        "version": data["version"],
        "createdVersion": data["createdVersion"],
        "checksum": data["checksum"],
        "warnings": data["warnings"],
    });
    if check_only {
        out["message"] = json!("Valid. Nothing was saved (check_only).");
    }
    if return_text {
        out["text"] = json!(number_lines(source, 1, None).0);
    }
    answer_result(out)
}

pub async fn edit_source(
    server: &SmoMcpServer,
    params: EditSourceParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    if params.edits.is_empty() {
        return answer_result(json!({
            "success": false,
            "error": "no_edits",
            "message": "edits is empty",
        }));
    }
    let stored = match fetch_source(server, &params.workflow_id, None).await? {
        Ok(stored) => stored,
        Err(refusal) => return answer_result(refusal),
    };
    if stored.version != params.base.version || stored.checksum != params.base.checksum {
        return answer_result(conflict_answer(&json!({
            "version": stored.version,
            "checksum": stored.checksum,
            "source": stored.source,
        })));
    }

    let edited = match apply_edits(&stored.source, &params.edits) {
        Ok(edited) => edited,
        Err(failure) => {
            return answer_result(edit_failure_answer(&stored.source, &params.edits, failure));
        }
    };
    save(
        server,
        &params.workflow_id,
        Some(&params.base),
        &edited,
        params.check_only,
        params.return_text,
        params.memory_mb,
    )
    .await
}

fn edit_failure_answer(source: &str, edits: &[SourceEdit], failure: EditFailure) -> Value {
    // Failing edits are reported against the text as it stood after the
    // edits before them.
    let before = |index: usize| apply_edits(source, &edits[..index]).unwrap_or_default();
    match failure {
        EditFailure::EmptyOld { index } => json!({
            "success": false,
            "error": "no_match",
            "editIndex": index,
            "message": format!("edits[{index}].old is empty"),
        }),
        EditFailure::NoMatch { index, near } => {
            let text = before(index);
            let excerpt: String = near
                .iter()
                .map(|&l| excerpt_lines(&text, l.saturating_sub(1), l + 2))
                .collect::<Vec<_>>()
                .join("…\n");
            json!({
                "success": false,
                "error": "no_match",
                "editIndex": index,
                "message": if near.is_empty() {
                    format!("edits[{index}].old does not occur in the source. Re-read it with read_source; the text must match exactly, whitespace included.")
                } else {
                    format!("edits[{index}].old does not occur exactly, but matches with different whitespace at line(s) {near:?}. Copy the text exactly as read_source shows it (without the line-number prefix).")
                },
                "nearLines": near,
                "excerpt": (!excerpt.is_empty()).then_some(excerpt),
            })
        }
        EditFailure::Ambiguous { index, lines } => {
            let text = before(index);
            let excerpt: String = lines
                .iter()
                .take(5)
                .map(|&l| excerpt_lines(&text, l, l + 1))
                .collect::<Vec<_>>()
                .join("…\n");
            json!({
                "success": false,
                "error": "ambiguous_match",
                "editIndex": index,
                "message": format!("edits[{index}].old occurs {} times (lines {lines:?}). Include more surrounding text so it matches once, or set replace_all.", lines.len()),
                "lines": lines,
                "excerpt": excerpt,
            })
        }
    }
}

pub async fn write_source(
    server: &SmoMcpServer,
    params: WriteSourceParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    save(
        server,
        &params.workflow_id,
        params.base.as_ref(),
        &params.source,
        params.check_only,
        false,
        params.memory_mb,
    )
    .await
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchSourceParams {
    #[schemars(description = "Text to find (literal unless regex)")]
    pub pattern: String,
    #[schemars(description = "Treat pattern as a regular expression (default false)")]
    #[serde(default)]
    pub regex: bool,
    #[schemars(description = "Only these workflows (default: all of the tenant's)")]
    pub workflow_ids: Option<Vec<String>>,
    #[schemars(description = "Only workflows in this Space ID (from list_spaces)")]
    pub space_id: Option<String>,
    #[schemars(description = "Only workflows tagged with this secondary-dimension Space ID")]
    pub cut: Option<String>,
    #[schemars(
        description = "Include descendant spaces when space_id is set (default false when space_id is set, true when omitted)"
    )]
    pub deep: Option<bool>,
    #[schemars(description = "'latest' (default) or 'current'")]
    pub version: Option<String>,
    #[schemars(
        description = "Lines of context before and after each match (default 0, at most 10)"
    )]
    pub context: Option<usize>,
    #[schemars(description = "Most matching lines to return (default 100, at most 500)")]
    pub limit: Option<usize>,
}

pub async fn search_source(
    server: &SmoMcpServer,
    params: SearchSourceParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let mut query = vec![format!("pattern={}", urlencoding::encode(&params.pattern))];
    if params.regex {
        query.push("regex=true".into());
    }
    if let Some(ids) = &params.workflow_ids {
        for id in ids {
            validate_path_param("workflow_ids", id)?;
        }
        query.push(format!(
            "workflowIds={}",
            urlencoding::encode(&ids.join(","))
        ));
    }
    if let Some(space_id) = &params.space_id {
        query.push(format!("spaceId={}", urlencoding::encode(space_id)));
    }
    if let Some(cut) = &params.cut {
        query.push(format!("cut={}", urlencoding::encode(cut)));
    }
    if let Some(deep) = params.deep {
        query.push(format!("deep={deep}"));
    }
    if let Some(version) = &params.version {
        query.push(format!("version={}", urlencoding::encode(version)));
    }
    if let Some(context) = params.context {
        query.push(format!("context={context}"));
    }
    if let Some(limit) = params.limit {
        query.push(format!("limit={limit}"));
    }
    let (status, body) = api_request_raw(
        server,
        Method::GET,
        &format!("/api/runtime/workflows/source/search?{}", query.join("&")),
        None,
    )
    .await?;
    if !status.is_success() {
        let mut refusal = body;
        refusal["success"] = json!(false);
        return answer_result(refusal);
    }
    answer_result(body["data"].clone())
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiffVersionsParams {
    #[schemars(description = "Workflow ID")]
    pub workflow_id: String,
    #[schemars(description = "Version to diff from")]
    pub from: i32,
    #[schemars(description = "Version to diff to")]
    pub to: i32,
    #[schemars(description = "Lines of context around each change (default 3)")]
    pub context: Option<usize>,
}

pub async fn diff_versions(
    server: &SmoMcpServer,
    params: DiffVersionsParams,
) -> Result<CallToolResult, rmcp::ErrorData> {
    let from = match fetch_source(server, &params.workflow_id, Some(params.from)).await? {
        Ok(stored) => stored,
        Err(refusal) => return answer_result(refusal),
    };
    let to = match fetch_source(server, &params.workflow_id, Some(params.to)).await? {
        Ok(stored) => stored,
        Err(refusal) => return answer_result(refusal),
    };
    let (unified, added, removed) = unified_diff(
        &from.source,
        &to.source,
        &format!("v{}", params.from),
        &format!("v{}", params.to),
        params.context.unwrap_or(3),
    );
    answer_result(json!({
        "workflowId": params.workflow_id,
        "from": params.from,
        "to": params.to,
        "unified": unified,
        "stats": { "added": added, "removed": removed },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(old: &str, new: &str) -> SourceEdit {
        SourceEdit {
            old: old.into(),
            new: new.into(),
            replace_all: false,
        }
    }

    const SRC: &str = "(ns a)\n(defn run [data]\n  (let [x 1\n        y 1]\n    {:x x}))\n";

    #[test]
    fn lines_are_numbered_as_coding_harnesses_number_them() {
        let (text, total, truncated) = number_lines(SRC, 1, None);
        assert_eq!(total, 5);
        assert!(!truncated);
        assert!(text.starts_with("     1\t(ns a)\n     2\t(defn run [data]\n"));
        let (text, _, _) = number_lines(SRC, 3, Some(1));
        assert_eq!(text, "     3\t  (let [x 1\n");
    }

    #[test]
    fn long_sources_are_truncated_without_a_limit() {
        let long: String = (0..2500).map(|i| format!("; {i}\n")).collect();
        let (text, total, truncated) = number_lines(&long, 1, None);
        assert_eq!(total, 2500);
        assert!(truncated);
        assert_eq!(text.lines().count(), DEFAULT_READ_LINES);
    }

    #[test]
    fn an_edit_that_does_not_match_names_itself() {
        let err = apply_edits(SRC, &[edit("(ns a)", "(ns b)"), edit("nope", "x")]).unwrap_err();
        assert_eq!(
            err,
            EditFailure::NoMatch {
                index: 1,
                near: vec![]
            }
        );
    }

    #[test]
    fn a_whitespace_near_miss_is_reported_with_its_line() {
        let err = apply_edits(SRC, &[edit("(let [x 1 y 1]", "")]).unwrap_err();
        assert_eq!(
            err,
            EditFailure::NoMatch {
                index: 0,
                near: vec![3]
            }
        );
    }

    #[test]
    fn an_ambiguous_edit_lists_its_lines() {
        let err = apply_edits(SRC, &[edit(" 1", " 2")]).unwrap_err();
        assert_eq!(
            err,
            EditFailure::Ambiguous {
                index: 0,
                lines: vec![3, 4]
            }
        );
    }

    #[test]
    fn replace_all_replaces_every_occurrence() {
        let out = apply_edits(
            SRC,
            &[SourceEdit {
                old: " 1".into(),
                new: " 2".into(),
                replace_all: true,
            }],
        )
        .unwrap();
        assert!(out.contains("[x 2\n        y 2]"));
    }

    #[test]
    fn edits_apply_in_order_to_the_text_as_it_stands() {
        let out = apply_edits(SRC, &[edit("x 1", "x 5"), edit("x 5", "x 6")]).unwrap();
        assert!(out.contains("x 6"));
    }

    #[test]
    fn edits_are_all_or_nothing() {
        assert!(apply_edits(SRC, &[edit("(ns a)", "(ns b)"), edit("missing", "")]).is_err());
    }

    #[test]
    fn crlf_in_an_edit_matches_lf_source() {
        let out = apply_edits(SRC, &[edit("(ns a)\r\n(defn", "(ns b)\r\n(defn")]).unwrap();
        assert!(out.starts_with("(ns b)\n(defn"));
    }

    #[test]
    fn an_empty_old_is_refused() {
        assert_eq!(
            apply_edits(SRC, &[edit("", "x")]).unwrap_err(),
            EditFailure::EmptyOld { index: 0 }
        );
    }

    #[test]
    fn diffs_are_unified_with_stats() {
        let (unified, added, removed) =
            unified_diff(SRC, &SRC.replace("y 1", "y 2"), "v1", "v2", 1);
        assert!(unified.contains("--- v1\n+++ v2\n"), "{unified}");
        assert!(
            unified.contains("-        y 1]\n+        y 2]\n"),
            "{unified}"
        );
        assert_eq!((added, removed), (1, 1));
    }
}

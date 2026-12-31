// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Static upgrade compatibility diff over workflow [`Description`]s, [`Tables`],
//! [`OrderTables`], and [`Description::build`].
//!
//! Pure, deterministic, and requiring neither a Wasm runtime module nor a live store,
//! this module classifies what deploying workflow `v2` will do to in-flight durable runs
//! suspended on `v1`:
//!
//! - [`UpgradeCompatibility::FastRestore`]: `build` is unchanged; all in-flight Event
//!   Horizon branch pairs restore directly in O(1).
//! - [`UpgradeCompatibility::SafeReplay`]: `build` changed (pairs fall back to replay),
//!   but every surviving step and site preserves its durability key, provenance, ordinal,
//!   and sequential order (including pure logic edits and reordered parallel branches).
//! - [`UpgradeCompatibility::NeedsAttention`]: replay will not abort, but structural edits
//!   add/remove/rename steps, change concurrency/order, add required inputs, or flip a
//!   discarded sequential `Each` to used.
//! - [`UpgradeCompatibility::Incompatible`]: replay over a `v1` store that reached the
//!   affected step/site will abort with `RECORD_PROVENANCE_MISMATCH` or shift `_e<ordinal>`
//!   keys under an existing step.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use runtara_durable_keys::PassMode;
use runtara_lisp::span::Span;
use runtara_lisp::{EffectDeclarations, parse_workflow};
use runtara_lisp_forms::{Forms, lower_workflow_with};
use runtara_lisp_rt::tables::{Entry, Group, IdFrom, Site, Tables};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::sm::{self, CompiledProgram};
use crate::workflow::{CompileError, Description};

/// Overall compatibility verdict between two workflow versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UpgradeCompatibility {
    /// `build` is unchanged: all in-flight Event Horizon pairs fast-restore in O(1).
    FastRestore,
    /// `build` changed (pairs fall back to record replay), but every surviving step and site
    /// preserves its key, provenance, ordinal, and sequential order.
    SafeReplay,
    /// Replay will not abort, but structural edits add/remove/rename steps, alter order or
    /// concurrency, add required inputs, or flip a discarded sequential `Each` to used.
    NeedsAttention,
    /// Replay over a `v1` store that reached the affected step/site will abort with
    /// `RECORD_PROVENANCE_MISMATCH` or shift `_e<ordinal>` keys under an existing step.
    Incompatible,
}

/// Whether Event Horizon branch pairs (`_c`, `x_c`, `each~i_c`) remain build-compatible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BuildStatus {
    Identical,
    Changed,
    Unknown,
}

/// Severity of one static upgrade finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FindingSeverity {
    Info,
    Warning,
    Breaking,
}

/// Machine-readable category of a static upgrade finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FindingKind {
    // Breaking
    GroupProvenanceChanged,
    SiteEffectChanged,
    SiteOrdinalShifted,
    StepPathDepthChanged,
    // Warning (NeedsAttention)
    StepAdded,
    StepRemoved,
    StepPossibleRename,
    StepParentChanged,
    PassModeChanged,
    SequentialOrderChanged,
    EachResultNowUsed,
    RequiredInputAdded,
    // Info (Safe)
    DerivedIdFragile,
    ParallelBranchesReordered,
    PairsInvalidated,
}

/// One structured difference detected between workflow versions `v1` and `v2`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeFinding {
    pub severity: FindingSeverity,
    pub kind: FindingKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_template: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_span: Option<Span>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_span: Option<Span>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_detail: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rename_candidates: Vec<String>,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// High-level counts for an [`UpgradeReport`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeSummary {
    pub matched_steps: usize,
    pub added_steps: usize,
    pub removed_steps: usize,
    pub breaking_findings: usize,
    pub warning_findings: usize,
    pub info_findings: usize,
}

/// Complete static upgrade compatibility report between `v1` and `v2`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeReport {
    pub compatibility: UpgradeCompatibility,
    pub build_status: BuildStatus,
    pub findings: Vec<UpgradeFinding>,
    pub summary: UpgradeSummary,
}

impl UpgradeReport {
    /// Serialize this report to JSON.
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).expect("UpgradeReport serializes to JSON")
    }
}

/// Compare two compiled [`Description`]s, including exact `build` hashes, source spans,
/// step/site tables, and `OrderTables`.
pub fn diff_descriptions(old: &Description, new: &Description) -> UpgradeReport {
    let old_tables = Tables {
        sites: old.sites.clone(),
        groups: old.steps.clone(),
        fails: old.fails.clone(),
        branches: Vec::new(),
        carried: old.carried.clone(),
    };
    let new_tables = Tables {
        sites: new.sites.clone(),
        groups: new.steps.clone(),
        fails: new.fails.clone(),
        branches: Vec::new(),
        carried: new.carried.clone(),
    };
    let build_status = if old.build == new.build {
        BuildStatus::Identical
    } else {
        BuildStatus::Changed
    };
    diff_internal(
        &old_tables,
        &old.step_spans,
        &old.site_spans,
        &new_tables,
        &new.step_spans,
        &new.site_spans,
        build_status,
    )
}

/// Compare two runtime [`Tables`] directly (e.g. parsed from `Tables::to_runtime_json()`).
///
/// Since no build hash is available, [`UpgradeReport::build_status`] is [`BuildStatus::Unknown`].
pub fn diff_tables(old: &Tables, new: &Tables) -> UpgradeReport {
    diff_internal(old, &[], &[], new, &[], &[], BuildStatus::Unknown)
}

/// Parse, lower (`lower_workflow_with` + `opt` + `sm::lower_to_branches`), verify, and diff
/// two workflow sources without requiring a Wasm runtime module or linker.
pub fn diff_workflows(
    old_source: &str,
    new_source: &str,
    effects: &EffectDeclarations,
    forms: &dyn Forms,
) -> Result<UpgradeReport, CompileError> {
    let old_prog = lower_for_diff(old_source, effects, forms)?;
    let new_prog = lower_for_diff(new_source, effects, forms)?;
    let build_status = if programs_structurally_equal(&old_prog, &new_prog) {
        BuildStatus::Identical
    } else {
        BuildStatus::Changed
    };
    Ok(diff_internal(
        &old_prog.tables,
        &old_prog.step_spans,
        &old_prog.site_spans,
        &new_prog.tables,
        &new_prog.step_spans,
        &new_prog.site_spans,
        build_status,
    ))
}

fn lower_for_diff(
    source: &str,
    effects: &EffectDeclarations,
    forms: &dyn Forms,
) -> Result<CompiledProgram, CompileError> {
    let wf = parse_workflow(source).map_err(|d| CompileError::Parse(Box::new(d)))?;
    let lowered = lower_workflow_with(&wf, effects, forms).map_err(CompileError::Lower)?;
    let optimized = crate::opt::optimize(&lowered);
    let program = sm::lower_to_branches(&optimized, Some(effects), true)?;
    sm::verify_program(&program)
        .map_err(|e| CompileError::Tree(format!("state-machine verifier failed: {e}")))?;
    Ok(program)
}

fn programs_structurally_equal(a: &CompiledProgram, b: &CompiledProgram) -> bool {
    if a.tables.to_runtime_json() != b.tables.to_runtime_json()
        || a.site_live != b.site_live
        || a.branch_live != b.branch_live
        || a.branches.len() != b.branches.len()
    {
        return false;
    }
    a.branches.iter().zip(&b.branches).all(|(ba, bb)| {
        ba.id == bb.id
            && ba.group == bb.group
            && ba.is_each_item == bb.is_each_item
            && ba.defer_error == bb.defer_error
            && ba.num_params == bb.num_params
            && ba.num_slots == bb.num_slots
            && ba.num_buffers == bb.num_buffers
            && ba.entry == bb.entry
            && ba.slot_names == bb.slot_names
            && ba.blocks == bb.blocks
    })
}

/// Canonical provenance string matching `runtara_plug_durable::group_meta`.
fn group_meta(kind: &str, effect: Option<&str>) -> String {
    match effect {
        Some(e) if e != kind => format!("{kind}:{e}"),
        _ => kind.to_string(),
    }
}

/// Build canonical durable key template for group `gid`, e.g. `"each-order~*.charge"` or `"notify.send"`.
fn group_key_template(groups: &[Group], gid: u32) -> String {
    let mut chain = Vec::new();
    let mut cur = Some(gid);
    while let Some(id) = cur {
        chain.push(id);
        cur = groups.get(id as usize).and_then(|g| g.parent);
    }
    chain.reverse();

    let target = &groups[gid as usize];
    let mut segments = Vec::with_capacity(chain.len());
    for (idx, &anc) in chain.iter().enumerate() {
        let g = &groups[anc as usize];
        let mut seg = g.step_id.clone();
        // Count how many pass entries in `target.path` belong to ancestor `anc`.
        if idx + 1 < chain.len() {
            let passes = target
                .path
                .iter()
                .filter(|e| matches!(e, Entry::Pass(p) if *p == anc))
                .count();
            for _ in 0..passes {
                seg.push_str("~*");
            }
        }
        segments.push(seg);
    }
    segments.join(".")
}

fn parent_template(groups: &[Group], gid: u32) -> Option<String> {
    let g = groups.get(gid as usize)?;
    let parent_id = g.parent?;
    let mut base = group_key_template(groups, parent_id);
    let passes = g
        .path
        .iter()
        .filter(|e| matches!(e, Entry::Pass(p) if *p == parent_id))
        .count();
    for _ in 0..passes {
        base.push_str("~*");
    }
    Some(base)
}

fn site_key_template(groups: &[Group], site: &Site) -> String {
    let Some(gid) = site.group else {
        return format!("_e{}", site.ordinal);
    };
    let mut base = group_key_template(groups, gid);
    let inner_passes = site
        .path
        .iter()
        .filter(|e| matches!(e, Entry::Pass(p) if *p == gid))
        .count();
    for _ in 0..inner_passes {
        base.push_str("~*");
    }
    format!("{base}_e{}", site.ordinal)
}

fn pass_depth(path: &[Entry]) -> usize {
    path.iter().filter(|e| matches!(e, Entry::Pass(_))).count()
}

fn format_pass_modes(modes: &[runtara_lisp_rt::tables::OrderPassSpec]) -> String {
    modes
        .iter()
        .map(|p| match p.mode {
            PassMode::Sequential => "sequential".to_string(),
            PassMode::Concurrent => "concurrent".to_string(),
            PassMode::Chunked(n) => format!("chunked({n})"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn diff_internal(
    old: &Tables,
    old_step_spans: &[Option<Span>],
    old_site_spans: &[Option<Span>],
    new: &Tables,
    new_step_spans: &[Option<Span>],
    new_site_spans: &[Option<Span>],
    build_status: BuildStatus,
) -> UpgradeReport {
    let mut findings: Vec<UpgradeFinding> = Vec::new();
    let mut summary = UpgradeSummary::default();

    let old_templates: Vec<String> = (0..old.groups.len() as u32)
        .map(|i| group_key_template(&old.groups, i))
        .collect();
    let new_templates: Vec<String> = (0..new.groups.len() as u32)
        .map(|i| group_key_template(&new.groups, i))
        .collect();

    let old_by_tpl: BTreeMap<&str, u32> = old_templates
        .iter()
        .enumerate()
        .map(|(i, t)| (t.as_str(), i as u32))
        .collect();
    let new_by_tpl: BTreeMap<&str, u32> = new_templates
        .iter()
        .enumerate()
        .map(|(i, t)| (t.as_str(), i as u32))
        .collect();

    let mut matched: Vec<(u32, u32, String)> = Vec::new();
    let mut old_unmatched: Vec<u32> = Vec::new();
    let mut new_unmatched: Vec<u32> = Vec::new();

    for (tpl, &oid) in &old_by_tpl {
        if let Some(&nid) = new_by_tpl.get(tpl) {
            matched.push((oid, nid, (*tpl).to_string()));
        } else {
            old_unmatched.push(oid);
        }
    }
    for (tpl, &nid) in &new_by_tpl {
        if !old_by_tpl.contains_key(tpl) {
            new_unmatched.push(nid);
        }
    }
    summary.matched_steps = matched.len();

    let span_of = |spans: &[Option<Span>], idx: u32| spans.get(idx as usize).copied().flatten();

    // 1. Check matched groups for provenance, pass-mode, and elided-Each result_used changes.
    for (oid, nid, tpl) in &matched {
        let og = &old.groups[*oid as usize];
        let ng = &new.groups[*nid as usize];
        let ometa = group_meta(&og.kind, og.effect.as_deref());
        let nmeta = group_meta(&ng.kind, ng.effect.as_deref());
        if ometa != nmeta {
            findings.push(UpgradeFinding {
                severity: FindingSeverity::Breaking,
                kind: FindingKind::GroupProvenanceChanged,
                step_id: Some(ng.step_id.clone()),
                key_template: Some(tpl.clone()),
                old_span: span_of(old_step_spans, *oid),
                new_span: span_of(new_step_spans, *nid),
                old_detail: Some(ometa.clone()),
                new_detail: Some(nmeta.clone()),
                rename_candidates: Vec::new(),
                message: format!(
                    "step `{tpl}` changed provenance from `{ometa}` to `{nmeta}`: replaying over a v1 record will abort with `RECORD_PROVENANCE_MISMATCH`"
                ),
                hint: Some(format!(
                    "give the new operation a distinct `:id` instead of reusing `{}`",
                    ng.step_id
                )),
            });
        }
        let old_modes: Vec<PassMode> = og.pass_modes.iter().map(|p| p.mode).collect();
        let new_modes: Vec<PassMode> = ng.pass_modes.iter().map(|p| p.mode).collect();
        if old_modes != new_modes {
            findings.push(UpgradeFinding {
                severity: FindingSeverity::Warning,
                kind: FindingKind::PassModeChanged,
                step_id: Some(ng.step_id.clone()),
                key_template: Some(tpl.clone()),
                old_span: span_of(old_step_spans, *oid),
                new_span: span_of(new_step_spans, *nid),
                old_detail: Some(format_pass_modes(&og.pass_modes)),
                new_detail: Some(format_pass_modes(&ng.pass_modes)),
                rename_candidates: Vec::new(),
                message: format!(
                    "step `{tpl}` changed iteration concurrency mode from `[{}]` to `[{}]`",
                    format_pass_modes(&og.pass_modes),
                    format_pass_modes(&ng.pass_modes)
                ),
                hint: Some(
                    "in-flight passes will replay from records rather than restoring branch pairs; verify partial order assumptions".to_string(),
                ),
            });
        }
        // Discarded sequential `Each` buffer elision hazard (`result_used: false -> true`).
        let is_seq_each = og.effect.is_none()
            && og.pass_modes.iter().any(|p| p.mode == PassMode::Sequential)
            && ng.effect.is_none()
            && ng.pass_modes.iter().any(|p| p.mode == PassMode::Sequential)
            && og.kind == "Each"
            && ng.kind == "Each";
        if is_seq_each && !og.result_used && ng.result_used {
            findings.push(UpgradeFinding {
                severity: FindingSeverity::Warning,
                kind: FindingKind::EachResultNowUsed,
                step_id: Some(ng.step_id.clone()),
                key_template: Some(tpl.clone()),
                old_span: span_of(old_step_spans, *oid),
                new_span: span_of(new_step_spans, *nid),
                old_detail: Some("resultUsed=false (elided to null)".to_string()),
                new_detail: Some("resultUsed=true".to_string()),
                rename_candidates: Vec::new(),
                message: format!(
                    "sequential mapping step `{tpl}` previously discarded its result (recording `null` on completion) and is now read in v2"
                ),
                hint: Some(
                    "in-flight runs that already completed this step under v1 will replay `null` instead of a vector; rename the step if it must re-run".to_string(),
                ),
            });
        }
    }

    // 2. Analyze unmatched groups: moved steps, possible renames, added/removed steps.
    let mut old_handled: BTreeSet<u32> = BTreeSet::new();
    let mut new_handled: BTreeSet<u32> = BTreeSet::new();

    // 2a. Same `step_id` moved to a different path/parent.
    for &oid in &old_unmatched {
        let og = &old.groups[oid as usize];
        if let Some(&nid) = new_unmatched.iter().find(|&&nid| {
            !new_handled.contains(&nid) && new.groups[nid as usize].step_id == og.step_id
        }) {
            let ng = &new.groups[nid as usize];
            old_handled.insert(oid);
            new_handled.insert(nid);
            let old_tpl = &old_templates[oid as usize];
            let new_tpl = &new_templates[nid as usize];
            let depth_changed = pass_depth(&og.path) != pass_depth(&ng.path);
            findings.push(UpgradeFinding {
                severity: if depth_changed {
                    FindingSeverity::Breaking
                } else {
                    FindingSeverity::Warning
                },
                kind: if depth_changed {
                    FindingKind::StepPathDepthChanged
                } else {
                    FindingKind::StepParentChanged
                },
                step_id: Some(ng.step_id.clone()),
                key_template: Some(new_tpl.clone()),
                old_span: span_of(old_step_spans, oid),
                new_span: span_of(new_step_spans, nid),
                old_detail: Some(old_tpl.clone()),
                new_detail: Some(new_tpl.clone()),
                rename_candidates: Vec::new(),
                message: format!(
                    "step `{}` moved from `{old_tpl}` to `{new_tpl}`: existing v1 records under `{old_tpl}` will not match",
                    ng.step_id
                ),
                hint: Some(
                    "moving a step across a loop or parent step changes its durability key and causes it to re-execute on replay".to_string(),
                ),
            });
        }
    }

    // 2b. Possible renames: same parent template + same provenance.
    let remaining_old: Vec<u32> = old_unmatched
        .iter()
        .copied()
        .filter(|id| !old_handled.contains(id))
        .collect();
    let remaining_new: Vec<u32> = new_unmatched
        .iter()
        .copied()
        .filter(|id| !new_handled.contains(id))
        .collect();

    let mut renamed_old_ids: BTreeSet<u32> = BTreeSet::new();
    for &nid in &remaining_new {
        let ng = &new.groups[nid as usize];
        let nparent = parent_template(&new.groups, nid);
        let nmeta = group_meta(&ng.kind, ng.effect.as_deref());
        let candidates: Vec<(u32, String)> = remaining_old
            .iter()
            .filter_map(|&oid| {
                let og = &old.groups[oid as usize];
                let oparent = parent_template(&old.groups, oid);
                let ometa = group_meta(&og.kind, og.effect.as_deref());
                (oparent == nparent && ometa == nmeta)
                    .then(|| (oid, old_templates[oid as usize].clone()))
            })
            .collect();
        if !candidates.is_empty() {
            for (oid, _) in &candidates {
                renamed_old_ids.insert(*oid);
            }
            let cand_keys: Vec<String> = candidates.iter().map(|(_, k)| k.clone()).collect();
            let first_old = candidates[0].0;
            findings.push(UpgradeFinding {
                severity: FindingSeverity::Warning,
                kind: FindingKind::StepPossibleRename,
                step_id: Some(ng.step_id.clone()),
                key_template: Some(new_templates[nid as usize].clone()),
                old_span: span_of(old_step_spans, first_old),
                new_span: span_of(new_step_spans, nid),
                old_detail: Some(cand_keys.join(", ")),
                new_detail: Some(format!(
                    "{nmeta} (resultUsed={}, caught={})",
                    ng.result_used, ng.caught
                )),
                rename_candidates: cand_keys.clone(),
                message: format!(
                    "new step `{}` matches removed v1 step(s) [{}] with provenance `{nmeta}` (possible rename)",
                    new_templates[nid as usize],
                    cand_keys.join(", ")
                ),
                hint: Some(
                    "if this is a rename, map the v1 record key to the new step ID during migration so the step does not re-execute".to_string(),
                ),
            });
            summary.added_steps += 1;
        } else {
            findings.push(UpgradeFinding {
                severity: FindingSeverity::Warning,
                kind: FindingKind::StepAdded,
                step_id: Some(ng.step_id.clone()),
                key_template: Some(new_templates[nid as usize].clone()),
                old_span: None,
                new_span: span_of(new_step_spans, nid),
                old_detail: None,
                new_detail: Some(format!(
                    "{nmeta} (resultUsed={}, caught={})",
                    ng.result_used, ng.caught
                )),
                rename_candidates: Vec::new(),
                message: format!(
                    "step `{}` (`{nmeta}`) was added in v2 (resultUsed={}, caught={})",
                    new_templates[nid as usize], ng.result_used, ng.caught
                ),
                hint: (!ng.result_used).then(|| {
                    "step result is unused (`resultUsed=false`): an operator can safely record a skipped sentinel if this step must not run for already-started runs".to_string()
                }),
            });
            summary.added_steps += 1;
        }
    }

    for &oid in &remaining_old {
        let og = &old.groups[oid as usize];
        summary.removed_steps += 1;
        if renamed_old_ids.contains(&oid) {
            continue;
        }
        let ometa = group_meta(&og.kind, og.effect.as_deref());
        findings.push(UpgradeFinding {
            severity: FindingSeverity::Warning,
            kind: FindingKind::StepRemoved,
            step_id: Some(og.step_id.clone()),
            key_template: Some(old_templates[oid as usize].clone()),
            old_span: span_of(old_step_spans, oid),
            new_span: None,
            old_detail: Some(ometa.clone()),
            new_detail: None,
            rename_candidates: Vec::new(),
            message: format!(
                "v1 step `{}` (`{ometa}`) was removed in v2: completed runs may leave an orphaned record",
                old_templates[oid as usize]
            ),
            hint: None,
        });
    }

    // 3. Site-level diff (provenance, ordinal shifts, and newly required inputs).
    let old_sites_by_tpl: BTreeMap<String, (usize, &Site)> = old
        .sites
        .iter()
        .enumerate()
        .map(|(i, s)| (site_key_template(&old.groups, s), (i, s)))
        .collect();
    let new_sites_by_tpl: BTreeMap<String, (usize, &Site)> = new
        .sites
        .iter()
        .enumerate()
        .map(|(i, s)| (site_key_template(&new.groups, s), (i, s)))
        .collect();

    // Group new sites by group template to distinguish ordinal shifts from outright effect swaps.
    let mut new_effects_in_group: BTreeMap<Option<String>, BTreeSet<&str>> = BTreeMap::new();
    for s in &new.sites {
        let gtpl = s.group.map(|g| new_templates[g as usize].clone());
        new_effects_in_group
            .entry(gtpl)
            .or_default()
            .insert(s.effect.as_str());
    }

    for (stpl, &(oi, os)) in &old_sites_by_tpl {
        let Some(&(ni, ns)) = new_sites_by_tpl.get(stpl) else {
            continue;
        };
        let step_id = ns.group.map(|g| new.groups[g as usize].step_id.clone());
        let group_tpl = ns.group.map(|g| new_templates[g as usize].clone());
        // Skip reporting redundant site mismatch if the enclosing group itself already changed provenance.
        let group_provenance_already_broken = group_tpl.as_ref().is_some_and(|gt| {
            findings.iter().any(|f| {
                f.kind == FindingKind::GroupProvenanceChanged
                    && f.key_template.as_deref() == Some(gt.as_str())
            })
        });
        if os.effect != ns.effect && !group_provenance_already_broken {
            let shifted = new_effects_in_group
                .get(&group_tpl)
                .is_some_and(|effs| effs.contains(os.effect.as_str()));
            findings.push(UpgradeFinding {
                severity: FindingSeverity::Breaking,
                kind: if shifted {
                    FindingKind::SiteOrdinalShifted
                } else {
                    FindingKind::SiteEffectChanged
                },
                step_id,
                key_template: Some(stpl.clone()),
                old_span: span_of(old_site_spans, oi as u32),
                new_span: span_of(new_site_spans, ni as u32),
                old_detail: Some(os.effect.clone()),
                new_detail: Some(ns.effect.clone()),
                rename_candidates: Vec::new(),
                message: if shifted {
                    format!(
                        "effect site `{stpl}` shifted ordinal (`{}` -> `{}`): inserting or removing an effect before an existing one in the same step breaks in-progress replay",
                        os.effect, ns.effect
                    )
                } else {
                    format!(
                        "effect site `{stpl}` changed effect from `{}` to `{}`: replay over a v1 record will abort with `RECORD_PROVENANCE_MISMATCH`",
                        os.effect, ns.effect
                    )
                },
                hint: Some(
                    "append new effects after existing ones or move the change into a separate step with its own `:id`".to_string(),
                ),
            });
        } else if os.effect == ns.effect {
            let old_req: BTreeSet<&str> = os.required.iter().map(|r| r.name.as_str()).collect();
            let added_req: Vec<&str> = ns
                .required
                .iter()
                .map(|r| r.name.as_str())
                .filter(|name| !old_req.contains(name))
                .collect();
            if !added_req.is_empty() {
                findings.push(UpgradeFinding {
                    severity: FindingSeverity::Warning,
                    kind: FindingKind::RequiredInputAdded,
                    step_id,
                    key_template: Some(stpl.clone()),
                    old_span: span_of(old_site_spans, oi as u32),
                    new_span: span_of(new_site_spans, ni as u32),
                    old_detail: None,
                    new_detail: Some(added_req.join(", ")),
                    rename_candidates: Vec::new(),
                    message: format!(
                        "effect site `{stpl}` (`{}`) gained new required input(s): {}",
                        ns.effect,
                        added_req.join(", ")
                    ),
                    hint: Some(
                        "already-recorded calls replay before required-input checks, but unrecorded calls on in-flight runs without these inputs will fail with `STEP_REQUIRED_INPUT_MISSING`/`NULL`".to_string(),
                    ),
                });
            }
        }
    }

    // 4. Sibling execution-order diff via `OrderTables` (`seq_rank`).
    let old_order = old.to_order_tables();
    let new_order = new.to_order_tables();
    let mut matched_by_parent: BTreeMap<Option<String>, Vec<(u32, u32, &str)>> = BTreeMap::new();
    for (oid, nid, tpl) in &matched {
        let p = parent_template(&new.groups, *nid);
        matched_by_parent
            .entry(p)
            .or_default()
            .push((*oid, *nid, tpl.as_str()));
    }
    for siblings in matched_by_parent.values() {
        for i in 0..siblings.len() {
            for j in (i + 1)..siblings.len() {
                let (oa, na, tpla) = siblings[i];
                let (ob, nb, tplb) = siblings[j];
                let old_cmp = old_order.groups[oa as usize]
                    .seq_rank
                    .cmp(&old_order.groups[ob as usize].seq_rank);
                let new_cmp = new_order.groups[na as usize]
                    .seq_rank
                    .cmp(&new_order.groups[nb as usize].seq_rank);
                if old_cmp == Ordering::Equal && new_cmp == Ordering::Equal {
                    if (oa < ob) != (na < nb) {
                        findings.push(UpgradeFinding {
                            severity: FindingSeverity::Info,
                            kind: FindingKind::ParallelBranchesReordered,
                            step_id: None,
                            key_template: Some(format!("{tpla}, {tplb}")),
                            old_span: span_of(old_step_spans, oa),
                            new_span: span_of(new_step_spans, na),
                            old_detail: None,
                            new_detail: None,
                            rename_candidates: Vec::new(),
                            message: format!(
                                "concurrent parallel branches `{tpla}` and `{tplb}` were reordered (safe: keys use step IDs and stay concurrent)"
                            ),
                            hint: None,
                        });
                    }
                } else if old_cmp != new_cmp {
                    findings.push(UpgradeFinding {
                        severity: FindingSeverity::Warning,
                        kind: FindingKind::SequentialOrderChanged,
                        step_id: Some(new.groups[na as usize].step_id.clone()),
                        key_template: Some(format!("{tpla} <-> {tplb}")),
                        old_span: span_of(old_step_spans, oa),
                        new_span: span_of(new_step_spans, na),
                        old_detail: Some(format!("{old_cmp:?}")),
                        new_detail: Some(format!("{new_cmp:?}")),
                        rename_candidates: Vec::new(),
                        message: format!(
                            "relative execution order between `{tpla}` and `{tplb}` changed (`{old_cmp:?}` -> `{new_cmp:?}`)"
                        ),
                        hint: Some(
                            "runs paused between these steps will encounter the reordered step before its recorded successor".to_string(),
                        ),
                    });
                }
            }
        }
    }

    // 5. Note any derived-ID steps in `new` (Info only) and build-change pair invalidation.
    for (nid, ng) in new.groups.iter().enumerate() {
        if ng.id_from == IdFrom::Derived && new_unmatched.contains(&(nid as u32)) {
            findings.push(UpgradeFinding {
                severity: FindingSeverity::Info,
                kind: FindingKind::DerivedIdFragile,
                step_id: Some(ng.step_id.clone()),
                key_template: Some(new_templates[nid].clone()),
                old_span: None,
                new_span: span_of(new_step_spans, nid as u32),
                old_detail: None,
                new_detail: None,
                rename_candidates: Vec::new(),
                message: format!(
                    "new step `{}` uses a derived ID (`idFrom=derived`): adding another call of the same effect later will require explicit `:id`s",
                    new_templates[nid]
                ),
                hint: Some("bind the step to a descriptive name or set `^{:id \"...\"}`".to_string()),
            });
        }
    }

    if build_status == BuildStatus::Changed {
        findings.push(UpgradeFinding {
            severity: FindingSeverity::Info,
            kind: FindingKind::PairsInvalidated,
            step_id: None,
            key_template: None,
            old_span: None,
            new_span: None,
            old_detail: None,
            new_detail: None,
            rename_candidates: Vec::new(),
            message: "compiled build changed: in-flight Event Horizon branch pairs will fall back to record replay".to_string(),
            hint: None,
        });
    }

    for f in &findings {
        match f.severity {
            FindingSeverity::Breaking => summary.breaking_findings += 1,
            FindingSeverity::Warning => summary.warning_findings += 1,
            FindingSeverity::Info => summary.info_findings += 1,
        }
    }

    let compatibility = if summary.breaking_findings > 0 {
        UpgradeCompatibility::Incompatible
    } else if summary.warning_findings > 0 {
        UpgradeCompatibility::NeedsAttention
    } else if build_status == BuildStatus::Identical {
        UpgradeCompatibility::FastRestore
    } else {
        UpgradeCompatibility::SafeReplay
    };

    UpgradeReport {
        compatibility,
        build_status,
        findings,
        summary,
    }
}

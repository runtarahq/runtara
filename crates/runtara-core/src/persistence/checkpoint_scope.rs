// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Where a checkpoint sits in its run, and which rows recording it makes
//! obsolete.
//!
//! A run's records are kept under durability keys (`runtara_durable_keys`,
//! from the Runtara Lisp compiler's repository, the one place keys are built
//! and read). A key is the frames of the steps around the record, outermost
//! first, each with the pass it is on, and which record of the innermost step
//! it is:
//!
//! ```text
//! each-order~3.charge       step `charge`'s result, on pass 3 of `each-order`
//! each-order~3.charge_e7    effect site 7 of `charge` on that pass
//! each-order_d              the deadline row of `each-order`
//! approve_w                 the wait of step `approve`
//! ```
//!
//! A row's *scope* is its key without the record: the frame path
//! ([`scope`]). Everything a step leaves is under its frame path, and the
//! separators never occur in a step ID, so a byte prefix that ends in a
//! separator never takes in a sibling (`each-order` and `each-order-2`).
//!
//! Once a step's result is recorded, replay reads that row first and never
//! enters the step again, so the rows the step left are dead: its own records
//! (the rows at exactly its frame path) and everything inside it, on every
//! pass (the scopes under `X.` and `X~`). [`closure`] names them for a
//! recorded key, and the store deletes them in the transaction that records
//! it. A crash before that commit leaves the inner rows for replay to resume
//! from; after it, the result row answers.
//!
//! Two kinds of record are kept when the step around them is done, and have
//! no scope: a state write (`s`) and a wait (`w`). A retry from a step finds
//! by them the state write, the input request and the wait it clears
//! (`RetryRecordTarget`).
//!
//! A step view's scope id, the pass a step reports itself in, is a frame path
//! too: the frames around the step up to the innermost one on a pass
//! (`each-order~3`, `rows~0.while-1~2`). The scope-id matchers below are
//! tests on those frames.

use runtara_durable_keys::{self as keys, Frame, Key, Kind, Prefix};

use crate::error::CoreError;

/// Longest scope a store keeps. A btree entry holds about 2.7 KB, so a row
/// with a longer scope is kept unscoped, and is never collapsed.
pub const MAX_SCOPE_BYTES: usize = 2048;

/// Whether a record of `kind` is kept when the step around it is done: a
/// state write's and a wait's, which a retry from a step finds the run's
/// other records by.
fn kept(kind: Kind) -> bool {
    matches!(kind, Kind::State | Kind::Wait)
}

/// The scope of `checkpoint_id`: its frame path. `None` for a text that is
/// no durability key, a record outside every step (`_e4`), a record that is
/// kept when its step is done (a state write or a wait), and a frame path
/// longer than [`MAX_SCOPE_BYTES`]. A row with no scope is never collapsed.
pub fn scope(checkpoint_id: &str) -> Option<String> {
    let key = keys::parse(checkpoint_id).ok()?;
    if key.record().is_some_and(|record| kept(record.kind())) {
        return None;
    }
    let path = key.frame_path();
    (!path.is_empty()).then_some(path).and_then(bounded)
}

/// What recording a step's result makes obsolete: the rows its step owns,
/// and everything inside the step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeClosure {
    /// The step's frame path: the scope of the rows the step keeps for
    /// itself (`X_…`). The result row has it too, and a store keeps the row
    /// being recorded.
    pub owned: String,
    /// The ranges of every scope inside the step, on every pass: `X.` and
    /// `X~` (`runtara_durable_keys::inside`). A store deletes both.
    pub inner: [Prefix; 2],
    /// The calling step, when `inner` is a namespace another step may share
    /// (see [`SharedChildSteps`]). A durability key names each step by an ID
    /// no other step of the run's program has, so no closure names one.
    pub child_step: Option<String>,
}

impl ScopeClosure {
    /// Whether a row at `scope` is obsolete. A store keeps the row being
    /// recorded whatever this says.
    pub fn covers(&self, scope: &str) -> bool {
        scope == self.owned || self.inner.iter().any(|range| range.contains(scope))
    }

    /// [`Self::covers`] in a run that knows `shared`: the step's own rows
    /// always go, its inner rows only when no other step can share them.
    pub fn covers_in(&self, scope: &str, shared: &SharedChildSteps) -> bool {
        scope == self.owned
            || (self.deletes_inner(shared) && self.inner.iter().any(|range| range.contains(scope)))
    }

    /// Whether the rows under `inner` go in a run that knows `shared`.
    pub fn deletes_inner(&self, shared: &SharedChildSteps) -> bool {
        self.child_step
            .as_deref()
            .is_none_or(|step| !shared.keeps(step))
    }

    /// Each range of `inner` as a half-open byte range `[low, high)`, for an
    /// index range scan under a bytewise ("C") collation.
    pub fn inner_bounds(&self) -> [(&str, String); 2] {
        let [frames, passes] = &self.inner;
        [
            (frames.as_str(), frames.end()),
            (passes.as_str(), passes.end()),
        ]
    }
}

/// The steps of a run whose child namespace another step may share. A run
/// of a workflow compiled by the Runtara Lisp compiler has none: its steps'
/// IDs are unique, and every key names its steps by them. Unknown (the
/// default) lists every step, and then a closure that names a step keeps its
/// inner rows; no closure names one ([`ScopeClosure::child_step`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SharedChildSteps(Option<std::collections::BTreeSet<String>>);

impl SharedChildSteps {
    /// Nothing is known: every child namespace is kept.
    pub fn unknown() -> Self {
        Self(None)
    }

    /// Exactly `steps` may share their child namespace.
    pub fn known<S: Into<String>>(steps: impl IntoIterator<Item = S>) -> Self {
        Self(Some(steps.into_iter().map(Into::into).collect()))
    }

    /// The listed steps, or `None` when unknown.
    pub fn steps(&self) -> Option<&std::collections::BTreeSet<String>> {
        self.0.as_ref()
    }

    /// Whether `step`'s child namespace must be kept.
    pub fn keeps(&self, step: &str) -> bool {
        self.0.as_ref().is_none_or(|steps| steps.contains(step))
    }
}

/// The closure for a row recorded as `checkpoint_id`: `Some` for a step's
/// result (a key with no record), whose step replay never enters again. A
/// record of a step (an effect, an attempt, a deadline row) closes nothing,
/// so a failed attempt never deletes the work a retry will reuse.
pub fn closure(checkpoint_id: &str) -> Option<ScopeClosure> {
    let key = keys::parse(checkpoint_id).ok()?;
    if key.record().is_some() {
        return None;
    }
    let path = bounded(key.frame_path())?;
    Some(ScopeClosure {
        inner: keys::inside(&path),
        owned: path,
        child_step: None,
    })
}

/// The key of retry record `attempt` of the step whose result is
/// `checkpoint_id`: `X_r<attempt>`. Refused for a text that is no step's
/// result: no durability key, a record, or an attempt below zero.
pub fn retry_record_key(checkpoint_id: &str, attempt: i32) -> Result<String, CoreError> {
    let refused = |why: String| CoreError::ValidationError {
        field: "checkpointId".into(),
        message: format!("a retry attempt is recorded of a step's result: {why}"),
    };
    let key = keys::parse(checkpoint_id).map_err(|e| refused(e.to_string()))?;
    if key.record().is_some() {
        return Err(refused(format!("`{checkpoint_id}` is a record of a step")));
    }
    let attempt = u32::try_from(attempt).map_err(|_| refused(format!("attempt {attempt}")))?;
    let record =
        keys::Record::new(Kind::Retry, Some(attempt)).map_err(|e| refused(e.to_string()))?;
    Key::new(key.frames().to_vec(), Some(record))
        .map(|key| key.to_string())
        .map_err(|e| refused(e.to_string()))
}

/// The step id of the outermost step around `checkpoint_id`, or `None` for a
/// text that is no durability key and a record outside every step.
pub fn root_step_id(checkpoint_id: &str) -> Option<String> {
    let key = keys::parse(checkpoint_id).ok()?;
    key.frames()
        .first()
        .map(|frame| frame.step_id().to_string())
}

/// The step `checkpoint_id` is a record of (its innermost frame's), and the
/// step that counts each pass around it, outermost first: one entry for each
/// pass of each frame before the step's own. `None` for a text that is no
/// durability key and a record outside every step.
pub fn step_id_and_loop_path(checkpoint_id: &str) -> Option<(String, Vec<String>)> {
    let key = keys::parse(checkpoint_id).ok()?;
    let (step, around) = key.frames().split_last()?;
    Some((step.step_id().to_string(), passes(around)))
}

/// The step that counts each pass of `frames`, outermost first.
fn passes(frames: &[Frame]) -> Vec<String> {
    frames
        .iter()
        .flat_map(|frame| std::iter::repeat_n(frame.step_id().to_string(), frame.passes().len()))
        .collect()
}

/// Whether one of `frames` is the step `step_id` at the passes `loop_ids`:
/// the passes of the frames before it are counted by `loop_ids`, in order.
/// Everything at or inside the step passes through it.
fn passes_through(frames: &[Frame], step_id: &str, loop_ids: &[&str]) -> bool {
    let mut counted: Vec<&str> = Vec::new();
    for frame in frames {
        if frame.step_id() == step_id && counted == loop_ids {
            return true;
        }
        counted.extend(std::iter::repeat_n(frame.step_id(), frame.passes().len()));
    }
    false
}

fn loop_ids(loop_path: &[(String, String)]) -> Vec<&str> {
    loop_path.iter().map(|(_, id)| id.as_str()).collect()
}

/// Whether `checkpoint_id` is a record of one of `targets`, or of a step
/// inside one: the frames of its key pass through the target's step at the
/// target's passes. A loop path names its steps by ID; their types are not
/// part of a key.
pub fn checkpoint_matches_targets(checkpoint_id: &str, targets: &[super::RetryStepTarget]) -> bool {
    let Ok(key) = keys::parse(checkpoint_id) else {
        return false;
    };
    targets
        .iter()
        .any(|t| passes_through(key.frames(), &t.step_id, &loop_ids(&t.loop_path)))
}

/// The frames of a scope id, when it is one: a frame path, with no record.
fn scope_frames(scope_id: &str) -> Option<Vec<Frame>> {
    keys::parse(scope_id)
        .ok()
        .filter(|key| key.record().is_none())
        .map(|key| key.frames().to_vec())
}

fn scope_ancestry_details(
    scope_id: &str,
    scope_parent: &std::collections::HashMap<String, Option<String>>,
    scope_step: &std::collections::HashMap<String, String>,
) -> (Vec<String>, bool) {
    let mut chain = Vec::new();
    let mut cur = Some(scope_id.to_string());
    let mut hops = 0usize;
    let mut complete = true;
    while let Some(id) = cur {
        if hops > 64 {
            complete = false;
            break;
        }
        hops += 1;
        if let Some(sid) = scope_step.get(&id) {
            chain.push(sid.clone());
        } else {
            complete = false;
        }
        cur = scope_parent.get(&id).and_then(|p| p.clone());
    }
    chain.reverse();
    (chain, complete)
}

/// Return `true` if `scope_id` is the pass of exactly the loops `loop_path`
/// names: the steps that count its passes are those of `loop_path`, in
/// order. `scope_parent` and `scope_step`, where known, are the scopes'
/// ancestry from `scope_enter` events, which take precedence.
pub fn scope_id_matches_loop_path(
    scope_id: &str,
    loop_path: &[(String, String)],
    scope_parent: Option<&std::collections::HashMap<String, Option<String>>>,
    scope_step: Option<&std::collections::HashMap<String, String>>,
) -> bool {
    if loop_path.is_empty() {
        return false;
    }
    let ids = loop_ids(loop_path);
    if let (Some(parents), Some(steps)) = (scope_parent, scope_step) {
        let (chain, complete) = scope_ancestry_details(scope_id, parents, steps);
        if !chain.is_empty() {
            if complete {
                return chain.iter().map(String::as_str).eq(ids.iter().copied());
            }
            if let Some(leaf_step) = steps.get(scope_id)
                && Some(leaf_step.as_str()) != ids.last().copied()
            {
                return false;
            }
        }
    }
    scope_frames(scope_id).is_some_and(|frames| passes(&frames) == ids)
}

/// Return `true` if `scope_id` is inside (or opens) the scope of `target`:
/// its frames pass through `target`'s step at `target`'s passes.
pub fn scope_id_passes_through_target(
    scope_id: &str,
    target: &super::RetryStepTarget,
    scope_parent: Option<&std::collections::HashMap<String, Option<String>>>,
    scope_step: Option<&std::collections::HashMap<String, String>>,
) -> bool {
    let mut prefix_ids = loop_ids(&target.loop_path);
    if let (Some(parents), Some(steps)) = (scope_parent, scope_step) {
        let (chain, complete) = scope_ancestry_details(scope_id, parents, steps);
        if !chain.is_empty() {
            prefix_ids.push(target.step_id.as_str());
            let chain_matches = chain.len() >= prefix_ids.len()
                && chain[..prefix_ids.len()]
                    .iter()
                    .map(String::as_str)
                    .eq(prefix_ids.iter().copied());
            if complete || chain_matches {
                return chain_matches;
            }
            prefix_ids.pop();
        }
    }
    scope_frames(scope_id)
        .is_some_and(|frames| passes_through(&frames, &target.step_id, &prefix_ids))
}

/// Return `true` if `scope_id` is the pass of a loop: a frame path with at
/// least one pass, as opposed to an opaque scope string.
pub fn is_structured_scope_id(scope_id: &str) -> bool {
    scope_frames(scope_id).is_some_and(|frames| frames.iter().any(|f| !f.passes().is_empty()))
}

pub use runtara_dsl::lisp_steps::{pass_scope, pass_scopes};

/// Whether `checkpoint_id` is a state write's record (`s`), whose
/// `SHA-256(checkpoint_id)` is an `instance_state_writes.operation_id`.
pub fn is_state_checkpoint_kind(checkpoint_id: &str) -> bool {
    keys::parse(checkpoint_id)
        .ok()
        .and_then(|key| key.record())
        .is_some_and(|record| record.kind() == Kind::State)
}

/// Whether `checkpoint_id` is a branch capture pair (`_c`, `x_c`, `each~i_c`):
/// mutable (latest-write-wins) resumable state, cleared on retry-from-step,
/// run upgrade, and terminal instance transitions, and hidden from user-facing
/// checkpoint listings.
pub fn is_capture_checkpoint(checkpoint_id: &str) -> bool {
    keys::parse(checkpoint_id)
        .ok()
        .and_then(|key| key.record())
        .is_some_and(|record| record.kind() == Kind::Capture)
}

/// The 64-char lowercase hex `SHA-256` of a key: a state write's
/// `operation_id`, a wait's id, an operation's `op_hash`.
pub fn state_operation_id_hash(key: &str) -> String {
    use sha2::{Digest, Sha256};

    let digest = Sha256::digest(key.as_bytes());
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn bounded(scope: String) -> Option<String> {
    (scope.len() <= MAX_SCOPE_BYTES).then_some(scope)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn target(step: &str, loops: &[&str]) -> super::super::RetryStepTarget {
        super::super::RetryStepTarget {
            step_id: step.into(),
            loop_path: loops
                .iter()
                .map(|id| ("While".to_string(), id.to_string()))
                .collect(),
        }
    }

    #[test]
    fn a_row_s_scope_is_its_frame_path() {
        assert_eq!(scope("charge").as_deref(), Some("charge"));
        assert_eq!(scope("charge_a2").as_deref(), Some("charge"));
        assert_eq!(
            scope("each-order~3.lines~0.charge_e7").as_deref(),
            Some("each-order~3.lines~0.charge")
        );
        assert_eq!(scope("each-order_d").as_deref(), Some("each-order"));
        assert_eq!(scope("notify.send").as_deref(), Some("notify.send"));
    }

    #[test]
    fn kept_records_and_records_outside_every_step_have_no_scope() {
        for kept in [
            "approve_w",
            "approve_w2",
            "save_s",
            "rows~1.note_s",
            "_e4",
            "_c",
        ] {
            assert_eq!(scope(kept), None, "{kept}");
        }
    }

    #[test]
    fn capture_checkpoints_are_identified_and_scoped() {
        for capture in ["_c", "branch_c", "each-order~3_c", "outer.inner_c"] {
            assert!(is_capture_checkpoint(capture), "{capture}");
            assert!(closure(capture).is_none(), "{capture}");
        }
        for non_capture in [
            "charge",
            "charge_e0",
            "approve_w",
            "save_s",
            "_e4",
            "not_c1",
        ] {
            assert!(!is_capture_checkpoint(non_capture), "{non_capture}");
        }
        assert_eq!(scope("_c"), None);
        assert_eq!(scope("branch_c").as_deref(), Some("branch"));
        assert_eq!(scope("each-order~3_c").as_deref(), Some("each-order~3"));
        let branch_closure = closure("branch").expect("step result has a closure");
        assert!(branch_closure.covers(scope("branch_c").as_deref().unwrap()));
        let each_closure = closure("each-order").expect("each result has a closure");
        assert!(each_closure.covers(scope("each-order~3_c").as_deref().unwrap()));
    }

    #[test]
    fn texts_outside_the_grammar_have_no_scope_and_close_nothing() {
        for text in [
            "",
            "Charge",
            "a/b",
            "g/1/0",
            "e/3=",
            "charge:attempt:2",
            "[\"agent\",\"wf\"]",
            "charge_x1",
            "charge_e",
            "charge_d1",
            "each~03.charge",
            "a__b",
            "charge_",
        ] {
            assert_eq!(scope(text), None, "{text}");
            assert_eq!(closure(text), None, "{text}");
            assert_eq!(root_step_id(text), None, "{text}");
        }
    }

    #[test]
    fn a_scope_longer_than_the_bound_is_not_kept() {
        let long = vec!["a".repeat(64); 40].join(".");
        assert!(long.len() > MAX_SCOPE_BYTES);
        assert_eq!(scope(&long), None);
        assert_eq!(closure(&long), None);
    }

    #[test]
    fn a_step_s_result_closes_its_own_records_and_everything_inside_it() {
        let closure = closure("each-order").unwrap();
        assert_eq!(closure.owned, "each-order");
        assert_eq!(closure.child_step, None);
        let [frames, passes] = closure.inner_bounds();
        assert_eq!(frames, ("each-order.", "each-order/".to_string()));
        assert_eq!(passes, ("each-order~", "each-order\u{7f}".to_string()));
        for dead in [
            "each-order_d",
            "each-order_e2",
            "each-order~0.charge",
            "each-order~3.lines~0.charge_e7",
            "each-order~3_e1",
            "each-order.send",
        ] {
            assert!(closure.covers(&scope(dead).unwrap()), "{dead}");
        }
        // A sibling whose ID starts as this one's, and steps elsewhere.
        for alive in [
            "each-order-2",
            "each-order-2_d",
            "each-order-2~0.charge",
            "other~0.each-order",
            "each",
        ] {
            assert!(!closure.covers(&scope(alive).unwrap()), "{alive}");
        }
        // Records kept when the step is done have no scope to cover.
        assert_eq!(scope("each-order~3.approve_w"), None);
    }

    #[test]
    fn only_a_step_s_result_closes_anything() {
        for record in ["charge_a2", "charge_e7", "charge_d", "charge_w", "_e4"] {
            assert_eq!(closure(record), None, "{record}");
        }
        let nested = closure("rows~2.while-1").unwrap();
        assert_eq!(nested.owned, "rows~2.while-1");
        assert!(nested.covers("rows~2.while-1~0.call-3"));
        assert!(!nested.covers("rows~1.while-1~0.call-3"));
    }

    #[test]
    fn a_closure_keeps_shared_inner_rows_only_where_it_names_a_step() {
        let mut closure = closure("call").unwrap();
        let unknown = SharedChildSteps::unknown();
        assert!(closure.covers_in("call.child", &unknown));
        closure.child_step = Some("call".into());
        assert!(!closure.covers_in("call.child", &unknown));
        assert!(closure.covers_in("call", &unknown));
        assert!(closure.covers_in("call.child", &SharedChildSteps::known(["other"])));
    }

    #[test]
    fn the_root_step_and_the_loop_path_come_from_the_frames() {
        assert_eq!(
            root_step_id("each-order~3.charge_e7").as_deref(),
            Some("each-order")
        );
        assert_eq!(
            step_id_and_loop_path("rows~0.while-1~2~5.note_s"),
            Some((
                "note".to_string(),
                vec!["rows".into(), "while-1".into(), "while-1".into()]
            ))
        );
        assert_eq!(
            step_id_and_loop_path("priced.priced-order"),
            Some(("priced-order".to_string(), Vec::new()))
        );
        assert_eq!(step_id_and_loop_path("_e3"), None);
    }

    #[test]
    fn a_target_takes_in_its_step_s_records_and_everything_inside_it() {
        let targets = [target("charge", &["rows"])];
        for hit in [
            "rows~0.charge",
            "rows~3.charge_e7",
            "rows~3.charge~1_e7",
            "rows~3.charge.send",
        ] {
            assert!(checkpoint_matches_targets(hit, &targets), "{hit}");
        }
        for miss in ["charge", "rows~0.charge-2", "other~0.charge", "rows", "_e1"] {
            assert!(!checkpoint_matches_targets(miss, &targets), "{miss}");
        }
        let root = [target("rows", &[])];
        assert!(checkpoint_matches_targets("rows", &root));
        assert!(checkpoint_matches_targets("rows~4.charge_e7", &root));
        assert!(checkpoint_matches_targets("rows_d", &root));
        assert!(!checkpoint_matches_targets("rows-2", &root));
    }

    #[test]
    fn a_scope_id_matches_the_loops_counting_its_passes() {
        let path = |ids: &[&str]| -> Vec<(String, String)> {
            ids.iter()
                .map(|id| ("Split".to_string(), id.to_string()))
                .collect()
        };
        assert!(scope_id_matches_loop_path(
            "rows~0.while-1~2",
            &path(&["rows", "while-1"]),
            None,
            None
        ));
        // A child run in place between them is no pass.
        assert!(scope_id_matches_loop_path(
            "rows~0.priced.inner~3",
            &path(&["rows", "inner"]),
            None,
            None
        ));
        // A step that counts two of its own passes.
        assert!(scope_id_matches_loop_path(
            "assistant~1~2",
            &path(&["assistant", "assistant"]),
            None,
            None
        ));
        assert!(!scope_id_matches_loop_path(
            "rows~0",
            &path(&["rows", "while-1"]),
            None,
            None
        ));
        assert!(!scope_id_matches_loop_path("rows~0", &[], None, None));
        assert!(!scope_id_matches_loop_path(
            "rows~0_e1",
            &path(&["rows"]),
            None,
            None
        ));
    }

    #[test]
    fn a_scope_id_passes_through_the_step_that_opens_it() {
        let rows = target("rows", &[]);
        assert!(scope_id_passes_through_target("rows~0", &rows, None, None));
        assert!(scope_id_passes_through_target(
            "rows~0.while-1~2",
            &rows,
            None,
            None
        ));
        assert!(!scope_id_passes_through_target(
            "rows-2~0", &rows, None, None
        ));
        let inner = target("while-1", &["rows"]);
        assert!(scope_id_passes_through_target(
            "rows~0.while-1~2",
            &inner,
            None,
            None
        ));
        assert!(!scope_id_passes_through_target(
            "rows~0", &inner, None, None
        ));
    }

    #[test]
    fn scope_enter_ancestry_takes_precedence() {
        let parents = HashMap::from([
            ("outer".to_string(), None),
            ("inner".to_string(), Some("outer".to_string())),
        ]);
        let steps = HashMap::from([
            ("outer".to_string(), "rows".to_string()),
            ("inner".to_string(), "while-1".to_string()),
        ]);
        let path = vec![
            ("Split".to_string(), "rows".to_string()),
            ("While".to_string(), "while-1".to_string()),
        ];
        assert!(scope_id_matches_loop_path(
            "inner",
            &path,
            Some(&parents),
            Some(&steps)
        ));
        assert!(scope_id_passes_through_target(
            "inner",
            &target("rows", &[]),
            Some(&parents),
            Some(&steps)
        ));
    }

    #[test]
    fn a_structured_scope_id_is_a_frame_path_on_a_pass() {
        assert!(is_structured_scope_id("rows~0"));
        assert!(is_structured_scope_id("priced.inner~3"));
        assert!(!is_structured_scope_id("priced"));
        assert!(!is_structured_scope_id("rows~0_e1"));
        assert!(!is_structured_scope_id("opaque scope"));
    }

    #[test]
    fn a_step_reports_the_pass_it_is_in_and_the_one_around() {
        let frames = |path: &str| keys::parse(path).unwrap().frames().to_vec();
        assert_eq!(pass_scopes(&[]), (None, None));
        assert_eq!(pass_scopes(&frames("priced")), (None, None));
        assert_eq!(
            pass_scopes(&frames("rows~0")),
            (Some("rows~0".to_string()), None)
        );
        assert_eq!(
            pass_scopes(&frames("rows~0.while-1~2")),
            (
                Some("rows~0.while-1~2".to_string()),
                Some("rows~0".to_string())
            )
        );
        assert_eq!(
            pass_scopes(&frames("rows~0.priced")),
            (Some("rows~0".to_string()), None)
        );
        assert_eq!(
            pass_scopes(&frames("assistant~1~2")),
            (
                Some("assistant~1~2".to_string()),
                Some("assistant~1".to_string())
            )
        );
    }

    #[test]
    fn a_retry_record_is_a_record_of_a_step_s_result() {
        assert_eq!(retry_record_key("charge", 3).unwrap(), "charge_r3");
        assert_eq!(
            retry_record_key("rows~1.charge", 0).unwrap(),
            "rows~1.charge_r0"
        );
        for refused in ["charge_e1", "_e1", "Charge", ""] {
            assert!(retry_record_key(refused, 1).is_err(), "{refused}");
        }
        assert!(retry_record_key("charge", -1).is_err());
        // A retry record is the step's own: its result closes it.
        assert!(
            closure("charge")
                .unwrap()
                .covers(&scope("charge_r3").unwrap())
        );
    }

    #[test]
    fn a_state_write_is_told_by_its_record() {
        assert!(is_state_checkpoint_kind("save_s"));
        assert!(is_state_checkpoint_kind("rows~1.save_s"));
        assert!(!is_state_checkpoint_kind("save"));
        assert!(!is_state_checkpoint_kind("save_e1"));
        assert!(!is_state_checkpoint_kind("[\"state\"]"));
        assert_eq!(
            state_operation_id_hash(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}

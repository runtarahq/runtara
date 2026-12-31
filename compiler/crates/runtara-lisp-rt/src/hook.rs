// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The hook: what a plug implements.
//!
//! A plug is Rust code built into a runtime module. Compiled code calls the hook around every
//! effect site and every group, and tells it of every `fail` the author wrote that runs.
//! Between "before effect" and "after effect" it calls the effect's import itself, unless
//! "before effect" gave an outcome to use in its place. A plug never calls an import: it is
//! built before any effect is declared.
//!
//! In one execution of a program, `before_effect` is called once for each reached site and
//! path, and `after_effect` is called once for each call that runs its import (i.e. when
//! `before_effect` returned [`Before::Run`] and the call passed its required-input check).
//!
//! Required inputs are checked only after `before_effect` returns [`Before::Run`], so a
//! recorded outcome, skip, or abort replays before validating newly required inputs. When a
//! required-input check fails, the import is not called and `after_effect` is not invoked: a
//! plug sees the failure as the outcome of the call's group.
//!
//! Not yet stable: the hook is fixed when the compiler's interface is.

/// Where a call is in a program: which effect site or group, and on which pass through the
/// loops and parallel bodies around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Place<'a> {
    /// The site's, group's or `fail`'s id: its entry in the program's site, group or fail
    /// table.
    pub id: u32,
    /// The iteration of every enclosing loop and the body of every enclosing parallel form,
    /// outermost first. Nothing else is in the path.
    pub path: &'a [u32],
}

/// What an effect gave: a value or an error, in the exact encoding. The runtime reads the
/// JSON an import answered once, as it arrives; a plug is given, and gives back, this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Value(Vec<u8>),
    Error(Vec<u8>),
}

/// What "before effect" says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Before {
    /// Call the import.
    Run,
    /// Do not call it: this is its outcome.
    Use(Outcome),
    /// Do not call it: the effect was skipped; yield `nil` and do not call `after_effect`.
    Skipped,
    /// Stop the program immediately with an uncatchable abort payload (bypasses `try` and
    /// parallel wave-ahead, ending `run` with status 3).
    Abort(Vec<u8>),
}

/// What compiled code has for a site when it calls "after effect".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settled<'a> {
    /// The import, or the ticket table, answered.
    Outcome(&'a Outcome),
    /// The import answered "not yet", with what would wake the program.
    NotYet { wake: &'a [u8] },
}

/// What "after effect" says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum After {
    /// Carry on with this outcome.
    Continue(Outcome),
    /// Unwind to the entry point and return "suspended".
    Suspend,
    /// Stop the program immediately with an uncatchable abort payload (status 3).
    Abort(Vec<u8>),
}

/// What a group gave: a language value or error in the runtime's exact encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupOutcome {
    Value(Vec<u8>),
    Error(Vec<u8>),
}

/// What "group enter" says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupEnter {
    /// Run the group's body.
    Run,
    /// Skip the body: this is its recorded outcome.
    Skip(GroupOutcome),
    /// Skip the body: the step was explicitly skipped; yield `nil` and do not call `group_exit`.
    Skipped,
    /// Stop the program immediately with an uncatchable abort payload (status 3).
    Abort(Vec<u8>),
}

/// The calls compiled code makes to a plug.
pub trait Hook {
    /// At an effect site, before its import. `expiry` is the deadline the call is under, in
    /// the clock effect's units, when it is under one; `arguments` are the encoded arguments.
    fn before_effect(&mut self, site: Place<'_>, expiry: Option<i64>, arguments: &[u8]) -> Before;

    /// After the import or the ticket table answered.
    fn after_effect(&mut self, site: Place<'_>, settled: Settled<'_>) -> After;

    /// Before a group's body.
    fn group_enter(&mut self, group: Place<'_>) -> GroupEnter;

    /// After a group's body, with its outcome.
    fn group_exit(&mut self, group: Place<'_>, outcome: &GroupOutcome);

    /// A `fail` the author wrote is raising `error`, in the exact encoding: the plug is told
    /// before the error unwinds, and may not change it. Nothing is to be recorded of it: it
    /// runs again whenever the code around it does, and is told again. It is not told of a
    /// `fail` run ahead of its turn, nor inside a step whose recorded outcome is used.
    fn fail(&mut self, fail: Place<'_>, error: &[u8]) {
        let _ = (fail, error);
    }

    /// Whether the runtime should capture a periodic checkpoint at the current point.
    /// Called in ordered execution when the plug may want to bound tail replay length.
    fn checkpoint(&mut self) -> bool {
        false
    }

    /// Persist a branch pair (`_c`, `x_c`, `each~i_c`) under `key`.
    fn put_pair(&mut self, key: &[u8], pair: &[u8]) {
        let _ = (key, pair);
    }

    /// Read a branch pair under `key` for a branch entering at `branch_path`, returning `None`
    /// if absent, unparseable, or stale.
    fn get_pair(&mut self, key: &[u8], branch_path: &[u32]) -> Option<Vec<u8>> {
        let _ = (key, branch_path);
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// A plug that records outcomes under site and path, as a durable one would.
    #[derive(Default)]
    struct Recording {
        effects: HashMap<(u32, Vec<u32>), Outcome>,
        groups: HashMap<(u32, Vec<u32>), GroupOutcome>,
        calls: Vec<String>,
    }

    fn key(place: Place<'_>) -> (u32, Vec<u32>) {
        (place.id, place.path.to_vec())
    }

    impl Hook for Recording {
        fn before_effect(&mut self, site: Place<'_>, _: Option<i64>, _: &[u8]) -> Before {
            self.calls.push(format!("before {}", site.id));
            match self.effects.get(&key(site)) {
                Some(outcome) => Before::Use(outcome.clone()),
                None => Before::Run,
            }
        }

        fn after_effect(&mut self, site: Place<'_>, settled: Settled<'_>) -> After {
            self.calls.push(format!("after {}", site.id));
            match settled {
                Settled::Outcome(outcome) => {
                    self.effects.insert(key(site), outcome.clone());
                    After::Continue(outcome.clone())
                }
                Settled::NotYet { .. } => After::Suspend,
            }
        }

        fn group_enter(&mut self, group: Place<'_>) -> GroupEnter {
            match self.groups.get(&key(group)) {
                Some(outcome) => GroupEnter::Skip(outcome.clone()),
                None => GroupEnter::Run,
            }
        }

        fn group_exit(&mut self, group: Place<'_>, outcome: &GroupOutcome) {
            self.groups.insert(key(group), outcome.clone());
        }
    }

    /// What compiled code does at an effect site, given the import's answer.
    fn effect_site(hook: &mut dyn Hook, site: Place<'_>, import: Option<Outcome>) -> After {
        match hook.before_effect(site, None, b"{}") {
            Before::Use(outcome) => hook.after_effect(site, Settled::Outcome(&outcome)),
            Before::Skipped => After::Continue(Outcome::Value(b"null".to_vec())),
            Before::Abort(bytes) => After::Abort(bytes),
            Before::Run => match import {
                Some(outcome) => hook.after_effect(site, Settled::Outcome(&outcome)),
                None => hook.after_effect(site, Settled::NotYet { wake: b"signal" }),
            },
        }
    }

    #[test]
    fn a_recorded_outcome_is_used_in_place_of_the_call() {
        let mut plug = Recording::default();
        let site = Place {
            id: 3,
            path: &[0, 2],
        };
        let first = effect_site(&mut plug, site, Some(Outcome::Value(b"1".to_vec())));
        assert_eq!(first, After::Continue(Outcome::Value(b"1".to_vec())));
        // On replay the import would answer differently; the record wins.
        let replay = effect_site(&mut plug, site, Some(Outcome::Value(b"2".to_vec())));
        assert_eq!(replay, After::Continue(Outcome::Value(b"1".to_vec())));
        assert_eq!(plug.calls, ["before 3", "after 3", "before 3", "after 3"]);
    }

    #[test]
    fn the_path_tells_one_pass_through_a_site_from_another() {
        let mut plug = Recording::default();
        let first = Place { id: 3, path: &[0] };
        let second = Place { id: 3, path: &[1] };
        effect_site(&mut plug, first, Some(Outcome::Error(b"boom".to_vec())));
        assert_eq!(
            effect_site(&mut plug, second, Some(Outcome::Value(b"ok".to_vec()))),
            After::Continue(Outcome::Value(b"ok".to_vec()))
        );
        // An error is recorded like a value, so a failed call is not repeated.
        assert_eq!(
            effect_site(&mut plug, first, Some(Outcome::Value(b"ok".to_vec()))),
            After::Continue(Outcome::Error(b"boom".to_vec()))
        );
    }

    #[test]
    fn not_yet_suspends_and_records_nothing() {
        let mut plug = Recording::default();
        let site = Place { id: 1, path: &[] };
        assert_eq!(effect_site(&mut plug, site, None), After::Suspend);
        assert!(plug.effects.is_empty());
    }

    #[test]
    fn a_finished_group_is_skipped() {
        let mut plug = Recording::default();
        let group = Place { id: 9, path: &[] };
        assert_eq!(plug.group_enter(group), GroupEnter::Run);
        plug.group_exit(group, &GroupOutcome::Value(b"[1,2]".to_vec()));
        assert_eq!(
            plug.group_enter(group),
            GroupEnter::Skip(GroupOutcome::Value(b"[1,2]".to_vec()))
        );
    }
}

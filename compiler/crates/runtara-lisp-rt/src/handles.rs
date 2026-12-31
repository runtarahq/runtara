// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Handles and handle scopes: how compiled code holds values.
//!
//! Compiled code never sees a value, only a [`Handle`] to one. The runtime keeps a stack of
//! scopes and notes every handle it gives out in the innermost. Compiled code enters a scope,
//! runs, and leaves it naming the handles that survive: the rest are released, and the
//! survivors pass to the enclosing scope. A value carried from one iteration of a loop to the
//! next survives its iteration; compiled code releases the one it replaces. So a loop that
//! enters a scope for each iteration holds no more than one iteration's values.

use std::fmt;

use crate::value::RValue;

/// A reference to a value held by the runtime.
pub type Handle = u32;

/// No value. Never a live handle: an operator gives it when it refuses its arguments.
pub const NO_HANDLE: Handle = 0;
/// `nil`. Always live; no scope releases it.
pub const NIL: Handle = 1;
/// `true`. Always live.
pub const TRUE: Handle = 2;
/// `false`. Always live.
pub const FALSE: Handle = 3;

const FIRST_SLOT: Handle = 4;

const NIL_VALUE: RValue = RValue::Nil;
const TRUE_VALUE: RValue = RValue::Bool(true);
const FALSE_VALUE: RValue = RValue::Bool(false);

/// A use of scopes that compiled code must not make.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeError {
    /// `leave` with no scope entered.
    NotEntered,
    /// A handle named as a survivor is not live.
    NotLive(Handle),
}

impl fmt::Display for ScopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotEntered => write!(f, "a scope was left that was never entered"),
            Self::NotLive(h) => write!(f, "handle {h} survives a scope but is not live"),
        }
    }
}

impl std::error::Error for ScopeError {}

/// The values compiled code holds, by handle, and the scopes they were given out in.
///
/// Values are stored directly in `slots` (scalars are inline with no heap allocation; strings
/// and collections share their backing storage internally via `Rc`), and scopes are tracked
/// in a single flat stack (`scope_handles` + `scope_marks`) so entering and leaving a scope
/// does not allocate.
#[derive(Debug)]
pub struct Handles {
    /// `slots[h - FIRST_SLOT]` is the value of handle `h`, or `None` when released.
    slots: Vec<Option<RValue>>,
    /// Released handles, to give out again.
    free: Vec<Handle>,
    /// Flat stack of handles allocated across all open scopes. Tombstoned entries from an
    /// outer-scope [`Handles::release`] are marked with [`NO_HANDLE`].
    scope_handles: Vec<Handle>,
    /// Start index in `scope_handles` of each scope entered beyond the outermost.
    scope_marks: Vec<usize>,
}

impl Default for Handles {
    fn default() -> Self {
        Self::new()
    }
}

impl Handles {
    pub fn new() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
            scope_handles: Vec::new(),
            scope_marks: Vec::new(),
        }
    }

    /// A handle to `value`, noted in the innermost scope. `nil` and the booleans have fixed
    /// handles and take no slot.
    pub fn put(&mut self, value: RValue) -> Handle {
        match value {
            RValue::Nil => NIL,
            RValue::Bool(true) => TRUE,
            RValue::Bool(false) => FALSE,
            other => {
                let handle = match self.free.pop() {
                    Some(handle) => {
                        self.slots[(handle - FIRST_SLOT) as usize] = Some(other);
                        handle
                    }
                    None => {
                        self.slots.push(Some(other));
                        self.slots.len() as Handle - 1 + FIRST_SLOT
                    }
                };
                self.scope_handles.push(handle);
                handle
            }
        }
    }

    /// The value of a live handle.
    pub fn get(&self, handle: Handle) -> Option<&RValue> {
        match handle {
            NO_HANDLE => None,
            NIL => Some(&NIL_VALUE),
            TRUE => Some(&TRUE_VALUE),
            FALSE => Some(&FALSE_VALUE),
            _ => self
                .slots
                .get((handle - FIRST_SLOT) as usize)
                .and_then(Option::as_ref),
        }
    }

    /// Open a scope.
    pub fn enter(&mut self) {
        self.scope_marks.push(self.scope_handles.len());
    }

    /// Close the innermost scope. Each handle given out in it is released, unless it is one
    /// of `survivors`, which pass to the enclosing scope. A survivor from an outer scope, or a
    /// fixed handle, is left as it is.
    pub fn leave(&mut self, survivors: &[Handle]) -> Result<(), ScopeError> {
        let Some(&mark) = self.scope_marks.last() else {
            return Err(ScopeError::NotEntered);
        };
        if let Some(dead) = survivors.iter().find(|h| self.get(**h).is_none()) {
            return Err(ScopeError::NotLive(*dead));
        }
        self.scope_marks.pop();
        let mut write = mark;
        let len = self.scope_handles.len();
        for read in mark..len {
            let handle = self.scope_handles[read];
            if handle == NO_HANDLE {
                continue;
            }
            let keep = match survivors {
                [] => false,
                [only] => *only == handle,
                many => many.contains(&handle),
            };
            if keep {
                self.scope_handles[write] = handle;
                write += 1;
            } else {
                self.slots[(handle - FIRST_SLOT) as usize] = None;
                self.free.push(handle);
            }
        }
        self.scope_handles.truncate(write);
        Ok(())
    }

    /// Close the innermost scope, promote `new` to a handle owned by the enclosing scope, and
    /// release `old`.
    ///
    /// When `new` was allocated inside the closing scope, it is transferred directly without
    /// duplicating its value. When `new` came from an enclosing scope, its value is duplicated
    /// into a fresh handle in the enclosing scope before `old` is released, so releasing `old`
    /// never invalidates `new` or any outer binding.
    pub fn leave_replace(&mut self, old: Handle, new: Handle) -> Result<Handle, ScopeError> {
        let Some(&mark) = self.scope_marks.last() else {
            return Err(ScopeError::NotEntered);
        };
        if self.get(new).is_none() {
            return Err(ScopeError::NotLive(new));
        }
        self.scope_marks.pop();
        let len = self.scope_handles.len();
        if new < FIRST_SLOT {
            for read in mark..len {
                let handle = self.scope_handles[read];
                if handle != NO_HANDLE {
                    self.slots[(handle - FIRST_SLOT) as usize] = None;
                    self.free.push(handle);
                }
            }
            self.scope_handles.truncate(mark);
            self.release(old);
            return Ok(new);
        }
        let mut found_in_inner = false;
        let mut write = mark;
        for read in mark..len {
            let handle = self.scope_handles[read];
            if handle == NO_HANDLE {
                continue;
            }
            if handle == new {
                self.scope_handles[write] = handle;
                write += 1;
                found_in_inner = true;
            } else {
                self.slots[(handle - FIRST_SLOT) as usize] = None;
                self.free.push(handle);
            }
        }
        self.scope_handles.truncate(write);
        if found_in_inner {
            self.release(old);
            Ok(new)
        } else {
            let cloned = self.get(new).expect("checked live").clone();
            self.release(old);
            Ok(self.put(cloned))
        }
    }

    /// Release one handle ahead of its scope, as a loop does with the value an iteration
    /// replaced. Releasing a fixed handle, or one that is not live, does nothing.
    pub fn release(&mut self, handle: Handle) {
        if handle < FIRST_SLOT || self.get(handle).is_none() {
            return;
        }
        // The handle is noted in at most one scope; a loop's is near the end of its list.
        if let Some(at) = self.scope_handles.iter().rposition(|h| *h == handle) {
            let inner_start = self.scope_marks.last().copied().unwrap_or(0);
            if at >= inner_start {
                self.scope_handles.swap_remove(at);
            } else {
                // In an outer scope while inner scopes are open: tombstone so `scope_marks`
                // offsets stay valid.
                self.scope_handles[at] = NO_HANDLE;
            }
        }
        self.slots[(handle - FIRST_SLOT) as usize] = None;
        self.free.push(handle);
    }

    /// Close scopes, releasing all they hold, until `depth` are open beyond the outermost:
    /// what a failure that unwinds past them leaves to do.
    pub fn unwind(&mut self, depth: usize) {
        while self.depth() > depth {
            let _ = self.leave(&[]);
        }
    }

    /// How many scopes are open beyond the outermost.
    pub fn depth(&self) -> usize {
        self.scope_marks.len()
    }

    /// How many handles are live, not counting the fixed ones.
    pub fn live(&self) -> usize {
        self.slots.len() - self.free.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn long(handles: &Handles, handle: Handle) -> i64 {
        match handles.get(handle).expect("live") {
            RValue::Long(n) => *n,
            other => panic!("not a long: {other:?}"),
        }
    }

    #[test]
    fn nil_and_the_booleans_have_fixed_handles_and_take_no_slot() {
        let mut handles = Handles::new();
        assert_eq!(handles.put(RValue::Nil), NIL);
        assert_eq!(handles.put(RValue::Bool(true)), TRUE);
        assert_eq!(handles.put(RValue::Bool(false)), FALSE);
        assert_eq!(handles.live(), 0);
        assert!(!handles.get(FALSE).unwrap().truthy());
        assert!(handles.get(TRUE).unwrap().truthy());
        assert!(handles.get(NO_HANDLE).is_none());
    }

    #[test]
    fn leaving_a_scope_releases_what_it_gave_out() {
        let mut handles = Handles::new();
        let outer = handles.put(RValue::Long(1));
        handles.enter();
        let inner = handles.put(RValue::Long(2));
        assert_eq!(handles.live(), 2);
        handles.leave(&[]).unwrap();
        assert_eq!(handles.live(), 1);
        assert!(handles.get(inner).is_none());
        assert_eq!(long(&handles, outer), 1);
    }

    #[test]
    fn a_survivor_passes_to_the_enclosing_scope() {
        let mut handles = Handles::new();
        handles.enter();
        handles.enter();
        let kept = handles.put(RValue::Long(7));
        let dropped = handles.put(RValue::Long(8));
        handles.leave(&[kept]).unwrap();
        assert_eq!(long(&handles, kept), 7);
        assert!(handles.get(dropped).is_none());
        // It now belongs to the scope that was entered first, and goes with it.
        handles.leave(&[]).unwrap();
        assert!(handles.get(kept).is_none());
        assert_eq!(handles.live(), 0);
    }

    #[test]
    fn a_survivor_from_outside_and_a_fixed_handle_are_left_alone() {
        let mut handles = Handles::new();
        let outer = handles.put(RValue::Long(1));
        handles.enter();
        handles.leave(&[outer, NIL, TRUE, outer]).unwrap();
        assert_eq!(long(&handles, outer), 1);
        assert_eq!(handles.live(), 1);
    }

    #[test]
    fn a_released_handle_is_given_out_again() {
        let mut handles = Handles::new();
        handles.enter();
        let first = handles.put(RValue::Long(1));
        handles.leave(&[]).unwrap();
        let second = handles.put(RValue::Long(2));
        assert_eq!(first, second);
        assert_eq!(long(&handles, second), 2);
    }

    #[test]
    fn a_loop_with_a_scope_per_iteration_holds_one_iterations_values() {
        let mut handles = Handles::new();
        let mut acc = handles.put(RValue::Long(0));
        for i in 0..1_000 {
            handles.enter();
            let step = handles.put(RValue::Long(i));
            let _scratch = handles.put(RValue::Str("scratch".into()));
            let next = long(&handles, acc) + long(&handles, step);
            let carried = handles.put(RValue::Long(next));
            handles.leave(&[carried]).unwrap();
            // The value this iteration replaced is no longer needed.
            handles.release(acc);
            acc = carried;
            assert_eq!(handles.live(), 1, "at {i}");
        }
        assert_eq!(long(&handles, acc), 499_500);
        // Nothing is left noted in the outermost scope but the last value.
        assert_eq!(handles.scope_handles, [acc]);
    }

    #[test]
    fn releasing_takes_a_handle_out_of_its_scope() {
        let mut handles = Handles::new();
        let outer = handles.put(RValue::Long(1));
        handles.enter();
        let inner = handles.put(RValue::Long(2));
        handles.release(outer);
        assert!(handles.get(outer).is_none());
        // The slot is given out again, to the inner scope; leaving the inner scope releases
        // it, and leaving nothing behind in the outer one.
        let reused = handles.put(RValue::Long(3));
        assert_eq!(reused, outer);
        handles.leave(&[inner]).unwrap();
        assert!(handles.get(reused).is_none());
        assert_eq!(long(&handles, inner), 2);
        // Fixed handles and dead ones are ignored.
        handles.release(NIL);
        handles.release(reused);
        handles.release(NO_HANDLE);
        assert_eq!(handles.live(), 1);
    }

    #[test]
    fn misuse_is_refused_and_changes_nothing() {
        let mut handles = Handles::new();
        assert_eq!(handles.leave(&[]), Err(ScopeError::NotEntered));
        handles.enter();
        let live = handles.put(RValue::Long(1));
        assert_eq!(handles.leave(&[999]), Err(ScopeError::NotLive(999)));
        assert_eq!(handles.depth(), 1);
        assert_eq!(long(&handles, live), 1);
    }

    #[test]
    fn a_shared_value_is_not_copied() {
        let mut handles = Handles::new();
        let value = RValue::Vector(vec![RValue::Long(1)].into());
        let a = handles.put(value.clone());
        let b = handles.put(value);
        assert_ne!(a, b);
        assert!(crate::value::equiv(
            handles.get(a).unwrap(),
            handles.get(b).unwrap()
        ));
    }

    #[test]
    fn outer_scope_tombstones_preserve_nested_scope_boundaries() {
        let mut handles = Handles::new();
        let a = handles.put(RValue::Long(1));
        handles.enter();
        let b = handles.put(RValue::Long(2));
        let c = handles.put(RValue::Long(3));
        handles.enter();
        let d = handles.put(RValue::Long(4));
        // Release handles from both outer scopes while two inner scopes are open.
        handles.release(b);
        handles.release(a);
        assert!(handles.get(a).is_none());
        assert!(handles.get(b).is_none());
        assert_eq!(long(&handles, c), 3);
        assert_eq!(long(&handles, d), 4);
        assert_eq!(handles.live(), 2);

        // Innermost scope leaves keeping `d`; middle scope still holds `c` and `d`.
        handles.leave(&[d]).unwrap();
        assert_eq!(long(&handles, c), 3);
        assert_eq!(long(&handles, d), 4);
        assert_eq!(handles.live(), 2);

        // Middle scope leaves keeping nothing; tombstones are dropped cleanly.
        handles.leave(&[]).unwrap();
        assert!(handles.get(c).is_none());
        assert!(handles.get(d).is_none());
        assert_eq!(handles.live(), 0);
    }

    #[test]
    fn leave_replace_handles_inner_outer_self_and_fixed_values() {
        let mut handles = Handles::new();
        // Error when no scope is entered.
        assert_eq!(handles.leave_replace(NIL, NIL), Err(ScopeError::NotEntered));

        let outer = handles.put(RValue::Long(10));
        let mut acc = handles.put(RValue::Long(1));

        // 1. Inner-scope value is transferred directly without allocating another slot.
        handles.enter();
        let scratch = handles.put(RValue::Long(999));
        let next = handles.put(RValue::Long(2));
        let carried = handles.leave_replace(acc, next).unwrap();
        assert_eq!(carried, next);
        assert!(handles.get(acc).is_none());
        assert!(handles.get(scratch).is_none());
        assert_eq!(long(&handles, carried), 2);
        assert_eq!(handles.live(), 2); // `outer` and `carried`
        acc = carried;

        // 2. Returning `acc` itself (same handle as `old`) duplicates safely before release.
        handles.enter();
        let _tmp = handles.put(RValue::Long(777));
        let carried = handles.leave_replace(acc, acc).unwrap();
        assert_eq!(long(&handles, carried), 2);
        assert_eq!(handles.live(), 2);
        acc = carried;

        // 3. Returning a different outer handle duplicates it so releasing `carried` later
        //    leaves `outer` intact.
        handles.enter();
        let carried = handles.leave_replace(acc, outer).unwrap();
        assert_ne!(carried, outer);
        assert_eq!(long(&handles, carried), 10);
        handles.release(carried);
        assert_eq!(long(&handles, outer), 10);
        assert_eq!(handles.live(), 1);

        // 4. Returning a fixed handle releases `old` and returns the fixed handle.
        acc = handles.put(RValue::Long(5));
        handles.enter();
        let _tmp = handles.put(RValue::Long(6));
        assert_eq!(handles.leave_replace(acc, NIL).unwrap(), NIL);
        assert!(handles.get(acc).is_none());
        assert_eq!(handles.live(), 1);

        // 5. Dead handle is refused without closing the scope.
        handles.enter();
        assert_eq!(
            handles.leave_replace(NIL, 4242),
            Err(ScopeError::NotLive(4242))
        );
        assert_eq!(handles.depth(), 1);
    }
}

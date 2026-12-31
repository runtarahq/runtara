// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What a runtime module exports: the functions compiled code calls.
//!
//! Every function here is `extern "C"` and, in a wasm build, exported under its own name. A
//! value crosses as a [`Handle`]; text and bytes cross as a pointer and a length into the
//! module's memory, which compiled code and the runtime share.
//!
//! A function that gives a value gives [`NO_HANDLE`] when it refuses, and keeps the reason
//! for [`rt_error`] to hand over.
//!
//! Not yet stable: the shape of these calls is settled with the compiler.
//!
//! # Safety
//!
//! Every pointer and length passed in must describe memory of the module that is readable
//! for that length; a pointer may be null only with a length of 0. Compiled code is the only
//! caller, and the compiler emits calls that keep this.

// One contract holds for every export and is stated above, not on each.
#![allow(clippy::missing_safety_doc)]

#[cfg(not(target_arch = "wasm32"))]
use std::cell::RefCell;
#[cfg(target_arch = "wasm32")]
use std::cell::UnsafeCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use num_bigint::BigInt;

use serde_json::Value;

use crate::error::OpError;
use crate::handles::{FALSE, Handle, Handles, NIL, NO_HANDLE, TRUE};
use crate::hook::{After, Before, GroupEnter, GroupOutcome, Hook, Outcome, Place, Settled};
use crate::ops::{self, for_each_operator};
use crate::value::{self, Deferred, RMap, RSet, RValue, RVector};
use crate::{plug, required, tables};

/// What is unwinding a program: an error on its way to the nearest `try`, a suspension on
/// its way to the entry point, or an uncatchable plug abort.
enum Raised {
    Error(RValue),
    /// With what would wake the program, as the effects' imports gave it: one for each
    /// effect that is waiting.
    Suspended(Vec<Vec<u8>>),
    /// An uncatchable abort raised by a plug (`Hook::Abort`), bypassing `try` and parallel
    /// wave-ahead and ending `run` with status 3.
    Aborted(Vec<u8>),
    /// A body run ahead of its turn reached an effect whose outcome is not known yet. It
    /// stops there; nothing catches this but the parallel form that is running it.
    Ahead,
}

/// What the ticket table holds for an effect site on one path: how far a run ahead of the
/// ordered one took it. An entry means "before effect" was already called there.
enum Ticketed {
    /// The plug gave the outcome.
    Outcome(Outcome),
    /// The plug skipped the effect (`Before::Skipped`).
    Skipped,
    /// Probing checked `before_effect` and required inputs and saw `Before::Run`; ready to
    /// start in the non-probing pass of this wave, or run directly if ordered. Carries the
    /// `probe_epoch` in which it was last counted so nested probes transitioning into ordered
    /// passes during an outer probe do not double-count `pending_hits`.
    Pending(u64),
    /// The plug said to call the import, and the call was not started: the effect has no
    /// way to start, so it is called when its turn comes.
    Deferred,
    /// The call was started, under this ticket.
    Started(u32),
    /// The started call was answered.
    Settled(Answer),
}

/// Maximum number of tickets kept in `Runtime::tickets` before wave probing yields to
/// ordered execution, bounding linear memory on long parallel chains.
const MAX_WAVE_TICKETS: usize = 512;

/// Stop wave probing once `<= 1` branch has pending calls for this many consecutive waves.
const CONSECUTIVE_SINGLE_BRANCH_LIMIT: u32 = 2;

/// One active wave pass of a parallel form.
#[derive(Default)]
struct AheadFrame {
    /// Whether this frame is probing branches before starting any imports.
    probing: bool,
    /// Set while probing when any branch reaches an unrecorded effect ready to start.
    pending: bool,
    /// Number of pending unrecorded effects seen during this probe pass (including nested probes).
    pending_hits: u32,
    /// Tickets started during a non-probing wave pass.
    tickets: Vec<u32>,
}

/// What an effect's import answered.
#[derive(Clone)]
enum Answer {
    Outcome(Outcome),
    Skipped,
    NotYet(Vec<u8>),
}

/// The effect call under way: between "begin" and "end".
struct Call {
    site: u32,
    path: Vec<u32>,
    arguments: Vec<u8>,
    answer: Option<Answer>,
}

/// The state of one runtime: what compiled code holds, and why the last call refused.
#[derive(Default)]
struct Runtime {
    handles: Handles,
    error: Option<String>,
    raised: Option<Raised>,
    call: Option<Call>,
    /// The recorded outcome of the group a plug said to skip.
    skipped: Option<Result<RValue, RValue>>,
    /// What would wake the bodies of a parallel form that suspended, while its other bodies
    /// still run, each tagged with the handle scope depth where it was held so an aborting
    /// inner parallel form discards only its own wakes.
    held: Vec<(usize, Vec<u8>)>,
    /// Memory owned by a scope, each with how many scopes were open when it was taken: it is
    /// given back when that scope is left or unwound.
    buffers: Vec<(usize, usize, u32)>,
    /// The ticket table: what a run ahead learned of each effect site, by site and path,
    /// tagged with its fork epoch.
    tickets: HashMap<(u32, Vec<u32>), (u32, Ticketed)>,
    /// Reverse index from a started ticket ID to its `(site, path)` key in `tickets`.
    started_by_ticket: HashMap<u32, (u32, Vec<u32>)>,
    /// For each parallel form running its bodies ahead, innermost last: the active wave frame,
    /// so an inner parallel form waits only for its own tickets and respects enclosing probes.
    ahead: Vec<AheadFrame>,
    /// Consecutive waves with `pending_hits <= 1`, indexed by `ahead` stack depth.
    wave_single_counts: Vec<u32>,
    /// Monotonic counter incremented when an outermost probe pass begins, used to deduplicate
    /// `Pending` hits within the same probe pass.
    probe_epoch: u64,
    /// What "group enter" answered for a group entered ahead of its turn, by group and path,
    /// tagged with its fork epoch so that the plug is asked once.
    entered: HashMap<(u32, Vec<u32>), (u32, GroupEnter)>,
    /// The tickets a wait is for, and how many of them were handed out by
    /// [`rt_ticket_next`].
    waited: Vec<u32>,
    taken: usize,
    /// When each deadline around the code running expires, innermost last: the clock's
    /// milliseconds. An inner one is never later than the one around it.
    deadlines: Vec<i64>,
    /// The values live where the program is suspending, in the order the site's live map
    /// gives them, while [`rt_branch_capture_slot`] gathers them.
    capture: Vec<RValue>,
    /// Why a value could not be gathered, when one could not.
    capture_refused: Option<String>,
    /// What was taken where the program suspended (see [`rt_branch_capture_end`]), and the
    /// address and length of its bytes, which [`rt_snapshot_taken`] points at.
    snapshot: Option<(Vec<u8>, Box<[u32; 2]>)>,
    /// The fingerprint of the module running ([`rt_build`]): what a capture is good for.
    build: Option<String>,
    /// In-memory branch pairs and cached store `get_pair` results produced during
    /// `waves_ahead` (`mode == 1`), tagged by fork epoch.
    wave_pairs: HashMap<(u32, Vec<u32>), (u32, WaveSlot)>,
    /// Stack of active compiled branches (outermost first, innermost last).
    branch_stack: Vec<BranchFrame>,
    /// Lightweight wave stack used by `rt_wave_*` when no plug is present.
    wave_stack: Vec<WaveFrame>,
    /// Pending restore payload for the currently entering branch prologue:
    /// `(prev_deadline_len, BranchRestore)`, consumed by [`rt_branch_restore_done`].
    branch_restore: Option<(usize, BranchRestore)>,
    /// Monotonic counter used to assign a unique epoch to each nested `ForkPar`/`ForkEach`.
    next_fork_epoch: u32,
    /// Active innermost fork epoch (`0` outside any `ForkPar`/`ForkEach`).
    current_fork_epoch: u32,
    /// Stack of active `ForkPar`/`ForkEach` epochs.
    fork_epochs: Vec<u32>,
    /// Identified deferred errors created or decoded in ordered mode, by `Deferred.id`.
    deferred_by_id: HashMap<Rc<str>, Rc<Deferred>>,
    /// Identified deferred errors decoded during `waves_ahead` (`mode == 1`), isolated from
    /// `deferred_by_id` so lookahead never mutates ordered state, tagged by fork epoch.
    wave_deferred_by_id: Vec<(u32, Rc<str>, Rc<Deferred>)>,
    /// Value returned by an ended child branch when [`rt_branch_enter`] returns `-2`.
    branch_ended_value: Option<RValue>,
}

struct WaveFrame {
    branch_id: u32,
    prev_deadline_len: usize,
}

#[derive(Clone, Default)]
struct WaveSlot {
    store_checked: Option<Option<Vec<u8>>>,
    pair: Option<WavePair>,
}

/// Where a branch stopped in a wave pass (in memory only until ordered commit).
#[derive(Clone)]
enum WavePair {
    Paused {
        pc: u32,
        local_path: Vec<u32>,
        deadlines: Vec<i64>,
        values: Vec<RValue>,
        raised_ids: Vec<String>,
        raised_groups: Vec<bool>,
    },
    Ended {
        value: RValue,
        raised_ids: Vec<String>,
    },
}

/// An open group on the active branch's stack, tracking which deferred errors were created
/// inside this group vs outside/before it.
struct GroupFrame {
    group: u32,
    created_in_group: Vec<Rc<str>>,
    raised_ancestor_deferred: bool,
}

/// What a branch restore holds while jumping O(1) to `pc`.
struct BranchRestore {
    local_path: Vec<u32>,
    deadlines: Vec<i64>,
    values: VecDeque<RValue>,
}

/// Per-branch execution state on [`Runtime::branch_stack`].
struct BranchFrame {
    branch_id: u32,
    bp_key: Vec<u8>,
    branch_frame_path: Option<Rc<str>>,
    ancestor_ids: Vec<Rc<str>>,
    raised_ids: Vec<Rc<str>>,
    prev_deadline_len: usize,
    open_groups: Vec<GroupFrame>,
    pending_ended_pairs: Vec<(Vec<u8>, Vec<u8>)>,
    mode: i32,
}

impl Runtime {
    /// Whether any active wave pass is probing branches before starting imports.
    fn is_probing(&self) -> bool {
        self.ahead.iter().any(|frame| frame.probing)
    }

    /// Give back the memory owned by scopes deeper than `depth`.
    fn free_buffers(&mut self, depth: usize) {
        self.buffers.retain(|(owner, address, len)| {
            if *owner <= depth {
                return true;
            }
            // SAFETY: the memory came from `rt_alloc(len)`.
            unsafe { rt_free(*address as *mut u8, *len) };
            false
        });
    }
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    // On a host, each test thread has its own runtime.
    static RUNTIME: RefCell<Runtime> = RefCell::new(Runtime::default());
}

#[cfg(target_arch = "wasm32")]
struct WasmRuntime(UnsafeCell<Option<Runtime>>);

// SAFETY: a wasm32-unknown-unknown module is single-threaded.
#[cfg(target_arch = "wasm32")]
unsafe impl Sync for WasmRuntime {}

#[cfg(target_arch = "wasm32")]
static RUNTIME: WasmRuntime = WasmRuntime(UnsafeCell::new(None));

#[inline(always)]
fn with<T>(f: impl FnOnce(&mut Runtime) -> T) -> T {
    #[cfg(target_arch = "wasm32")]
    {
        // SAFETY: wasm32-unknown-unknown is single-threaded and `with` is never reentered.
        let slot = unsafe { &mut *RUNTIME.0.get() };
        f(slot.get_or_insert_with(Runtime::default))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        RUNTIME.with(|runtime| f(&mut runtime.borrow_mut()))
    }
}

/// Give `result` to compiled code: a handle, or [`NO_HANDLE`] with the reason kept.
fn give(result: Result<RValue, String>) -> Handle {
    with(|runtime| match result {
        Ok(value) => runtime.handles.put(value),
        Err(reason) => {
            runtime.error = Some(reason);
            NO_HANDLE
        }
    })
}

#[inline(never)]
fn handle_not_live(h: Handle) -> String {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = h;
        "handle is not live".to_string()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        format!("handle {h} is not live")
    }
}

/// The values of `handles`, or the reason one of them is not live.
fn values(handles: &[Handle]) -> Result<Vec<RValue>, String> {
    with(|runtime| {
        handles
            .iter()
            .map(|h| match runtime.handles.get(*h) {
                Some(value) => Ok(RValue::clone(value)),
                None => Err(handle_not_live(*h)),
            })
            .collect()
    })
}

/// # Safety
/// See the module: `ptr` is readable for `len` items, or `len` is 0.
unsafe fn slice<'a, T>(ptr: *const T, len: u32) -> &'a [T] {
    if len == 0 {
        &[]
    } else {
        // SAFETY: the caller's promise, as the module states it.
        unsafe { std::slice::from_raw_parts(ptr, len as usize) }
    }
}

/// # Safety
/// See the module.
unsafe fn text<'a>(ptr: *const u8, len: u32) -> Result<&'a str, String> {
    // SAFETY: the caller's promise.
    std::str::from_utf8(unsafe { slice(ptr, len) }).map_err(|e| format!("text is not UTF-8: {e}"))
}

/// Apply an operator's function. Generic and inlined, so that each export calls its operator
/// directly: a function passed as a pointer would sit in the module's table, where a linker
/// cannot tell whether a program reaches it.
#[inline(always)]
fn apply(function: impl FnOnce(Vec<RValue>) -> ops::Res, handles: &[Handle]) -> Handle {
    let result = values(handles).map(function);
    match result {
        Ok(result) => give(result.map_err(|e| e.to_string())),
        Err(reason) => give(Err(reason)),
    }
}

macro_rules! export {
    ($(#[$meta:meta])* fn $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)? $body:block) => {
        $(#[$meta])*
        #[cfg_attr(target_arch = "wasm32", unsafe(no_mangle))]
        pub unsafe extern "C" fn $name($($arg: $ty),*) $(-> $ret)? $body
    };
}

// ============================================================================
// Memory
// ============================================================================

export! {
    /// Memory for `len` bytes, for compiled code to write text or handles into before a call.
    /// Null when `len` is 0.
    fn rt_alloc(len: u32) -> *mut u8 {
        if len == 0 {
            return std::ptr::null_mut();
        }
        let layout = std::alloc::Layout::from_size_align(len as usize, 8).expect("a valid layout");
        // SAFETY: the layout has a size above zero.
        unsafe { std::alloc::alloc(layout) }
    }
}

export! {
    /// Give back memory from [`rt_alloc`], with the length it was asked for.
    fn rt_free(ptr: *mut u8, len: u32) {
        if len == 0 || ptr.is_null() {
            return;
        }
        let layout = std::alloc::Layout::from_size_align(len as usize, 8).expect("a valid layout");
        // SAFETY: `ptr` came from `rt_alloc(len)`, which used this layout.
        unsafe { std::alloc::dealloc(ptr, layout) }
    }
}

// ============================================================================
// Scopes and refusals
// ============================================================================

export! {
    /// Open a handle scope.
    fn rt_scope_enter() {
        with(|runtime| runtime.handles.enter());
    }
}

export! {
    /// Close the innermost handle scope, keeping the `len` handles at `survivors`. Gives 1,
    /// or 0 with the reason kept when no scope is open or a survivor is not live.
    fn rt_scope_leave(survivors: *const Handle, len: u32) -> i32 {
        // SAFETY: the caller's promise.
        let survivors = unsafe { slice(survivors, len) };
        with(|runtime| match runtime.handles.leave(survivors) {
            Ok(()) => {
                let depth = runtime.handles.depth();
                runtime.free_buffers(depth);
                1
            }
            Err(e) => {
                runtime.error = Some(e.to_string());
                0
            }
        })
    }
}

export! {
    /// Close the innermost handle scope, carry `new` out under a handle of the enclosing
    /// scope's own, and release `old`. Gives the carried handle, or [`NO_HANDLE`] with the
    /// reason kept when no scope is open or `new` is not live.
    fn rt_scope_leave_replace(old: Handle, new: Handle) -> Handle {
        with(|runtime| match runtime.handles.leave_replace(old, new) {
            Ok(carried) => {
                let depth = runtime.handles.depth();
                runtime.free_buffers(depth);
                carried
            }
            Err(e) => {
                runtime.error = Some(e.to_string());
                NO_HANDLE
            }
        })
    }
}

export! {
    /// Release one handle ahead of its scope: the value a loop's iteration replaced.
    fn rt_release(handle: Handle) {
        if handle == NO_HANDLE {
            return;
        }
        with(|runtime| runtime.handles.release(handle));
    }
}

export! {
    /// Why the last call refused, as a string value, and forget it. [`NO_HANDLE`] when
    /// nothing refused since the last call of this.
    fn rt_error() -> Handle {
        with(|runtime| match (runtime.raised.take(), runtime.error.take()) {
            // An error the program raised with `fail`, where nothing caught it.
            (Some(Raised::Error(error)), _) => {
                let text = String::from_utf8_lossy(&json_of_error(&error)).into_owned();
                runtime.handles.put(RValue::Str(text.into()))
            }
            (None, Some(reason)) => runtime.handles.put(RValue::Str(reason.into())),
            (raised, None) => {
                runtime.raised = raised;
                NO_HANDLE
            }
            (raised, Some(reason)) => {
                runtime.raised = raised;
                runtime.handles.put(RValue::Str(reason.into()))
            }
        })
    }
}

// ============================================================================
// Literals and collections
// ============================================================================

export! {
    /// A boolean: `false` for 0, `true` otherwise.
    fn rt_bool(truth: i32) -> Handle {
        give(Ok(RValue::Bool(truth != 0)))
    }
}

export! {
    /// An integer.
    fn rt_long(n: i64) -> Handle {
        give(Ok(RValue::Long(n)))
    }
}

export! {
    /// A double.
    fn rt_double(f: f64) -> Handle {
        give(Ok(RValue::Double(f)))
    }
}

export! {
    /// A string, or a keyword, which is its name as a string.
    fn rt_str(ptr: *const u8, len: u32) -> Handle {
        // SAFETY: the caller's promise.
        give(unsafe { text(ptr, len) }.map(|s| RValue::Str(s.to_string().into())))
    }
}

export! {
    /// An integer of any size, from its decimal digits.
    fn rt_big(ptr: *const u8, len: u32) -> Handle {
        // SAFETY: the caller's promise.
        give(unsafe { text(ptr, len) }.and_then(|digits| {
            digits
                .parse::<BigInt>()
                .map(RValue::BigInt)
                .map_err(|_| format!("invalid integer `{digits}`"))
        }))
    }
}

export! {
    /// A vector of the `len` values at `items`.
    fn rt_vector(items: *const Handle, len: u32) -> Handle {
        // SAFETY: the caller's promise.
        give(values(unsafe { slice(items, len) }).map(|items| RValue::Vector(items.into())))
    }
}

export! {
    /// A set of the `len` values at `items`.
    fn rt_set(items: *const Handle, len: u32) -> Handle {
        // SAFETY: the caller's promise.
        give(values(unsafe { slice(items, len) }).map(|items| {
            let count = items.len();
            RValue::Set(RSet::from_items(items, count))
        }))
    }
}

export! {
    /// A map of the `pairs` entries at `entries`: each a key's handle, then its value's.
    fn rt_map(entries: *const Handle, pairs: u32) -> Handle {
        // SAFETY: the caller's promise; an entry is two handles.
        give(values(unsafe { slice(entries, pairs.saturating_mul(2)) }).map(|flat| {
            let mut flat = flat.into_iter();
            let pair_iter = std::iter::from_fn(|| Some((flat.next()?, flat.next()?)));
            RValue::Map(RMap::from_pairs(pair_iter, pairs as usize))
        }))
    }
}

// ============================================================================
// Reading values
// ============================================================================

export! {
    /// Truthiness, to branch on: 0 for `nil` and `false`, 1 for any other value. A handle
    /// that is not live is 0, with the reason kept.
    fn rt_truthy(handle: Handle) -> i32 {
        with(|runtime| match runtime.handles.get(handle) {
            Some(value) => i32::from(value.truthy()),
            None => {
                runtime.error = Some(handle_not_live(handle));
                0
            }
        })
    }
}

export! {
    /// Where a string value's bytes are. They stay there while the handle is live. Null for
    /// anything but a string.
    fn rt_str_ptr(handle: Handle) -> *const u8 {
        with(|runtime| match runtime.handles.get(handle) {
            Some(RValue::Str(s)) => s.as_ptr(),
            _ => std::ptr::null(),
        })
    }
}

export! {
    /// A string value's length in bytes; 0 for anything but a string.
    fn rt_str_len(handle: Handle) -> u32 {
        with(|runtime| match runtime.handles.get(handle) {
            Some(RValue::Str(s)) => s.len() as u32,
            _ => 0,
        })
    }
}

export! {
    /// The items a collection form walks, as a vector: a vector's or a set's items, a map's
    /// entries, nothing for `nil`. Refuses anything else. A vector is shared, not copied.
    fn rt_seq_items(collection: Handle) -> Handle {
        with(|runtime| match runtime.handles.get(collection) {
            Some(RValue::Vector(items)) => {
                let shared = RValue::Vector(items.clone());
                runtime.handles.put(shared)
            }
            Some(other) => match ops::seq_items(other, "seq") {
                Ok(items) => runtime.handles.put(RValue::Vector(items.into())),
                Err(e) => {
                    runtime.error = Some(e.to_string());
                    NO_HANDLE
                }
            },
            None => {
                runtime.error = Some(handle_not_live(collection));
                NO_HANDLE
            }
        })
    }
}

export! {
    /// How many items a vector has; 0 for anything but a vector.
    fn rt_len(vector: Handle) -> u32 {
        with(|runtime| match runtime.handles.get(vector) {
            Some(RValue::Vector(items)) => items.len() as u32,
            _ => 0,
        })
    }
}

export! {
    /// The item of a vector at `index`; `nil` when there is none, or for anything but a
    /// vector. The vector is not copied.
    fn rt_item(vector: Handle, index: u32) -> Handle {
        with(|runtime| {
            let item = match runtime.handles.get(vector) {
                Some(RValue::Vector(items)) => items.get(index as usize).cloned(),
                _ => None,
            };
            runtime.handles.put(item.unwrap_or(RValue::Nil))
        })
    }
}

export! {
    /// A vector's items from `from` on, as a vector; `nil` when there are none, or for
    /// anything but a vector. What `& rest` binds.
    fn rt_tail(vector: Handle, from: u32) -> Handle {
        with(|runtime| {
            let tail = match runtime.handles.get(vector) {
                Some(RValue::Vector(items)) if items.len() > from as usize => {
                    RValue::Vector(items.slice(from as usize, items.len()))
                }
                _ => RValue::Nil,
            };
            runtime.handles.put(tail)
        })
    }
}

export! {
    /// `value` itself when a vector pattern can bind it: a vector or `nil`. Refuses anything
    /// else.
    fn rt_positional(value: Handle) -> Handle {
        with(|runtime| match runtime.handles.get(value) {
            Some(RValue::Vector(_) | RValue::Nil) => value,
            Some(other) => {
                runtime.error = Some(
                    OpError::TypeError {
                        op: "let",
                        expected: "a vector, a sequence or nil",
                        got: other.type_name(),
                    }
                    .to_string(),
                );
                NO_HANDLE
            }
            None => {
                runtime.error = Some(handle_not_live(value));
                NO_HANDLE
            }
        })
    }
}

export! {
    /// A map's value under the string key at `ptr`, or `missing` when the map has no such
    /// key or the value is not a map. Never refuses: a reference into the input and a `:keys`
    /// pattern both read this way.
    fn rt_field(map: Handle, ptr: *const u8, len: u32, missing: Handle) -> Handle {
        // SAFETY: the caller's promise.
        let Ok(key) = (unsafe { text(ptr, len) }) else {
            return missing;
        };
        with(|runtime| {
            let found = match runtime.handles.get(map) {
                Some(RValue::Map(m)) => m.get_str(key).cloned(),
                _ => None,
            };
            match found {
                Some(value) => runtime.handles.put(value),
                None => missing,
            }
        })
    }
}

export! {
    /// A map's value under the string key at `ptr`, or a set's matching string member, or
    /// `missing` when there is none or the target is neither. Never refuses.
    fn rt_get_key(target: Handle, ptr: *const u8, len: u32, missing: Handle) -> Handle {
        // SAFETY: the caller's promise.
        let Ok(key) = (unsafe { text(ptr, len) }) else {
            return missing;
        };
        with(|runtime| {
            let found = match runtime.handles.get(target) {
                Some(RValue::Map(m)) => m.get_str(key).cloned(),
                Some(RValue::Set(s)) if s.contains_str(key) => Some(RValue::Str(key.into())),
                _ => None,
            };
            match found {
                Some(value) => runtime.handles.put(value),
                None => missing,
            }
        })
    }
}

export! {
    /// Another handle to the same value, noted in the innermost scope. A loop that carries a
    /// value from one iteration to the next carries a handle of its own, which it can release
    /// whatever else holds the value.
    fn rt_dup(handle: Handle) -> Handle {
        with(|runtime| match runtime.handles.get(handle) {
            Some(_) if handle < 4 => handle,
            Some(value) => {
                let cloned = value.clone();
                runtime.handles.put(cloned)
            }
            None => {
                runtime.error = Some(handle_not_live(handle));
                NO_HANDLE
            }
        })
    }
}

export! {
    /// Refuse, with the text at `ptr` as the reason. Always gives [`NO_HANDLE`].
    fn rt_refuse(ptr: *const u8, len: u32) -> Handle {
        // SAFETY: the caller's promise.
        let reason = unsafe { text(ptr, len) }.map(str::to_string);
        give(Err(reason.unwrap_or_else(|e| e)))
    }
}

// ============================================================================
// What collection forms finish with
// ============================================================================

export! {
    /// `mapcat`'s result: the items of each of the `len` collections at `chunks`, in order,
    /// as one vector.
    fn rt_concat_items(chunks: *const Handle, len: u32) -> Handle {
        // SAFETY: the caller's promise.
        let handles = unsafe { slice(chunks, len) };
        with(|runtime| {
            let mut out = Vec::new();
            for &h in handles {
                let Some(chunk) = runtime.handles.get(h) else {
                    runtime.error = Some(handle_not_live(h));
                    return NO_HANDLE;
                };
                match ops::seq_items(chunk, "mapcat") {
                    Ok(items) => out.extend(items),
                    Err(e) => {
                        runtime.error = Some(e.to_string());
                        return NO_HANDLE;
                    }
                }
            }
            runtime.handles.put(RValue::Vector(out.into()))
        })
    }
}

export! {
    /// `group-by`'s result, from the `pairs` entries at `entries`: each a key's handle, then
    /// an item's. A map from each key to the vector of its items, keys in first-seen order.
    fn rt_group(entries: *const Handle, pairs: u32) -> Handle {
        // SAFETY: the caller's promise; an entry is two handles.
        give(values(unsafe { slice(entries, pairs.saturating_mul(2)) }).map(|flat| {
            let mut groups = RMap::new();
            let mut flat = flat.into_iter();
            while let (Some(key), Some(item)) = (flat.next(), flat.next()) {
                let mut members = match groups.get(&key) {
                    Some(RValue::Vector(v)) => v.clone(),
                    _ => RVector::new(),
                };
                members.push(item);
                groups.assoc(key, RValue::Vector(members));
            }
            RValue::Map(groups)
        }))
    }
}

export! {
    /// `sort-by`'s result, from the `pairs` entries at `entries`: each a key's handle, then
    /// an item's. The items in the order of their keys; items with equal keys keep their
    /// order. Refuses keys that do not compare.
    fn rt_sort_by(entries: *const Handle, pairs: u32) -> Handle {
        // SAFETY: the caller's promise; an entry is two handles.
        give(values(unsafe { slice(entries, pairs.saturating_mul(2)) }).and_then(|flat| {
            let mut keyed = Vec::with_capacity(flat.len() / 2);
            let mut flat = flat.into_iter();
            while let (Some(key), Some(item)) = (flat.next(), flat.next()) {
                keyed.push((key, item));
            }
            ops::sort_keyed(&mut keyed).map_err(|e| e.to_string())?;
            Ok(RValue::Vector(keyed.into_iter().map(|(_, item)| item).collect()))
        }))
    }
}

export! {
    /// What `get` finds in `collection` under `key`, or `missing` when there is nothing.
    fn rt_lookup(collection: Handle, key: Handle, missing: Handle) -> Handle {
        with(|runtime| {
            let Some(coll) = runtime.handles.get(collection) else {
                runtime.error = Some(handle_not_live(collection));
                return NO_HANDLE;
            };
            let Some(k) = runtime.handles.get(key) else {
                runtime.error = Some(handle_not_live(key));
                return NO_HANDLE;
            };
            match ops::lookup(coll, k) {
                Ok(Some(value)) => runtime.handles.put(value),
                Ok(None) => missing,
                Err(e) => {
                    runtime.error = Some(e.to_string());
                    NO_HANDLE
                }
            }
        })
    }
}

// ============================================================================
// Effects, groups and failures
// ============================================================================

/// An error as a value: a map with the fields an effect's error has.
fn error_value(code: &str, message: &str) -> RValue {
    let mut map = RMap::new();
    for (key, text) in [
        ("category", "permanent"),
        ("code", code),
        ("message", message),
        ("severity", "error"),
    ] {
        map.assoc(
            RValue::Str(key.to_string().into()),
            RValue::Str(text.to_string().into()),
        );
    }
    RValue::Map(map)
}

/// An error that is only a text, as a value: the text as `message`, no `code`, and the
/// category `unknown`. A refusal is one, once something catches it or it ends the program.
#[inline(never)]
fn refusal_error(reason: &str) -> RValue {
    let mut map = RMap::new();
    let text = |text: &str| RValue::Str(text.to_string().into());
    for (key, value) in [
        ("message", text(reason)),
        ("code", RValue::Nil),
        ("category", text("unknown")),
        ("severity", text("error")),
    ] {
        map.assoc(text(key), value);
    }
    RValue::Map(map)
}

/// An error an effect's import returned, as a value. An object is the error as it is.
/// Anything else is only a text.
fn error_of_answer(bytes: &[u8]) -> RValue {
    match serde_json::from_slice::<Value>(bytes) {
        Ok(json @ Value::Object(_)) => {
            value::decode_owned(json).unwrap_or_else(|e| refusal_error(&e.0))
        }
        Ok(Value::String(text)) => refusal_error(&text),
        _ => refusal_error(&String::from_utf8_lossy(bytes)),
    }
}

/// What an import answered, as the runtime keeps it, a plug is given it and a record holds
/// it: the value or the error in the exact encoding, as a group's outcome is. The import's
/// JSON is read once, here; a value that does not read is an error from then on.
fn answered(status: i32, bytes: Vec<u8>) -> Answer {
    let outcome = match status {
        0 => {
            let read = serde_json::from_slice::<Value>(&bytes)
                .map_err(|_e| {
                    #[cfg(target_arch = "wasm32")]
                    {
                        "an effect's value is not JSON".to_string()
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        format!("an effect's value is not JSON: {_e}")
                    }
                })
                .and_then(|json| value::decode_owned(json).map_err(|e| e.0))
                .and_then(|v| value::encode_exact_to_string(&v).map_err(|e| e.0));
            match read {
                Ok(text) => Outcome::Value(text.into_bytes()),
                Err(reason) => Outcome::Error(bytes_of_error(&refusal_error(&reason))),
            }
        }
        1 => Outcome::Error(bytes_of_error(&error_of_answer(&bytes))),
        2 => return Answer::NotYet(bytes),
        other => {
            #[cfg(target_arch = "wasm32")]
            let msg = {
                let _ = other;
                "unexpected effect import status"
            };
            #[cfg(not(target_arch = "wasm32"))]
            let msg = &format!("an effect's import returned the status {other}");
            Outcome::Error(bytes_of_error(&error_value("EFFECT_STATUS", msg)))
        }
    };
    Answer::Outcome(outcome)
}

/// An outcome's value or error, read from its exact encoding.
fn read_outcome(bytes: &[u8]) -> Result<RValue, String> {
    serde_json::from_slice::<Value>(bytes)
        .map_err(|e| e.to_string())
        .and_then(|json| value::decode_exact_owned(json).map_err(|e| e.0))
}

fn error_of_outcome(bytes: &[u8]) -> RValue {
    read_outcome(bytes).unwrap_or_else(|reason| refusal_error(&reason))
}

fn with_step_id(error: RValue, site: u32) -> RValue {
    let RValue::Map(mut map) = error else {
        return error;
    };
    if map.get_str("stepId").is_some() {
        return RValue::Map(map);
    }
    let step_id = tables::with(|t| {
        let group_id = t.sites.get(site as usize)?.group?;
        Some(t.groups.get(group_id as usize)?.step_id.clone())
    });
    if let Some(step_id) = step_id {
        map.assoc(
            RValue::Str("stepId".to_string().into()),
            RValue::Str(step_id.into()),
        );
    }
    RValue::Map(map)
}

fn insertion_sort<T: Ord>(items: &mut [T]) {
    for i in 1..items.len() {
        let mut j = i;
        while j > 0 && items[j] < items[j - 1] {
            items.swap(j - 1, j);
            j -= 1;
        }
    }
}

/// Uncatchable abort payload for a durable record whose payload fails to decode.
#[inline(never)]
fn record_format_abort(message: &str) -> Vec<u8> {
    let mut out = String::with_capacity(64 + message.len());
    out.push_str("{\"code\":\"RECORD_FORMAT_INCOMPATIBLE\",\"message\":");
    push_json_str(&mut out, message);
    out.push('}');
    out.into_bytes()
}

/// An error value as the embedder is given it, when it ends the program: its JSON.
#[inline(never)]
fn json_of_error(error: &RValue) -> Vec<u8> {
    match value::encode_to_string(error) {
        Ok(json) => json.into_bytes(),
        Err(e) => value::encode_to_string(&refusal_error(&e.0))
            .expect("an error of strings encodes")
            .into_bytes(),
    }
}

/// An error value as the bytes of an outcome: its exact encoding.
#[inline(never)]
fn bytes_of_error(error: &RValue) -> Vec<u8> {
    match value::encode_exact_to_string(error) {
        Ok(text) => text.into_bytes(),
        Err(e) => value::encode_exact_to_string(&refusal_error(&e.0))
            .expect("an error of strings encodes")
            .into_bytes(),
    }
}

export! {
    /// The running program's site and group tables, as the JSON text the compiler wrote.
    /// Gives 1, or 0 with the reason kept.
    fn rt_tables(ptr: *const u8, len: u32) -> i32 {
        // SAFETY: the caller's promise.
        // Tables that could give two places one key are refused: their records could be
        // replayed for, or deleted with, another place's.
        match tables::Tables::parse(unsafe { slice(ptr, len) })
            .and_then(|parsed| parsed.check_keys().map(|()| parsed))
        {
            Ok(parsed) => {
                tables::set(parsed);
                1
            }
            Err(reason) => {
                with(|runtime| runtime.error = Some(reason));
                0
            }
        }
    }
}

export! {
    /// Begin an effect call at `site`: check its required inputs, encode its arguments, and
    /// ask the plug. `options` is [`NO_HANDLE`] for a call with none.
    ///
    /// Gives 1 when compiled code must call the effect's import, with the arguments at
    /// [`rt_effect_args_ptr`], and then [`rt_effect_settle`]. Gives 0 when it must not: the
    /// outcome is known, or the call failed before it was made. Gives 2 when the body is
    /// running ahead of its turn and the call is to be started: compiled code calls the
    /// effect's start import and then [`rt_effect_started`], or [`rt_effect_deferred`] when
    /// the effect has none. In every case [`rt_effect_end`] follows.
    fn rt_effect_begin(
        site: u32,
        path: *const u32,
        path_len: u32,
        input: Handle,
        options: Handle
    ) -> i32 {
        // SAFETY: the caller's promise.
        let path_slice = unsafe { slice(path, path_len) };
        let state = with(|runtime| {
            if matches!(runtime.raised, Some(Raised::Aborted(_))) {
                runtime.call = None;
                return None;
            }
            let ahead = !runtime.ahead.is_empty();
            let probing = runtime.is_probing();
            let known = if !runtime.tickets.is_empty() {
                let key = (site, path_slice.to_vec());
                if ahead {
                    runtime.tickets.get_mut(&key).map(|(_, entry)| match entry {
                        Ticketed::Outcome(outcome) => (Some(Answer::Outcome(outcome.clone())), 0),
                        Ticketed::Skipped => (Some(Answer::Skipped), 0),
                        Ticketed::Settled(Answer::Outcome(outcome)) => {
                            (Some(Answer::Outcome(outcome.clone())), 0)
                        }
                        Ticketed::Pending(seen_epoch) => {
                            if probing {
                                let epoch = runtime.probe_epoch;
                                let fresh_hit = *seen_epoch != epoch;
                                *seen_epoch = epoch;
                                if let Some(frame) = runtime.ahead.last_mut() {
                                    frame.pending = true;
                                    if fresh_hit {
                                        frame.pending_hits = frame.pending_hits.saturating_add(1);
                                    }
                                }
                                (None, 0)
                            } else {
                                (None, 2)
                            }
                        }
                        // Not answered yet, or only after a suspension: the body stops here.
                        Ticketed::Deferred | Ticketed::Started(_) | Ticketed::Settled(_) => {
                            (None, 0)
                        }
                    })
                } else {
                    runtime.tickets.remove(&key).map(|(_, entry)| match entry {
                        Ticketed::Outcome(outcome) => (Some(Answer::Outcome(outcome)), 0),
                        Ticketed::Skipped => (Some(Answer::Skipped), 0),
                        Ticketed::Settled(answer) => (Some(answer), 0),
                        // The call was not made: it is made now, in its turn.
                        Ticketed::Pending(_) | Ticketed::Deferred => (None, 1),
                        Ticketed::Started(t) => {
                            runtime.started_by_ticket.remove(&t);
                            (None, 1)
                        }
                    })
                }
            } else {
                None
            };
            if let Some((answer, 0)) = known {
                runtime.call = Some(Call {
                    site,
                    path: path_slice.to_vec(),
                    arguments: Vec::new(),
                    answer,
                });
                return Some((ahead, probing, true, None));
            }
            let encoded = (|| -> Result<Vec<u8>, RValue> {
                let refused = |reason: String| refusal_error(&reason);
                let input_val = runtime
                    .handles
                    .get(input)
                    .ok_or_else(|| refusal_error(&handle_not_live(input)))?;
                let mut buf = String::from("{\"input\":");
                value::encode_into(&mut buf, input_val).map_err(|e| refused(e.0))?;
                if options != NO_HANDLE {
                    let options_val = runtime
                        .handles
                        .get(options)
                        .ok_or_else(|| refusal_error(&handle_not_live(options)))?;
                    buf.push_str(",\"options\":");
                    value::encode_into(&mut buf, options_val).map_err(|e| refused(e.0))?;
                }
                buf.push('}');
                Ok(buf.into_bytes())
            })();
            match encoded {
                Ok(arguments) => {
                    if let Some((answer, run)) = known {
                        runtime.call = Some(Call {
                            site,
                            path: path_slice.to_vec(),
                            arguments,
                            answer,
                        });
                        Some((ahead, probing, true, Some((Vec::new(), run))))
                    } else {
                        Some((ahead, probing, false, Some((arguments, 0))))
                    }
                }
                Err(error) => {
                    runtime.raised = Some(Raised::Error(error));
                    runtime.call = None;
                    None
                }
            }
        });
        let Some((ahead, probing, done, encoded)) = state else {
            return 0;
        };
        if done {
            return encoded.map_or(0, |(_, run)| run);
        }
        let arguments = encoded.expect("encoded arguments").0;
        let path = path_slice.to_vec();
        let before = plug::with_hook(|hook| match hook {
            Some(hook) => {
                let expiry = with(|runtime| runtime.deadlines.last().copied());
                hook.before_effect(Place { id: site, path: &path }, expiry, &arguments)
            }
            None => Before::Run,
        });
        let (answer, run) = match before {
            // Check required inputs only when the call is actually going to run, so a
            // recorded outcome, skip, or abort is served before validating new inputs.
            Before::Run => {
                let required_err = tables::with(|t| {
                    let facts = t.sites.get(site as usize)?;
                    if facts.required.is_empty() {
                        return None;
                    }
                    let group = facts.group.and_then(|g| t.groups.get(g as usize));
                    let (namespace, member) =
                        facts.effect.split_once('/').unwrap_or((&facts.effect, ""));
                    let step = required::Step {
                        id: group.map_or("", |g| g.step_id.as_str()),
                        name: group.and_then(|g| g.name.as_deref()),
                        kind: group.map_or("Effect", |g| g.kind.as_str()),
                        namespace,
                        member,
                    };
                    with(|runtime| {
                        runtime
                            .handles
                            .get(input)
                            .and_then(|v| required::check(step, v, &facts.required))
                    })
                });
                if let Some(error) = required_err {
                    let error = value::decode_owned(error).unwrap_or_else(|e| refusal_error(&e.0));
                    with(|runtime| {
                        runtime.raised = Some(Raised::Error(error));
                        runtime.call = None;
                    });
                    return 0;
                }
                if probing {
                    // During a probe pass, defer starting the import until all sibling
                    // branches in the wave have been checked without aborting.
                    let key = (site, path.clone());
                    with(|runtime| {
                        let epoch = runtime.probe_epoch;
                        let ep = runtime.current_fork_epoch;
                        if let Some((_, Ticketed::Started(old))) =
                            runtime.tickets.insert(key, (ep, Ticketed::Pending(epoch)))
                        {
                            runtime.started_by_ticket.remove(&old);
                        }
                        if let Some(frame) = runtime.ahead.last_mut() {
                            frame.pending = true;
                            frame.pending_hits = frame.pending_hits.saturating_add(1);
                        }
                    });
                    (None, 0)
                } else {
                    // Ahead of its turn a call is started, not made: 2.
                    (None, if ahead { 2 } else { 1 })
                }
            }
            Before::Use(outcome) => {
                // Fail closed with an uncatchable abort if a recorded payload is corrupt.
                let (what, bytes) = match &outcome {
                    Outcome::Value(bytes) => ("value", bytes),
                    Outcome::Error(bytes) => ("error", bytes),
                };
                if let Err(reason) = read_outcome(bytes) {
                    #[cfg(target_arch = "wasm32")]
                    let payload = {
                        let _ = (what, reason);
                        record_format_abort("a recorded effect does not read")
                    };
                    #[cfg(not(target_arch = "wasm32"))]
                    let payload = record_format_abort(&format!(
                        "a recorded effect's {what} does not read: {reason}"
                    ));
                    with(|runtime| {
                        runtime.raised = Some(Raised::Aborted(payload));
                        runtime.call = None;
                    });
                    return 0;
                }
                if ahead {
                    let key = (site, path.clone());
                    with(|runtime| {
                        let ep = runtime.current_fork_epoch;
                        runtime
                            .tickets
                            .insert(key, (ep, Ticketed::Outcome(outcome.clone())));
                    });
                }
                (Some(Answer::Outcome(outcome)), 0)
            }
            Before::Skipped => {
                if ahead {
                    let key = (site, path.clone());
                    with(|runtime| {
                        let ep = runtime.current_fork_epoch;
                        runtime.tickets.insert(key, (ep, Ticketed::Skipped));
                    });
                }
                (Some(Answer::Skipped), 0)
            }
            Before::Abort(bytes) => {
                with(|runtime| {
                    runtime.raised = Some(Raised::Aborted(bytes));
                    runtime.call = None;
                });
                return 0;
            }
        };
        with(|runtime| runtime.call = Some(Call { site, path, arguments, answer }));
        run
    }
}

export! {
    /// Where the encoded arguments of the call under way are: JSON text, an object with
    /// `input` and, when the call has them, `options`. Null when no call is under way.
    fn rt_effect_args_ptr() -> *const u8 {
        with(|runtime| runtime.call.as_ref().map_or(std::ptr::null(), |c| c.arguments.as_ptr()))
    }
}

export! {
    /// The length of the encoded arguments, in bytes.
    fn rt_effect_args_len() -> u32 {
        with(|runtime| runtime.call.as_ref().map_or(0, |c| c.arguments.len() as u32))
    }
}

export! {
    /// What the import answered: `status` 0 with a value's bytes, 1 with an error's, 2 for
    /// "not yet" with what would wake the program. The bytes are memory from [`rt_alloc`],
    /// which this gives back.
    fn rt_effect_settle(status: i32, ptr: *mut u8, len: u32) {
        // SAFETY: the caller's promise.
        let bytes = unsafe { slice(ptr.cast_const(), len) }.to_vec();
        // SAFETY: the bytes came from `rt_alloc(len)`.
        unsafe { rt_free(ptr, len) };
        let answer = answered(status, bytes);
        with(|runtime| {
            if let Some(call) = runtime.call.as_mut() {
                call.answer = Some(answer);
            }
        });
    }
}

export! {
    /// End the effect call under way: tell the plug what was answered, and give the value to
    /// continue with. Gives [`NO_HANDLE`] when the call failed or the program suspends; the
    /// failure is then on its way to [`rt_catch`] or [`rt_failure_status`].
    fn rt_effect_end() -> Handle {
        let Some(call) = with(|runtime| runtime.call.take()) else {
            return NO_HANDLE;
        };
        if matches!(call.answer, Some(Answer::Skipped)) {
            return with(|runtime| runtime.handles.put(RValue::Nil));
        }
        // Ahead of its turn the plug is not told: "after effect" is called in order.
        if with(|runtime| !runtime.ahead.is_empty()) {
            let raised = match call.answer {
                Some(Answer::Outcome(Outcome::Value(bytes))) => match read_outcome(&bytes) {
                    Ok(value) => return with(|runtime| runtime.handles.put(value)),
                    Err(_) => Raised::Ahead,
                },
                Some(Answer::Outcome(Outcome::Error(bytes))) => {
                    Raised::Error(with_step_id(error_of_outcome(&bytes), call.site))
                }
                _ => Raised::Ahead,
            };
            with(|runtime| runtime.raised = Some(raised));
            return NO_HANDLE;
        }
        let place = Place {
            id: call.site,
            path: &call.path,
        };
        let (after, wake) = plug::with_hook(|hook| match (hook, call.answer) {
            (_, None) => (
                After::Continue(Outcome::Error(bytes_of_error(&error_value(
                    "EFFECT_NOT_CALLED",
                    "an effect's import was not called",
                )))),
                None,
            ),
            (_, Some(Answer::Skipped)) => unreachable!("handled above"),
            (Some(hook), Some(Answer::Outcome(outcome))) => {
                (hook.after_effect(place, Settled::Outcome(&outcome)), None)
            }
            (Some(hook), Some(Answer::NotYet(wake))) => {
                let after = hook.after_effect(place, Settled::NotYet { wake: &wake });
                (after, Some(wake))
            }
            (None, Some(Answer::Outcome(outcome))) => (After::Continue(outcome), None),
            // With no plug nothing could resume the program.
            (None, Some(Answer::NotYet(_))) => (
                After::Continue(Outcome::Error(bytes_of_error(&error_value(
                    "CANNOT_SUSPEND",
                    "an effect asked to suspend, and this program has no plug to resume it",
                )))),
                None,
            ),
        });
        let raised = match after {
            After::Continue(Outcome::Value(bytes)) => match read_outcome(&bytes) {
                Ok(value) => return with(|runtime| runtime.handles.put(value)),
                Err(reason) => Raised::Error(refusal_error(&reason)),
            },
            After::Continue(Outcome::Error(bytes)) => {
                Raised::Error(with_step_id(error_of_outcome(&bytes), call.site))
            }
            After::Suspend => Raised::Suspended(match wake {
                Some(wake) => vec![wake],
                None => Vec::new(),
            }),
            After::Abort(bytes) => Raised::Aborted(bytes),
        };
        with(|runtime| runtime.raised = Some(raised));
        NO_HANDLE
    }
}

export! {
    /// When the call under way must have answered by: the expiry of the innermost deadline
    /// around it, in the clock's milliseconds, or -1 under none.
    fn rt_effect_expiry() -> i64 {
        with(|runtime| runtime.deadlines.last().copied().unwrap_or(-1))
    }
}

export! {
    /// Enter a deadline: `now` is what the clock gave and `millis` how long the body has.
    /// Its expiry is their sum, or the expiry of the deadline around it if that is sooner.
    /// Gives 1, or 0 with the reason kept when either is not a whole number or `millis <= 0`.
    fn rt_deadline_enter(now: Handle, millis: Handle) -> i32 {
        with(|runtime| {
            let whole = |handle: Handle| runtime.handles.get(handle).and_then(value::whole_i64);
            match (whole(now), whole(millis)) {
                (Some(now), Some(millis)) if millis > 0 => {
                    let expiry = now.saturating_add(millis);
                    let expiry = runtime.deadlines.last().map_or(expiry, |outer| expiry.min(*outer));
                    runtime.deadlines.push(expiry);
                    1
                }
                _ => {
                    runtime.error = Some(
                        "a deadline needs the clock's time as a whole number and its own length \
                         as a positive whole number of milliseconds (> 0)"
                            .to_string(),
                    );
                    0
                }
            }
        })
    }
}

export! {
    /// Leave the innermost deadline, however its body ended.
    fn rt_deadline_leave() {
        with(|runtime| {
            runtime.deadlines.pop();
        });
    }
}

export! {
    /// The call under way was started by its start import, under `ticket`.
    fn rt_effect_started(ticket: u32) {
        with(|runtime| {
            if let Some(call) = &runtime.call {
                let key = (call.site, call.path.clone());
                let ep = runtime.current_fork_epoch;
                if let Some((_, Ticketed::Started(old))) =
                    runtime.tickets.insert(key.clone(), (ep, Ticketed::Started(ticket)))
                {
                    runtime.started_by_ticket.remove(&old);
                }
                runtime.started_by_ticket.insert(ticket, key);
                if let Some(wave) = runtime.ahead.last_mut() {
                    wave.tickets.push(ticket);
                }
            }
        });
    }
}

export! {
    /// The call under way cannot be started ahead of its turn: it is made when that comes.
    fn rt_effect_deferred() {
        with(|runtime| {
            if let Some(call) = &runtime.call {
                let key = (call.site, call.path.clone());
                let ep = runtime.current_fork_epoch;
                if let Some((_, Ticketed::Started(old))) =
                    runtime.tickets.insert(key, (ep, Ticketed::Deferred))
                {
                    runtime.started_by_ticket.remove(&old);
                }
            }
        });
    }
}

export! {
    /// A parallel form begins a wave pass: with `probing != 0` (or inside an enclosing probe),
    /// bodies run ahead to check hooks and records without starting imports; with `probing == 0`,
    /// pending calls are started.
    fn rt_ahead_begin(probing: i32) {
        with(|runtime| {
            let outer_probing = runtime.is_probing();
            let probing = probing != 0 || outer_probing;
            if probing && !outer_probing {
                runtime.probe_epoch = runtime.probe_epoch.wrapping_add(1);
            }
            runtime.ahead.push(AheadFrame {
                probing,
                pending: false,
                pending_hits: 0,
                tickets: Vec::new(),
            });
        });
    }
}

export! {
    /// A body run ahead stopped. Whatever stopped it is forgotten (except an uncatchable
    /// plug abort, which halts the wave immediately): the ordered run meets it again in its
    /// turn.
    fn rt_ahead_stopped() {
        with(|runtime| {
            if !matches!(runtime.raised, Some(Raised::Aborted(_))) {
                runtime.raised = None;
            }
            runtime.error = None;
            runtime.call = None;
        });
    }
}

export! {
    /// The wave pass ends. For a probe pass, gives 1 when at least one call is ready to start
    /// and no abort occurred (propagating to an enclosing probe instead if one is active), or 0
    /// to end the waves. For a start pass, gives how many calls it started and that are not
    /// answered: the tickets to wait for, from [`rt_ticket_next`].
    fn rt_ahead_end() -> u32 {
        with(|runtime| {
            let frame = runtime.ahead.pop().unwrap_or_default();
            let depth = runtime.ahead.len();
            let reset_single = |counts: &mut Vec<u32>| {
                if let Some(count) = counts.get_mut(depth) {
                    *count = 0;
                }
            };
            if matches!(runtime.raised, Some(Raised::Aborted(_))) {
                runtime.waited.clear();
                runtime.taken = 0;
                reset_single(&mut runtime.wave_single_counts);
                return 0;
            }
            if frame.probing {
                if let Some(outer) = runtime.ahead.last_mut()
                    && outer.probing
                {
                    outer.pending |= frame.pending;
                    outer.pending_hits = outer.pending_hits.saturating_add(frame.pending_hits);
                    return 0;
                }
                if frame.pending_hits == 0 || !frame.pending {
                    reset_single(&mut runtime.wave_single_counts);
                    return 0;
                }
                if runtime.tickets.len() >= MAX_WAVE_TICKETS {
                    reset_single(&mut runtime.wave_single_counts);
                    return 0;
                }
                if frame.pending_hits <= 1 {
                    if runtime.wave_single_counts.len() <= depth {
                        runtime.wave_single_counts.resize(depth + 1, 0);
                    }
                    runtime.wave_single_counts[depth] =
                        runtime.wave_single_counts[depth].saturating_add(1);
                    if runtime.wave_single_counts[depth] >= CONSECUTIVE_SINGLE_BRANCH_LIMIT {
                        runtime.wave_single_counts[depth] = 0;
                        return 0;
                    }
                    return 1;
                }
                reset_single(&mut runtime.wave_single_counts);
                return 1;
            }
            runtime.waited.clear();
            for ticket in frame.tickets {
                if runtime
                    .started_by_ticket
                    .get(&ticket)
                    .and_then(|key| runtime.tickets.get(key))
                    .is_some_and(|(_, entry)| matches!(entry, Ticketed::Started(t) if *t == ticket))
                {
                    runtime.waited.push(ticket);
                }
            }
            insertion_sort(&mut runtime.waited);
            let mut w = 0usize;
            for r in 0..runtime.waited.len() {
                if w == 0 || runtime.waited[r] != runtime.waited[w - 1] {
                    runtime.waited[w] = runtime.waited[r];
                    w += 1;
                }
            }
            runtime.waited.truncate(w);
            runtime.taken = 0;
            if runtime.waited.is_empty() {
                reset_single(&mut runtime.wave_single_counts);
            }
            runtime.waited.len() as u32
        })
    }
}

export! {
    /// Where the tickets to wait for are: 32-bit integers, as many as [`rt_ahead_end`] gave.
    fn rt_tickets_ptr() -> *const u32 {
        with(|runtime| runtime.waited.as_ptr())
    }
}

export! {
    /// The next ticket to take the answer of, or -1 when all were taken.
    fn rt_ticket_next() -> i32 {
        with(|runtime| match runtime.waited.get(runtime.taken) {
            Some(ticket) => {
                runtime.taken += 1;
                *ticket as i32
            }
            None => -1,
        })
    }
}

export! {
    /// What the call started under `ticket` answered, as [`rt_effect_settle`] takes it.
    fn rt_ticket_settle(ticket: u32, status: i32, ptr: *mut u8, len: u32) {
        // SAFETY: the caller's promise.
        let bytes = unsafe { slice(ptr.cast_const(), len) }.to_vec();
        // SAFETY: the bytes came from `rt_alloc(len)`.
        unsafe { rt_free(ptr, len) };
        let answer = answered(status, bytes);
        with(|runtime| {
            if let Some(key) = runtime.started_by_ticket.remove(&ticket)
                && let Some((_, entry)) = runtime.tickets.get_mut(&key)
                && matches!(entry, Ticketed::Started(started) if *started == ticket)
            {
                *entry = Ticketed::Settled(answer);
            }
        });
    }
}

export! {
    /// Catch what is unwinding: the error as a value, for a `try`'s handler. A refusal is an
    /// error too. Gives [`NO_HANDLE`] for a suspension, which nothing catches, and when
    /// nothing is unwinding.
    fn rt_catch() -> Handle {
        with(|runtime| match runtime.raised.take() {
            Some(Raised::Error(error)) => {
                runtime.error = None;
                runtime.handles.put(error)
            }
            Some(suspended) => {
                runtime.raised = Some(suspended);
                NO_HANDLE
            }
            None => match runtime.error.take() {
                Some(reason) => runtime.handles.put(refusal_error(&reason)),
                None => NO_HANDLE,
            },
        })
    }
}

fn take_deferrable_error(runtime: &mut Runtime) -> Option<RValue> {
    match runtime.raised.take() {
        Some(Raised::Error(error)) => {
            runtime.error = None;
            Some(error)
        }
        Some(other) => {
            runtime.raised = Some(other);
            None
        }
        None => runtime.error.take().map(|reason| refusal_error(&reason)),
    }
}

export! {
    /// Catch a failure unwinding from a `future` branch in plain (no-plug) mode without
    /// pulling durable id maps into plain runtime modules.
    fn rt_wave_defer_error() -> Handle {
        with(|runtime| {
            let Some(error) = take_deferrable_error(runtime) else {
                return NO_HANDLE;
            };
            runtime
                .handles
                .put(RValue::DeferredError(Deferred::shared(error, false)))
        })
    }
}

export! {
    /// Catch a failure unwinding from a `future` branch and wrap it in an unconstructible
    /// [`RValue::DeferredError`], to be raised when `@future` is dereferenced.
    /// Attaches the failing branch's key (`branch_frame_path`) as `Deferred.id` and
    /// registers it in `deferred_by_id` (in ordered mode) so descendant branches can
    /// reference it by id without payload duplication.
    /// Gives [`NO_HANDLE`] for a suspension or abort, which must not be deferred.
    fn rt_defer_error() -> Handle {
        with(|runtime| {
            let Some(error) = take_deferrable_error(runtime) else {
                return NO_HANDLE;
            };
            let (id, mode) = runtime
                .branch_stack
                .last()
                .map_or((None, 0), |f| (f.branch_frame_path.clone(), f.mode));
            let ordered = mode == 0 && runtime.ahead.is_empty();
            let d = match id {
                Some(id) if ordered => {
                    let d = Deferred::shared_with_id(Some(Rc::clone(&id)), error, false);
                    runtime.deferred_by_id.insert(Rc::clone(&id), Rc::clone(&d));
                    for bframe in &mut runtime.branch_stack {
                        for gframe in &mut bframe.open_groups {
                            push_unique_rc(&mut gframe.created_in_group, Rc::clone(&id));
                        }
                    }
                    d
                }
                Some(id) => {
                    let d = Deferred::shared_with_id(Some(Rc::clone(&id)), error, false);
                    let ep = runtime.current_fork_epoch;
                    push_wave_deferred(&mut runtime.wave_deferred_by_id, ep, id, Rc::clone(&d));
                    d
                }
                None => Deferred::shared(error, false),
            };
            runtime.handles.put(RValue::DeferredError(d))
        })
    }
}

export! {
    /// How the program ended when it gave no value: 2 for a suspension, 3 for an uncatchable
    /// plug abort, 0 for an error.
    fn rt_failure_status() -> i32 {
        with(|runtime| match runtime.raised {
            Some(Raised::Suspended(_)) => 2,
            Some(Raised::Aborted(_)) => 3,
            _ => 0,
        })
    }
}

export! {
    /// What the program ended with when it gave no value, as a string value, and forget it.
    /// For an error, the error as JSON. For a suspension, a JSON array of what would wake
    /// the program: each as the import gave it when that was JSON, else as a string. For an
    /// abort, its payload as JSON (or wrapped as a refusal error when not valid JSON).
    fn rt_failure_text() -> Handle {
        with(|runtime| {
            let text = match (runtime.raised.take(), runtime.error.take()) {
                (Some(Raised::Suspended(wakes)), _) => {
                    let mut out = String::from("[");
                    for (i, wake) in wakes.iter().enumerate() {
                        if i > 0 {
                            out.push(',');
                        }
                        if serde_json::from_slice::<Value>(wake).is_ok() {
                            out.push_str(&String::from_utf8_lossy(wake));
                        } else {
                            push_json_str(&mut out, &String::from_utf8_lossy(wake));
                        }
                    }
                    out.push(']');
                    out.into_bytes()
                }
                (Some(Raised::Aborted(bytes)), _) => {
                    if serde_json::from_slice::<Value>(&bytes).is_ok() {
                        bytes
                    } else {
                        json_of_error(&refusal_error(&String::from_utf8_lossy(&bytes)))
                    }
                }
                (Some(Raised::Error(error)), _) => json_of_error(&error),
                (None, Some(reason)) => json_of_error(&refusal_error(&reason)),
                (Some(Raised::Ahead), _) | (None, None) => {
                    json_of_error(&refusal_error("the program gave no value"))
                }
            };
            let s = String::from_utf8(text)
                .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
            runtime.handles.put(RValue::Str(s.into()))
        })
    }
}

export! {
    /// A body of a parallel form did not finish. When it suspended (or stopped ahead of its
    /// turn in wave mode), keep what would wake it and give 1: the form's other bodies still
    /// run. When it failed, give 0 and leave the error unwinding.
    fn rt_suspension_hold() -> i32 {
        with(|runtime| {
            let depth = runtime.handles.depth();
            match runtime.raised.take() {
                Some(Raised::Suspended(wakes)) => {
                    for w in wakes {
                        runtime.held.push((depth, w));
                    }
                    1
                }
                Some(Raised::Ahead) => 1,
                other => {
                    runtime.raised = other;
                    0
                }
            }
        })
    }
}

export! {
    /// A parallel form has run all its bodies and some suspended (or stopped ahead): the
    /// program suspends (or stops ahead in wave mode).
    fn rt_suspension_release() {
        with(|runtime| {
            let depth = runtime.handles.depth();
            let mut wakes = Vec::new();
            let mut i = 0;
            while i < runtime.held.len() {
                if runtime.held[i].0 >= depth {
                    wakes.push(runtime.held.swap_remove(i).1);
                } else {
                    i += 1;
                }
            }
            if !runtime.ahead.is_empty() {
                runtime.raised = Some(Raised::Ahead);
            } else {
                runtime.raised = Some(Raised::Suspended(wakes));
            }
        });
    }
}

export! {
    /// Whether the program is suspending or stopping ahead in wave mode: 1 when what unwinds
    /// is a suspension or `Raised::Ahead`.
    fn rt_suspending() -> i32 {
        with(|runtime| {
            i32::from(matches!(
                runtime.raised,
                Some(Raised::Suspended(_) | Raised::Ahead)
            ))
        })
    }
}

export! {
    /// The fingerprint of the module running, as the compiler wrote it: what was taken where
    /// the program suspends is good for this module and no other.
    fn rt_build(ptr: *const u8, len: u32) {
        // SAFETY: the caller's promise.
        let build = unsafe { text(ptr, len) }.ok().map(str::to_string);
        with(|runtime| runtime.build = build);
    }
}

export! {
    /// The address of two 32-bit integers, the address and length of what was taken where
    /// the program last suspended ([`rt_branch_capture_end`]); 0 when nothing was.
    fn rt_snapshot_taken() -> *const u32 {
        with(|runtime| {
            runtime
                .snapshot
                .as_ref()
                .map_or(std::ptr::null(), |(_, at)| at.as_ptr())
        })
    }
}

/// The program takes other than the capture holds: it was not taken where the program is
/// going. Abort, rather than run on from state that is not the program's own.
#[inline(never)]
fn restore_mismatch(runtime: &mut Runtime) {
    runtime.branch_restore = None;
    runtime.raised = Some(Raised::Aborted(
        br#"{"error":"the program did not take what the capture holds"}"#.to_vec(),
    ));
}

// ============================================================================
// Event Horizon branch pairs and checkpoints
// ============================================================================

#[inline(never)]
fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let code = c as u32;
                out.push_str("\\u00");
                let hi = (code >> 4) & 0xf;
                let lo = code & 0xf;
                out.push(char::from_digit(hi, 16).unwrap_or('0'));
                out.push(char::from_digit(lo, 16).unwrap_or('0'));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn push_opt_json_str(out: &mut String, s: Option<&str>) {
    match s {
        Some(s) => push_json_str(out, s),
        None => out.push_str("null"),
    }
}

#[inline(never)]
fn push_i64_dec(out: &mut String, n: i64) {
    if n < 0 {
        out.push('-');
    }
    let mut mag = n.unsigned_abs();
    if mag == 0 {
        out.push('0');
        return;
    }
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    while mag > 0 {
        i -= 1;
        buf[i] = b'0' + (mag % 10) as u8;
        mag /= 10;
    }
    // SAFETY: ASCII digits only.
    out.push_str(unsafe { std::str::from_utf8_unchecked(&buf[i..]) });
}

fn push_u32_array(out: &mut String, xs: &[u32]) {
    out.push('[');
    for (i, &x) in xs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_i64_dec(out, i64::from(x));
    }
    out.push(']');
}

fn push_i64_array(out: &mut String, xs: &[i64]) {
    out.push('[');
    for (i, &x) in xs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_i64_dec(out, x);
    }
    out.push(']');
}

fn has_id_rc(ids: &[Rc<str>], needle: &str) -> bool {
    ids.iter().any(|s| &**s == needle)
}

fn push_unique_rc(ids: &mut Vec<Rc<str>>, id: Rc<str>) {
    if !has_id_rc(ids, &id) {
        ids.push(id);
    }
}

fn push_wave_deferred(
    list: &mut Vec<(u32, Rc<str>, Rc<Deferred>)>,
    ep: u32,
    id: Rc<str>,
    d: Rc<Deferred>,
) {
    for (slot_ep, existing_id, existing_d) in list.iter_mut() {
        if **existing_id == *id {
            *slot_ep = ep;
            *existing_d = d;
            return;
        }
    }
    list.push((ep, id, d));
}

fn push_raised_field(out: &mut String, raised_ids: &[Rc<str>]) {
    if raised_ids.is_empty() {
        return;
    }
    let mut raised: Vec<&str> = raised_ids.iter().map(|s| &**s).collect();
    insertion_sort(&mut raised);
    out.push_str(",\"raised\":[");
    for (i, id) in raised.into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        push_json_str(out, id);
    }
    out.push(']');
}

fn push_pair_header(
    out: &mut String,
    build: Option<&str>,
    branch_id: u32,
    pc: u32,
    local_path: &[u32],
) {
    out.push_str("{\"build\":");
    push_opt_json_str(out, build);
    out.push_str(",\"branch\":");
    push_i64_dec(out, i64::from(branch_id));
    out.push_str(",\"pc\":");
    push_i64_dec(out, i64::from(pc));
    out.push_str(",\"path\":");
    push_u32_array(out, local_path);
}

#[inline(never)]
fn restore_paused_branch(
    runtime: &mut Runtime,
    branch_id: u32,
    pc: u32,
    local_path: Vec<u32>,
    deadlines: Vec<i64>,
    values: Vec<RValue>,
    (raised_ids, raised_groups): (&[String], &[bool]),
) -> i32 {
    let meta = tables::with(|t| {
        t.branch(branch_id)
            .filter(|b| pc < b.num_states)
            .and_then(|b| b.states.get(&pc))
            .map(|s| (s.open_groups.clone(), s.deadline_depth))
    });
    let Some((open_groups, deadline_depth)) = meta else {
        return -1;
    };
    if deadlines.len() != deadline_depth as usize
        || (!raised_groups.is_empty() && raised_groups.len() != open_groups.len())
    {
        return -1;
    }
    let mut prev_dl = runtime.deadlines.len();
    if let Some(frame) = runtime.branch_stack.last_mut() {
        prev_dl = frame.prev_deadline_len;
        for (idx, gid) in open_groups.into_iter().rev().enumerate() {
            frame.open_groups.push(GroupFrame {
                group: gid,
                created_in_group: Vec::new(),
                raised_ancestor_deferred: raised_groups.get(idx).copied().unwrap_or(false),
            });
        }
        for id in raised_ids {
            push_unique_rc(&mut frame.raised_ids, Rc::from(id.as_str()));
        }
    }
    runtime.branch_restore = Some((
        prev_dl,
        BranchRestore {
            local_path,
            deadlines,
            values: values.into(),
        },
    ));
    pc as i32
}

fn propagate_raised_to_parent(branch_stack: &mut [BranchFrame], raised_ids: Vec<Rc<str>>) {
    if let Some(parent) = branch_stack.last_mut() {
        for id in raised_ids {
            if has_id_rc(&parent.ancestor_ids, &id) {
                push_unique_rc(&mut parent.raised_ids, id);
            }
        }
    }
}

#[inline(never)]
fn encode_with_vec_ancestors(values: &[RValue], ancestors: &[Rc<str>]) -> Result<Value, String> {
    let anc_set: HashSet<Rc<str>> = ancestors.iter().cloned().collect();
    crate::snapshot::encode_with_ancestors(values, &anc_set).map_err(|e| e.to_string())
}

fn json_u32(v: &Value, key: &str) -> Option<u32> {
    v.get(key)
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
}

fn clear_root_durable_state(runtime: &mut Runtime) {
    runtime.branch_stack.clear();
    runtime.wave_pairs.clear();
    runtime.deferred_by_id.clear();
    runtime.wave_deferred_by_id.clear();
    runtime.fork_epochs.clear();
    runtime.current_fork_epoch = 0;
}

fn branch_pair_key(branch_id: u32, path_slice: &[u32]) -> Option<Vec<u8>> {
    let branch_info = tables::with(|t| t.branch(branch_id).map(|m| (m.group, m.is_each_item)));
    if let Some((group, is_each_item)) = branch_info {
        let key = if is_each_item {
            let (&item_idx, parent_path) = path_slice.split_last()?;
            tables::with_keys(|t| {
                runtara_durable_keys::pair_key(group, parent_path, Some(item_idx), t)
            })
        } else {
            tables::with_keys(|t| runtara_durable_keys::pair_key(group, path_slice, None, t))
        };
        key.ok().map(|k| k.to_string().into_bytes())
    } else if branch_id == 0 && path_slice.is_empty() {
        tables::with_keys(|t| runtara_durable_keys::pair_key(None, &[], None, t))
            .ok()
            .map(|k| k.to_string().into_bytes())
    } else {
        None
    }
}

fn mark_group_frames_raised(branch_stack: &mut [BranchFrame], id: &str) {
    for bframe in branch_stack {
        for gframe in &mut bframe.open_groups {
            if !has_id_rc(&gframe.created_in_group, id) {
                gframe.raised_ancestor_deferred = true;
            }
        }
    }
}

fn parse_u32_array(value: Option<&Value>) -> Option<Vec<u32>> {
    let arr = value?.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for v in arr {
        out.push(u32::try_from(v.as_u64()?).ok()?);
    }
    Some(out)
}

fn parse_i64_array(value: Option<&Value>) -> Option<Vec<i64>> {
    let arr = value?.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for v in arr {
        out.push(v.as_i64()?);
    }
    Some(out)
}

fn parse_bool_array(value: Option<&Value>) -> Option<Vec<bool>> {
    let Some(val) = value else {
        return Some(Vec::new());
    };
    let arr = val.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for v in arr {
        out.push(v.as_bool()?);
    }
    Some(out)
}

fn parse_raised_array(value: Option<&Value>) -> Option<Vec<String>> {
    let Some(val) = value else {
        return Some(Vec::new());
    };
    let arr = val.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for v in arr {
        out.push(v.as_str()?.to_string());
    }
    Some(out)
}

#[inline(never)]
fn decode_pair_values(
    runtime: &mut Runtime,
    snapshot_json: &Value,
    mode: i32,
) -> Option<Vec<RValue>> {
    if mode == 0 {
        crate::snapshot::decode_with_ancestors(snapshot_json, &mut runtime.deferred_by_id).ok()
    } else {
        let mut map = runtime.deferred_by_id.clone();
        for (_, k, v) in &runtime.wave_deferred_by_id {
            map.entry(Rc::clone(k)).or_insert_with(|| Rc::clone(v));
        }
        let vals = crate::snapshot::decode_with_ancestors(snapshot_json, &mut map).ok()?;
        let ep = runtime.current_fork_epoch;
        for (k, v) in map {
            if !runtime.deferred_by_id.contains_key(&k) {
                push_wave_deferred(&mut runtime.wave_deferred_by_id, ep, k, v);
            }
        }
        Some(vals)
    }
}

fn push_branch_frame(runtime: &mut Runtime, branch_id: u32, bp_key: Vec<u8>, mode: i32) {
    let ancestor_ids = if branch_id == 0 {
        Vec::new()
    } else {
        let mut ids = runtime
            .branch_stack
            .last()
            .map(|p| p.ancestor_ids.clone())
            .unwrap_or_default();
        for k in runtime.deferred_by_id.keys() {
            push_unique_rc(&mut ids, Rc::clone(k));
        }
        if mode == 1 {
            for (_, k, _) in &runtime.wave_deferred_by_id {
                push_unique_rc(&mut ids, Rc::clone(k));
            }
        }
        ids
    };
    let prev_deadline_len = runtime.deadlines.len();
    let branch_frame_path = std::str::from_utf8(&bp_key)
        .ok()
        .filter(|s| !s.is_empty())
        .map(Rc::from);
    runtime.branch_stack.push(BranchFrame {
        branch_id,
        bp_key,
        branch_frame_path,
        ancestor_ids,
        raised_ids: Vec::new(),
        prev_deadline_len,
        open_groups: Vec::new(),
        pending_ended_pairs: Vec::new(),
        mode,
    });
}

fn enter_branch_wave_pair(
    runtime: &mut Runtime,
    branch_id: u32,
    path_slice: &[u32],
) -> Option<i32> {
    let key = (branch_id, path_slice.to_vec());
    let wp = runtime.wave_pairs.get(&key)?.1.pair.clone()?;
    match wp {
        WavePair::Ended { value, raised_ids } => {
            if branch_id == 0 {
                return Some(-1);
            }
            if let Some(frame) = runtime.branch_stack.pop() {
                runtime.deadlines.truncate(frame.prev_deadline_len);
            }
            let rcs: Vec<Rc<str>> = raised_ids.into_iter().map(Rc::from).collect();
            propagate_raised_to_parent(&mut runtime.branch_stack, rcs);
            runtime.branch_ended_value = Some(value);
            Some(-2)
        }
        WavePair::Paused {
            pc,
            local_path,
            deadlines,
            values,
            raised_ids,
            raised_groups,
        } => Some(restore_paused_branch(
            runtime,
            branch_id,
            pc,
            local_path,
            deadlines,
            values,
            (&raised_ids, &raised_groups),
        )),
    }
}

fn capture_wave_pair_common(
    runtime: &mut Runtime,
    branch_id: u32,
    path_slice: &[u32],
    local_path_len: u32,
    pc: u32,
    deadline_depth: u32,
    frame_info: (usize, Vec<String>, Vec<bool>),
) {
    let local_start = path_slice.len().saturating_sub(local_path_len as usize);
    let (branch_path, local_path) = path_slice.split_at(local_start);
    let (prev_dl, raised_ids, raised_groups) = frame_info;
    let values = std::mem::take(&mut runtime.capture);
    let refused = runtime.capture_refused.take().is_some();
    let branch_deadlines = &runtime.deadlines[prev_dl.min(runtime.deadlines.len())..];
    let key = (branch_id, branch_path.to_vec());
    if refused || branch_deadlines.len() != deadline_depth as usize {
        if let Some((_, slot)) = runtime.wave_pairs.get_mut(&key) {
            slot.pair = None;
        }
        return;
    }
    let ep = runtime.current_fork_epoch;
    let paused = WavePair::Paused {
        pc,
        local_path: local_path.to_vec(),
        deadlines: branch_deadlines.to_vec(),
        values,
        raised_ids,
        raised_groups,
    };
    let entry = runtime
        .wave_pairs
        .entry(key)
        .or_insert_with(|| (ep, WaveSlot::default()));
    entry.0 = ep;
    entry.1.pair = Some(paused);
}

export! {
    /// Lightweight in-memory wave-mode branch entry used when no plug is present.
    fn rt_wave_enter(
        branch_id: u32,
        path_ptr: *const u32,
        path_len: u32,
        mode: i32
    ) -> i32 {
        // SAFETY: the caller's promise.
        let path_slice = unsafe { slice(path_ptr, path_len) };
        with(|runtime| {
            let prev_deadline_len = runtime.deadlines.len();
            runtime.branch_restore = None;
            runtime.wave_stack.push(WaveFrame {
                branch_id,
                prev_deadline_len,
            });
            if mode == 0 {
                runtime.wave_pairs.remove(&(branch_id, path_slice.to_vec()));
            } else if mode == 1
                && let Some(wp) = runtime
                    .wave_pairs
                    .get(&(branch_id, path_slice.to_vec()))
                    .and_then(|(_, slot)| slot.pair.clone())
            {
                match wp {
                    WavePair::Ended { value, .. } => {
                        if branch_id == 0 {
                            return -1;
                        }
                        runtime.wave_stack.pop();
                        runtime.deadlines.truncate(prev_deadline_len);
                        runtime.branch_ended_value = Some(value);
                        return -2;
                    }
                    WavePair::Paused {
                        pc,
                        local_path,
                        deadlines,
                        values,
                        ..
                    } => {
                        runtime.branch_restore = Some((
                            prev_deadline_len,
                            BranchRestore {
                                local_path,
                                deadlines,
                                values: values.into(),
                            },
                        ));
                        return pc as i32;
                    }
                }
            }
            -1
        })
    }
}

export! {
    /// Lightweight in-memory wave-mode branch capture finalization (no plug).
    fn rt_wave_capture_end(
        branch_id: u32,
        pc: u32,
        path_ptr: *const u32,
        path_len: u32,
        local_path_len: u32,
        deadline_depth: u32,
        mode: i32
    ) {
        // SAFETY: the caller's promise.
        let path_slice = unsafe { slice(path_ptr, path_len) };
        with(|runtime| {
            if mode == 1 {
                let prev_dl = runtime
                    .wave_stack
                    .iter()
                    .rposition(|f| f.branch_id == branch_id)
                    .map_or(0, |idx| runtime.wave_stack[idx].prev_deadline_len);
                capture_wave_pair_common(
                    runtime,
                    branch_id,
                    path_slice,
                    local_path_len,
                    pc,
                    deadline_depth,
                    (prev_dl, Vec::new(), Vec::new()),
                );
            } else {
                runtime.capture.clear();
                runtime.capture_refused = None;
            }
        });
    }
}

export! {
    /// Lightweight in-memory wave-mode branch completion (no plug).
    fn rt_wave_end(
        branch_id: u32,
        path_ptr: *const u32,
        path_len: u32,
        val_handle: Handle,
        mode: i32
    ) {
        // SAFETY: the caller's promise.
        let path_slice = unsafe { slice(path_ptr, path_len) };
        with(|runtime| {
            let Some(frame) = runtime.wave_stack.pop() else {
                if branch_id == 0 && mode == 0 {
                    runtime.wave_pairs.clear();
                    runtime.fork_epochs.clear();
                    runtime.current_fork_epoch = 0;
                }
                return;
            };
            runtime.deadlines.truncate(frame.prev_deadline_len);
            if branch_id > 0
                && mode == 1
                && let Some(val) = runtime.handles.get(val_handle).cloned()
            {
                let key = (branch_id, path_slice.to_vec());
                let ep = runtime.current_fork_epoch;
                let ended = WavePair::Ended {
                    value: val,
                    raised_ids: Vec::new(),
                };
                let entry = runtime
                    .wave_pairs
                    .entry(key)
                    .or_insert_with(|| (ep, WaveSlot::default()));
                entry.0 = ep;
                entry.1.pair = Some(ended);
            }
            if branch_id == 0 && mode == 0 {
                runtime.wave_stack.clear();
                runtime.wave_pairs.clear();
                runtime.fork_epochs.clear();
                runtime.current_fork_epoch = 0;
            }
        });
    }
}

export! {
    /// Leave the active wave branch on suspension or uncaught error unwind (no plug).
    fn rt_wave_leave(mode: i32) {
        with(|runtime| {
            runtime.branch_restore = None;
            let Some(frame) = runtime.wave_stack.pop() else {
                return;
            };
            runtime.deadlines.truncate(frame.prev_deadline_len);
            if frame.branch_id == 0 && mode == 0 {
                runtime.wave_stack.clear();
                runtime.wave_pairs.clear();
                runtime.fork_epochs.clear();
                runtime.current_fork_epoch = 0;
            }
        });
    }
}

export! {
    /// Begin a `ForkPar`/`ForkEach` wave scope so nested forks clean up only their own
    /// wave/ahead entries without leaking or clobbering enclosing siblings.
    fn rt_ahead_fork_enter() {
        with(|runtime| {
            runtime.next_fork_epoch = runtime.next_fork_epoch.wrapping_add(1);
            if runtime.next_fork_epoch == 0 {
                runtime.next_fork_epoch = 1;
            }
            let ep = runtime.next_fork_epoch;
            runtime.fork_epochs.push(ep);
            runtime.current_fork_epoch = ep;
        });
    }
}

fn clear_fork_scope(runtime: &mut Runtime, mode: i32, suspend: i32, durable: bool) {
    let ep_opt = runtime.fork_epochs.pop();
    let parent_ep = runtime.fork_epochs.last().copied().unwrap_or(0);
    runtime.current_fork_epoch = parent_ep;
    if suspend != 0 && mode != 0 {
        if runtime.fork_epochs.is_empty() {
            runtime.wave_single_counts.clear();
        }
        return;
    }
    if mode == 0
        && suspend == 0
        && durable
        && runtime.ahead.is_empty()
        && let Some(frame) = runtime.branch_stack.last_mut()
    {
        frame.pending_ended_pairs.clear();
    }
    let Some(ep) = ep_opt else {
        if mode == 0 {
            runtime.tickets.clear();
            runtime.started_by_ticket.clear();
        } else {
            runtime.tickets.retain(|_, (_, t)| {
                matches!(
                    t,
                    Ticketed::Started(_) | Ticketed::Settled(_) | Ticketed::Deferred
                )
            });
            runtime
                .started_by_ticket
                .retain(|_, key| runtime.tickets.contains_key(key));
        }
        runtime.wave_pairs.clear();
        if durable {
            runtime.entered.clear();
            runtime.wave_deferred_by_id.clear();
        }
        runtime.wave_single_counts.clear();
        return;
    };

    runtime.tickets.retain(|_, (e, entry)| {
        if *e < ep {
            return true;
        }
        if mode != 0
            && matches!(
                entry,
                Ticketed::Started(_) | Ticketed::Settled(_) | Ticketed::Deferred
            )
        {
            *e = parent_ep;
            return true;
        }
        if let Ticketed::Started(t) = entry {
            runtime.started_by_ticket.remove(t);
        }
        false
    });
    runtime.wave_pairs.retain(|_, (e, _)| *e < ep);
    if durable {
        runtime.entered.retain(|_, (e, _)| *e < ep);
        runtime.wave_deferred_by_id.retain(|(e, _, _)| *e < ep);
    }
    if runtime.fork_epochs.is_empty() {
        runtime.wave_single_counts.clear();
    }
}

export! {
    /// Clear wave-ahead state in plain (no-plug) mode for the current fork scope.
    fn rt_wave_ahead_clear(mode: i32, suspend: i32) {
        with(|runtime| clear_fork_scope(runtime, mode, suspend, false));
    }
}

export! {
    /// Enter compiled branch `branch_id` at `path` in `mode` (`0 = ordered`, `1 = ahead`).
    ///
    /// Returns:
    /// - `-2` when a valid ended pair exists for this child branch (value in [`rt_branch_ended_value`]);
    /// - `pc >= 0` when a valid non-stale paused pair exists for this branch;
    /// - `-1` when no usable pair exists (start from `pc = 0`).
    fn rt_branch_enter(
        branch_id: u32,
        path_ptr: *const u32,
        path_len: u32,
        mode: i32
    ) -> i32 {
        // SAFETY: the caller's promise.
        let path_slice = unsafe { slice(path_ptr, path_len) };
        let path_vec = path_slice.to_vec();
        let bp_key = branch_pair_key(branch_id, path_slice);
        if mode == 1
            && let Some(res) = with(|runtime| {
                let key_bytes = bp_key.clone().unwrap_or_default();
                runtime.branch_restore = None;
                push_branch_frame(runtime, branch_id, key_bytes, mode);
                enter_branch_wave_pair(runtime, branch_id, path_slice)
            })
        {
            return res;
        }
        let pair_bytes = bp_key.as_ref().and_then(|key| {
            let cached = with(|runtime| {
                if mode == 1 {
                    runtime
                        .wave_pairs
                        .get(&(branch_id, path_vec.clone()))
                        .and_then(|(_, slot)| slot.store_checked.clone())
                } else {
                    runtime
                        .wave_pairs
                        .remove(&(branch_id, path_vec.clone()))
                        .and_then(|(_, slot)| slot.store_checked)
                }
            });
            if let Some(hit) = cached {
                return hit;
            }
            let fetched =
                plug::with_hook(|hook| hook.and_then(|h| h.get_pair(key, path_slice)));
            if mode == 1 {
                with(|runtime| {
                    let ep = runtime.current_fork_epoch;
                    let entry = runtime
                        .wave_pairs
                        .entry((branch_id, path_vec.clone()))
                        .or_insert_with(|| (ep, WaveSlot::default()));
                    entry.0 = ep;
                    entry.1.store_checked = Some(fetched.clone());
                });
            }
            fetched
        });

        with(|runtime| {
            if mode != 1 || runtime.branch_stack.last().is_none_or(|f| f.branch_id != branch_id) {
                runtime.branch_restore = None;
                let key_bytes = bp_key.unwrap_or_default();
                push_branch_frame(runtime, branch_id, key_bytes, mode);
            }
            let prev_deadline_len = runtime
                .branch_stack
                .last()
                .map_or(runtime.deadlines.len(), |f| f.prev_deadline_len);

            let Some(bytes) = pair_bytes else {
                return -1;
            };
            let Ok(taken) = serde_json::from_slice::<Value>(&bytes) else {
                return -1;
            };
            let taken_by = taken.get("build").and_then(Value::as_str);
            if taken_by.is_none() || taken_by != runtime.build.as_deref() {
                return -1;
            }

            if let Some(ended_json) = taken.get("ended") {
                if branch_id == 0 {
                    return -1;
                }
                let Some(raised_list) = parse_raised_array(taken.get("raised")) else {
                    return -1;
                };
                let Some(mut vals) = decode_pair_values(runtime, ended_json, mode) else {
                    return -1;
                };
                if vals.len() != 1 {
                    return -1;
                }
                let val = vals.pop().expect("len == 1");
                runtime.branch_stack.pop();
                runtime.deadlines.truncate(prev_deadline_len);
                if mode == 0 {
                    crate::snapshot::apply_raised(&raised_list, &runtime.deferred_by_id);
                    for id in &raised_list {
                        mark_group_frames_raised(&mut runtime.branch_stack, id);
                    }
                }
                let rcs: Vec<Rc<str>> = raised_list.into_iter().map(Rc::from).collect();
                propagate_raised_to_parent(&mut runtime.branch_stack, rcs);
                runtime.branch_ended_value = Some(val);
                return -2;
            }

            let Some(branch) = json_u32(&taken, "branch") else {
                return -1;
            };
            if branch != branch_id {
                return -1;
            }
            let Some(pc) = json_u32(&taken, "pc") else {
                return -1;
            };
            let Some(local_path) = parse_u32_array(taken.get("path")) else {
                return -1;
            };
            let Some(deadlines) = parse_i64_array(taken.get("deadlines")) else {
                return -1;
            };
            let Some(raised_list) = parse_raised_array(taken.get("raised")) else {
                return -1;
            };
            let Some(raised_groups) = parse_bool_array(taken.get("raisedGroups")) else {
                return -1;
            };
            let Some(values_json) = taken.get("values") else {
                return -1;
            };
            let Some(decoded_vals) = decode_pair_values(runtime, values_json, mode) else {
                return -1;
            };

            let res = restore_paused_branch(
                runtime,
                branch_id,
                pc,
                local_path,
                deadlines,
                decoded_vals,
                (&raised_list, &raised_groups),
            );
            if res >= 0 && mode == 0 {
                crate::snapshot::apply_raised(&raised_list, &runtime.deferred_by_id);
                for id in &raised_list {
                    mark_group_frames_raised(&mut runtime.branch_stack, id);
                }
            }
            res
        })
    }
}

export! {
    /// Take the value of an ended child branch restored by [`rt_branch_enter`] (`-2`).
    fn rt_branch_ended_value() -> Handle {
        with(|runtime| match runtime.branch_ended_value.take() {
            Some(value) => runtime.handles.put(value),
            None => {
                restore_mismatch(runtime);
                NO_HANDLE
            }
        })
    }
}

export! {
    /// Pop the next restored live-slot value for the active branch.
    fn rt_branch_restore_slot() -> Handle {
        with(|runtime| {
            let next = runtime
                .branch_restore
                .as_mut()
                .and_then(|(_, r)| r.values.pop_front());
            match next {
                Some(value) => runtime.handles.put(value),
                None => {
                    restore_mismatch(runtime);
                    NO_HANDLE
                }
            }
        })
    }
}

export! {
    /// Pop the next restored sequential-each item vector into `handles[0..room]`.
    fn rt_branch_restore_items(handles: *mut Handle, room: u32) -> u32 {
        with(|runtime| {
            let next = runtime
                .branch_restore
                .as_mut()
                .and_then(|(_, r)| r.values.pop_front());
            let items = match next {
                Some(RValue::Vector(items)) if items.len() <= room as usize => items,
                _ => {
                    restore_mismatch(runtime);
                    return u32::MAX;
                }
            };
            for (i, item) in items.iter().enumerate() {
                let handle = runtime.handles.put(item.clone());
                // SAFETY: caller guarantees `room` writable `Handle` slots at `handles`.
                unsafe { *handles.add(i) = handle };
            }
            items.len() as u32
        })
    }
}

export! {
    /// Read entry `at` of the active branch's restored branch-local path.
    fn rt_branch_restore_pass(at: u32) -> u32 {
        with(|runtime| {
            runtime
                .branch_restore
                .as_ref()
                .and_then(|(_, r)| r.local_path.get(at as usize).copied())
                .unwrap_or(0)
        })
    }
}

export! {
    /// Validate and restore the active branch's deadlines (`expected_depth` entries).
    fn rt_branch_restore_deadlines(expected_depth: u32) -> i32 {
        with(|runtime| {
            let matches = runtime
                .branch_restore
                .as_ref()
                .filter(|(_, r)| r.deadlines.len() == expected_depth as usize)
                .map(|(_, r)| r.deadlines.clone());
            match matches {
                Some(deadlines) => {
                    runtime.deadlines.extend_from_slice(&deadlines);
                    1
                }
                None => {
                    restore_mismatch(runtime);
                    0
                }
            }
        })
    }
}

export! {
    /// Finish restoring the active branch, verifying all values and deadlines were consumed.
    fn rt_branch_restore_done() -> i32 {
        with(|runtime| {
            let restored_dl_len = runtime.deadlines.len();
            let frame_check = runtime.branch_restore.take().and_then(|(prev_dl, r)| {
                let dl_added = restored_dl_len.checked_sub(prev_dl)?;
                Some(r.values.is_empty() && dl_added == r.deadlines.len())
            });
            match frame_check {
                Some(true) => 1,
                _ => {
                    restore_mismatch(runtime);
                    0
                }
            }
        })
    }
}

export! {
    /// Gather one live slot handle for the current branch pair capture.
    fn rt_branch_capture_slot(handle: Handle) {
        with(|runtime| match runtime.handles.get(handle) {
            Some(value) => {
                let value = RValue::clone(value);
                runtime.capture.push(value);
            }
            None => {
                runtime.capture_refused = Some(handle_not_live(handle));
                runtime.capture.push(RValue::Nil);
            }
        });
    }
}

export! {
    /// Gather `count` sequential-each item handles as one vector for the current branch pair.
    fn rt_branch_capture_items(handles: *const Handle, count: u32) {
        // SAFETY: caller's promise.
        let handles = unsafe { slice(handles, count) };
        match values(handles) {
            Ok(items) => with(|runtime| runtime.capture.push(RValue::Vector(items.into()))),
            Err(reason) => with(|runtime| {
                runtime.capture_refused = Some(reason);
                runtime.capture.push(RValue::Nil);
            }),
        }
    }
}

export! {
    /// Finalize a paused branch pair capture for `branch_id` at `pc`, slicing only this
    /// branch's deadlines (`prev_deadline_len..`). In `mode == 1`, saves in `wave_pairs`
    /// only; in `mode == 0`, calls `hook.put_pair` and flushes any `pending_ended_pairs`.
    fn rt_branch_capture_end(
        branch_id: u32,
        pc: u32,
        path_ptr: *const u32,
        path_len: u32,
        local_path_len: u32,
        deadline_depth: u32,
        mode: i32
    ) {
        // SAFETY: the caller's promise.
        let path_slice = unsafe { slice(path_ptr, path_len) };
        let local_start = path_slice.len().saturating_sub(local_path_len as usize);
        let local_path = &path_slice[local_start..];
        let mut to_put: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        with(|runtime| {
            if mode == 1 {
                let frame_idx = runtime
                    .branch_stack
                    .iter()
                    .rposition(|f| f.branch_id == branch_id);
                let prev_dl = frame_idx.map_or(0, |idx| runtime.branch_stack[idx].prev_deadline_len);
                let (raised_ids, raised_groups) = match frame_idx {
                    Some(idx) => {
                        let f = &runtime.branch_stack[idx];
                        (
                            f.raised_ids.iter().map(|id| id.to_string()).collect(),
                            f.open_groups
                                .iter()
                                .map(|g| g.raised_ancestor_deferred)
                                .collect(),
                        )
                    }
                    None => (Vec::new(), Vec::new()),
                };
                capture_wave_pair_common(
                    runtime,
                    branch_id,
                    path_slice,
                    local_path_len,
                    pc,
                    deadline_depth,
                    (prev_dl, raised_ids, raised_groups),
                );
                return;
            }
            let values = std::mem::take(&mut runtime.capture);
            let mut refused = runtime.capture_refused.take();
            let frame_idx = runtime
                .branch_stack
                .iter()
                .rposition(|f| f.branch_id == branch_id);
            let prev_dl = frame_idx.map_or(0, |idx| runtime.branch_stack[idx].prev_deadline_len);
            let branch_deadlines = &runtime.deadlines[prev_dl.min(runtime.deadlines.len())..];
            if refused.is_none() && branch_deadlines.len() != deadline_depth as usize {
                #[cfg(target_arch = "wasm32")]
                {
                    refused = Some("deadline count mismatch".to_string());
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    refused = Some(format!(
                        "{} deadlines where the program has {deadline_depth}",
                        branch_deadlines.len()
                    ));
                }
            }
            let (ancestors, raised_ids, raised_groups, bp_key, pending_ended) = match frame_idx {
                Some(idx) => {
                    let f = &mut runtime.branch_stack[idx];
                    let pending = std::mem::take(&mut f.pending_ended_pairs);
                    let rg: Vec<bool> = f
                        .open_groups
                        .iter()
                        .map(|g| g.raised_ancestor_deferred)
                        .collect();
                    (
                        f.ancestor_ids.clone(),
                        f.raised_ids.clone(),
                        rg,
                        f.bp_key.clone(),
                        pending,
                    )
                }
                None => (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()),
            };
            let encoded = match refused {
                Some(why) => Err(why),
                None => encode_with_vec_ancestors(&values, &ancestors),
            };
            match encoded {
                Ok(encoded_values) => {
                    let mut out = String::with_capacity(256);
                    push_pair_header(&mut out, runtime.build.as_deref(), branch_id, pc, local_path);
                    out.push_str(",\"deadlines\":");
                    push_i64_array(&mut out, branch_deadlines);
                    out.push_str(",\"values\":");
                    out.push_str(&serde_json::to_string(&encoded_values).unwrap_or_default());
                    push_raised_field(&mut out, &raised_ids);
                    if raised_groups.iter().any(|&b| b) {
                        out.push_str(",\"raisedGroups\":[");
                        for (i, &b) in raised_groups.iter().enumerate() {
                            if i > 0 {
                                out.push(',');
                            }
                            out.push_str(if b { "true" } else { "false" });
                        }
                        out.push(']');
                    }
                    out.push('}');
                    let bytes = out.into_bytes();
                    if branch_id == 0 {
                        let snap = bytes.clone();
                        let at = Box::new([snap.as_ptr() as u32, snap.len() as u32]);
                        runtime.snapshot = Some((snap, at));
                    }
                    if !bp_key.is_empty() {
                        to_put.push((bp_key, bytes));
                    }
                    to_put.extend(pending_ended);
                }
                Err(why) => {
                    if branch_id == 0 {
                        let mut out = String::with_capacity(128);
                        push_pair_header(
                            &mut out,
                            runtime.build.as_deref(),
                            branch_id,
                            pc,
                            local_path,
                        );
                        out.push_str(",\"refused\":");
                        push_json_str(&mut out, &why);
                        out.push('}');
                        let bytes = out.into_bytes();
                        let at = Box::new([bytes.as_ptr() as u32, bytes.len() as u32]);
                        runtime.snapshot = Some((bytes, at));
                    }
                }
            }
        });
        if !to_put.is_empty() {
            plug::with_hook(|hook| {
                if let Some(hook) = hook {
                    for (key, pair) in to_put {
                        hook.put_pair(&key, &pair);
                    }
                }
            });
        }
    }
}

export! {
    /// Complete a branch normally (or with a deferred error for `future` children).
    /// In `mode == 1`, records `Ended` in `wave_pairs`; in `mode == 0`, buffers `Ended` on the
    /// parent's `pending_ended_pairs` so non-suspending parallel runs write zero child pairs.
    fn rt_branch_end(
        branch_id: u32,
        path_ptr: *const u32,
        path_len: u32,
        val_handle: Handle,
        mode: i32
    ) {
        // SAFETY: caller's promise.
        let path_slice = unsafe { slice(path_ptr, path_len) };
        with(|runtime| {
            let Some(frame) = runtime.branch_stack.pop() else {
                if branch_id == 0 && mode == 0 {
                    clear_root_durable_state(runtime);
                }
                return;
            };
            runtime.deadlines.truncate(frame.prev_deadline_len);
            if mode == 1 {
                if branch_id > 0 {
                    if let Some(val) = runtime.handles.get(val_handle).cloned() {
                        let key = (branch_id, path_slice.to_vec());
                        let ep = runtime.current_fork_epoch;
                        let ended = WavePair::Ended {
                            value: val,
                            raised_ids: frame
                                .raised_ids
                                .iter()
                                .map(|id| id.to_string())
                                .collect(),
                        };
                        let entry = runtime
                            .wave_pairs
                            .entry(key)
                            .or_insert_with(|| (ep, WaveSlot::default()));
                        entry.0 = ep;
                        entry.1.pair = Some(ended);
                    }
                    propagate_raised_to_parent(&mut runtime.branch_stack, frame.raised_ids);
                }
                return;
            }
            if branch_id > 0 {
                let bp_key = if !frame.bp_key.is_empty() {
                    frame.bp_key
                } else {
                    branch_pair_key(branch_id, path_slice).unwrap_or_default()
                };
                if !bp_key.is_empty()
                    && let Some(val) = runtime.handles.get(val_handle).cloned()
                    && let Ok(encoded_val) =
                        encode_with_vec_ancestors(&[val], &frame.ancestor_ids)
                {
                    let mut out = String::with_capacity(128);
                    out.push_str("{\"build\":");
                    push_opt_json_str(&mut out, runtime.build.as_deref());
                    out.push_str(",\"ended\":");
                    out.push_str(&serde_json::to_string(&encoded_val).unwrap_or_default());
                    push_raised_field(&mut out, &frame.raised_ids);
                    out.push('}');
                    let bytes = out.into_bytes();
                    if let Some(parent) = runtime.branch_stack.last_mut() {
                        parent.pending_ended_pairs.push((bp_key, bytes));
                    }
                }
                propagate_raised_to_parent(&mut runtime.branch_stack, frame.raised_ids);
            }
            if branch_id == 0 {
                clear_root_durable_state(runtime);
            }
        });
    }
}

export! {
    /// Leave the active branch on suspension or uncaught error unwind, restoring deadlines.
    fn rt_branch_leave(mode: i32) {
        with(|runtime| {
            runtime.branch_restore = None;
            let Some(frame) = runtime.branch_stack.pop() else {
                return;
            };
            runtime.deadlines.truncate(frame.prev_deadline_len);
            if mode == 0 && matches!(runtime.raised, Some(Raised::Error(_))) {
                propagate_raised_to_parent(&mut runtime.branch_stack, frame.raised_ids);
            }
            if frame.branch_id == 0 && mode == 0 {
                clear_root_durable_state(runtime);
            }
        });
    }
}

export! {
    /// Whether the runtime should emit a periodic branch-pair checkpoint (`1` iff in ordered
    /// execution and [`Hook::checkpoint`] returns `true`).
    fn rt_checkpoint() -> i32 {
        if with(|runtime| !runtime.ahead.is_empty()) {
            return 0;
        }
        i32::from(plug::with_hook(|hook| hook.is_some_and(Hook::checkpoint)))
    }
}

export! {
    /// Clear wave-ahead state and any un-flushed ended child pairs for the current fork scope
    /// when a parallel or overlapping mapping form completes, suspends, or unwinds on error.
    fn rt_ahead_clear(mode: i32, suspend: i32) {
        with(|runtime| clear_fork_scope(runtime, mode, suspend, true));
    }
}

export! {
    /// Allocate a manual handle buffer of `byte_len` bytes, separate from scope-owned
    /// `buffers` so [`rt_buffer_free`] owns its lifetime.
    fn rt_buffer_alloc(byte_len: u32) -> *mut u32 {
        // SAFETY: delegates to `rt_alloc`.
        unsafe { rt_alloc(byte_len).cast::<u32>() }
    }
}

export! {
    /// Release `handles_written` handles at `ptr[0..handles_written]` and free the buffer of
    /// `byte_len` bytes from [`rt_buffer_alloc`].
    fn rt_buffer_free(ptr: *mut u32, byte_len: u32, handles_written: u32) {
        if !ptr.is_null() && handles_written > 0 {
            // SAFETY: caller guarantees `ptr` is readable for `handles_written` handles.
            let handles = unsafe { slice(ptr.cast_const(), handles_written) };
            with(|runtime| {
                for &h in handles {
                    runtime.handles.release(h);
                }
            });
        }
        // SAFETY: `ptr` came from `rt_buffer_alloc(byte_len)`.
        unsafe { rt_free(ptr.cast::<u8>(), byte_len) };
    }
}

export! {
    /// Memory for `len` bytes that the innermost handle scope owns: it is given back when
    /// that scope is left, or unwound by a failure. Null when `len` is 0.
    fn rt_scope_alloc(len: u32) -> *mut u8 {
        // SAFETY: no pointer is read.
        let ptr = unsafe { rt_alloc(len) };
        if !ptr.is_null() {
            with(|runtime| {
                let depth = runtime.handles.depth();
                runtime.buffers.push((depth, ptr as usize, len));
            });
        }
        ptr
    }
}

export! {
    /// How many handle scopes are open, for [`rt_scope_unwind`].
    fn rt_scope_depth() -> u32 {
        with(|runtime| runtime.handles.depth() as u32)
    }
}

export! {
    /// Close the scopes opened since [`rt_scope_depth`] gave `depth`, releasing what they
    /// hold: a failure passed them by.
    fn rt_scope_unwind(depth: u32) {
        with(|runtime| {
            runtime.handles.unwind(depth as usize);
            runtime.free_buffers(depth as usize);
            runtime.held.retain(|(owner, _)| *owner <= depth as usize);
        });
    }
}

export! {
    /// Before a group's body: ask the plug. Gives 0 to run the body, and 1 to skip it and
    /// take its recorded outcome from [`rt_group_skipped`]. With no plug it gives 0.
    fn rt_group_enter(group: u32, path: *const u32, path_len: u32) -> i32 {
        // SAFETY: the caller's promise.
        let path_slice = unsafe { slice(path, path_len) };
        let (ahead, kept) = match with(|runtime| {
            if matches!(runtime.raised, Some(Raised::Aborted(_))) {
                return None;
            }
            let ahead = !runtime.ahead.is_empty();
            let kept = if !runtime.entered.is_empty() {
                let key = (group, path_slice.to_vec());
                match ahead {
                    true => runtime.entered.get(&key).map(|(_, e)| e.clone()),
                    false => runtime.entered.remove(&key).map(|(_, e)| e),
                }
            } else {
                None
            };
            Some((ahead, kept))
        }) {
            Some(state) => state,
            None => return 1,
        };
        let entered = kept.unwrap_or_else(|| {
            let entered = plug::with_hook(|hook| match hook {
                Some(hook) => hook.group_enter(Place {
                    id: group,
                    path: path_slice,
                }),
                None => GroupEnter::Run,
            });
            if ahead {
                let key = (group, path_slice.to_vec());
                with(|runtime| {
                    let ep = runtime.current_fork_epoch;
                    runtime.entered.insert(key, (ep, entered.clone()));
                });
            }
            entered
        });
        let skipped = match entered {
            GroupEnter::Run => {
                with(|runtime| {
                    if let Some(frame) = runtime.branch_stack.last_mut() {
                        frame.open_groups.push(GroupFrame {
                            group,
                            created_in_group: Vec::new(),
                            raised_ancestor_deferred: false,
                        });
                    }
                });
                return 0;
            }
            GroupEnter::Skipped => Ok(RValue::Nil),
            GroupEnter::Abort(bytes) => {
                with(|runtime| {
                    runtime.raised = Some(Raised::Aborted(bytes));
                    runtime.skipped = None;
                });
                return 1;
            }
            GroupEnter::Skip(outcome) => {
                let (what, is_error, bytes) = match outcome {
                    GroupOutcome::Value(bytes) => ("value", false, bytes),
                    GroupOutcome::Error(bytes) => ("error", true, bytes),
                };
                match read_outcome(&bytes) {
                    Ok(val) => {
                        if is_error {
                            Err(val)
                        } else {
                            Ok(val)
                        }
                    }
                    Err(reason) => {
                        #[cfg(target_arch = "wasm32")]
                        let payload = {
                            let _ = (what, reason);
                            record_format_abort("a group's recorded record does not read")
                        };
                        #[cfg(not(target_arch = "wasm32"))]
                        let payload = record_format_abort(&format!(
                            "a group's recorded {what} does not read: {reason}"
                        ));
                        with(|runtime| {
                            if ahead {
                                let ep = runtime.current_fork_epoch;
                                runtime.entered.insert(
                                    (group, path_slice.to_vec()),
                                    (ep, GroupEnter::Abort(payload.clone())),
                                );
                            }
                            runtime.raised = Some(Raised::Aborted(payload));
                            runtime.skipped = None;
                        });
                        return 1;
                    }
                }
            }
        };
        with(|runtime| runtime.skipped = Some(skipped));
        1
    }
}

export! {
    /// The recorded outcome of the group being skipped: its value, or [`NO_HANDLE`] with its
    /// error or abort unwinding.
    fn rt_group_skipped() -> Handle {
        with(|runtime| {
            if matches!(runtime.raised, Some(Raised::Aborted(_))) {
                return NO_HANDLE;
            }
            match runtime.skipped.take() {
                Some(Ok(value)) => runtime.handles.put(value),
                Some(Err(error)) => {
                    runtime.raised = Some(Raised::Error(error));
                    NO_HANDLE
                }
                None => {
                    runtime.error = Some("no group is being skipped".to_string());
                    NO_HANDLE
                }
            }
        })
    }
}

export! {
    /// After a group's body: tell the plug its outcome. `value` is the body's value, or
    /// [`NO_HANDLE`] when the body failed, in which case the error unwinding is the outcome
    /// and goes on unwinding. A body that suspended has no outcome and the plug is not told.
    fn rt_group_exit(group: u32, path: *const u32, path_len: u32, value: Handle) {
        // Ahead of its turn a group has no outcome yet: it ends when its turn comes.
        let outcome = with(|runtime| {
            let popped = runtime
                .branch_stack
                .last_mut()
                .and_then(|f| f.open_groups.pop());
            let raised_ancestor_deferred = popped.is_some_and(|g| {
                debug_assert_eq!(g.group, group);
                g.raised_ancestor_deferred
            });
            if !runtime.ahead.is_empty() {
                return None;
            }
            // An outcome that cannot be stored (one that holds a future's failure not yet read)
            // is not recorded: the group runs again on replay, as one that suspended does,
            // rather than read back a value in place of the failure.
            if value != NO_HANDLE {
                if raised_ancestor_deferred {
                    return None;
                }
                return runtime
                    .handles
                    .get(value)
                    .and_then(|v| value::encode_exact_to_string(v).ok())
                    .map(|text| GroupOutcome::Value(text.into_bytes()));
            }
            // A refusal becomes the error it would be caught as.
            if runtime.raised.is_none()
                && let Some(reason) = runtime.error.take()
            {
                runtime.raised = Some(Raised::Error(refusal_error(&reason)));
            }
            if raised_ancestor_deferred {
                return None;
            }
            match &runtime.raised {
                Some(Raised::Error(error)) => value::encode_exact_to_string(error)
                    .ok()
                    .map(|text| GroupOutcome::Error(text.into_bytes())),
                _ => None,
            }
        });
        if let Some(outcome) = outcome {
            // SAFETY: the caller's promise.
            let path = unsafe { slice(path, path_len) };
            plug::with_hook(|hook| {
                if let Some(hook) = hook {
                    hook.group_exit(Place { id: group, path }, &outcome);
                }
            });
        }
    }
}

export! {
    /// Just after a `fail` the author wrote raised its error: tell the plug, with the error
    /// unwinding. Nothing changes: the error goes on unwinding. The plug is not told of a
    /// `fail` run ahead of its turn (it is told when the turn comes), nor of one whose error
    /// did not come to be (an operator's refusal).
    fn rt_fail_report(fail: u32, path: *const u32, path_len: u32) {
        let error = with(|runtime| {
            if !runtime.ahead.is_empty() {
                return None;
            }
            match &runtime.raised {
                Some(Raised::Error(error)) => value::encode_exact_to_string(error).ok(),
                _ => None,
            }
        });
        if let Some(error) = error {
            // SAFETY: the caller's promise.
            let path = unsafe { slice(path, path_len) };
            plug::with_hook(|hook| {
                if let Some(hook) = hook {
                    hook.fail(Place { id: fail, path }, error.as_bytes());
                }
            });
        }
    }
}

// ============================================================================
// JSON and the exact encoding
// ============================================================================

export! {
    /// JSON text arriving from outside, as a value: the boundary rule.
    fn rt_json_decode(ptr: *const u8, len: u32) -> Handle {
        // SAFETY: the caller's promise.
        give(unsafe { text(ptr, len) }.and_then(|json| {
            let parsed = serde_json::from_str(json).map_err(|e| format!("invalid JSON: {e}"))?;
            value::decode_owned(parsed).map_err(|e| e.0)
        }))
    }
}

export! {
    /// JSON text the compiler wrote for a literal, as a value: its doubles stay doubles.
    fn rt_json_literal(ptr: *const u8, len: u32) -> Handle {
        // SAFETY: the caller's promise.
        give(unsafe { text(ptr, len) }.and_then(|json| {
            let parsed = serde_json::from_str(json).map_err(|e| format!("invalid JSON: {e}"))?;
            value::decode_literal_owned(parsed).map_err(|e| e.0)
        }))
    }
}

export! {
    /// A value leaving the program, as a string value of its JSON text.
    fn rt_json_encode(handle: Handle) -> Handle {
        with(|runtime| {
            let Some(v) = runtime.handles.get(handle) else {
                runtime.error = Some(handle_not_live(handle));
                return NO_HANDLE;
            };
            match value::encode_to_string(v) {
                Ok(json) => runtime.handles.put(RValue::Str(json.into())),
                Err(e) => {
                    runtime.error = Some(e.0);
                    NO_HANDLE
                }
            }
        })
    }
}

export! {
    /// A value to store, as a string value of its exact encoding: what JSON would change (a
    /// set, a map's key order, a key that is not a string) is kept.
    fn rt_exact_encode(handle: Handle) -> Handle {
        with(|runtime| {
            let Some(v) = runtime.handles.get(handle) else {
                runtime.error = Some(handle_not_live(handle));
                return NO_HANDLE;
            };
            match value::encode_exact_to_string(v) {
                Ok(encoded) => runtime.handles.put(RValue::Str(encoded.into())),
                Err(error) => {
                    runtime.error = Some(error.0);
                    NO_HANDLE
                }
            }
        })
    }
}

export! {
    /// A stored value read back from its exact encoding.
    fn rt_exact_decode(ptr: *const u8, len: u32) -> Handle {
        // SAFETY: the caller's promise.
        give(unsafe { text(ptr, len) }.and_then(|stored| {
            let parsed = serde_json::from_str(stored).map_err(|e| format!("invalid store: {e}"))?;
            value::decode_exact_owned(parsed).map_err(|e| e.0)
        }))
    }
}

// ============================================================================
// Operators
// ============================================================================

#[inline(always)]
fn fast_bin_long(
    args: &[Handle],
    i_op: impl FnOnce(i64, i64) -> Option<i64>,
    fallback: impl FnOnce(Vec<RValue>) -> ops::Res,
) -> Handle {
    if args.len() == 2 {
        let fast = with(|runtime| {
            if let (Some(RValue::Long(a)), Some(RValue::Long(b))) =
                (runtime.handles.get(args[0]), runtime.handles.get(args[1]))
                && let Some(res) = i_op(*a, *b)
            {
                return Some(runtime.handles.put(RValue::Long(res)));
            }
            None
        });
        if let Some(h) = fast {
            return h;
        }
    }
    apply(fallback, args)
}

#[inline(always)]
fn fast_unary_long(
    args: &[Handle],
    i_op: impl FnOnce(i64) -> Option<i64>,
    fallback: impl FnOnce(Vec<RValue>) -> ops::Res,
) -> Handle {
    if args.len() == 1 {
        let fast = with(|runtime| {
            if let Some(RValue::Long(n)) = runtime.handles.get(args[0])
                && let Some(res) = i_op(*n)
            {
                return Some(runtime.handles.put(RValue::Long(res)));
            }
            None
        });
        if let Some(h) = fast {
            return h;
        }
    }
    apply(fallback, args)
}

#[inline(always)]
fn fast_cmp_long(
    args: &[Handle],
    cmp: impl FnOnce(i64, i64) -> bool,
    fallback: impl FnOnce(Vec<RValue>) -> ops::Res,
) -> Handle {
    if args.len() == 2 {
        let fast = with(|runtime| {
            if let (Some(RValue::Long(a)), Some(RValue::Long(b))) =
                (runtime.handles.get(args[0]), runtime.handles.get(args[1]))
            {
                return Some(if cmp(*a, *b) { TRUE } else { FALSE });
            }
            None
        });
        if let Some(h) = fast {
            return h;
        }
    }
    apply(fallback, args)
}

#[inline(always)]
fn fast_eq(
    args: &[Handle],
    negate: bool,
    fallback: impl FnOnce(Vec<RValue>) -> ops::Res,
) -> Handle {
    if args.len() == 2 {
        let fast = with(|runtime| {
            if let (Some(a), Some(b)) = (runtime.handles.get(args[0]), runtime.handles.get(args[1]))
            {
                let eq = value::equiv(a, b);
                return Some(if eq ^ negate { TRUE } else { FALSE });
            }
            None
        });
        if let Some(h) = fast {
            return h;
        }
    }
    apply(fallback, args)
}

#[inline(never)]
fn raise_deferred(runtime: &mut Runtime, deferred: &Rc<Deferred>) {
    let ahead =
        !runtime.ahead.is_empty() || runtime.branch_stack.last().is_some_and(|f| f.mode != 0);
    let is_ancestor = deferred.id_rc().is_some_and(|id| {
        runtime
            .branch_stack
            .last()
            .is_some_and(|f| has_id_rc(&f.ancestor_ids, id))
    });
    let err = if ahead && is_ancestor {
        deferred.error().clone()
    } else {
        deferred.raise()
    };
    if !ahead && let Some(id) = deferred.id_rc() {
        if is_ancestor && let Some(frame) = runtime.branch_stack.last_mut() {
            push_unique_rc(&mut frame.raised_ids, Rc::clone(id));
        }
        mark_group_frames_raised(&mut runtime.branch_stack, id);
    }
    runtime.raised = Some(Raised::Error(err));
}

macro_rules! export_operator {
    (add, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_add"))]
        pub unsafe extern "C" fn add(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            fast_bin_long(unsafe { slice(args, len) }, i64::checked_add, ops::add)
        }
    };
    (sub, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_sub"))]
        pub unsafe extern "C" fn sub(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            fast_bin_long(unsafe { slice(args, len) }, i64::checked_sub, ops::sub)
        }
    };
    (mul, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_mul"))]
        pub unsafe extern "C" fn mul(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            fast_bin_long(unsafe { slice(args, len) }, i64::checked_mul, ops::mul)
        }
    };
    (inc, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_inc"))]
        pub unsafe extern "C" fn inc(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            fast_unary_long(unsafe { slice(args, len) }, |n| n.checked_add(1), ops::inc)
        }
    };
    (dec, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_dec"))]
        pub unsafe extern "C" fn dec(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            fast_unary_long(unsafe { slice(args, len) }, |n| n.checked_sub(1), ops::dec)
        }
    };
    (lt, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_lt"))]
        pub unsafe extern "C" fn lt(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            fast_cmp_long(unsafe { slice(args, len) }, |a, b| a < b, ops::lt)
        }
    };
    (lte, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_lte"))]
        pub unsafe extern "C" fn lte(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            fast_cmp_long(unsafe { slice(args, len) }, |a, b| a <= b, ops::lte)
        }
    };
    (gt, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_gt"))]
        pub unsafe extern "C" fn gt(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            fast_cmp_long(unsafe { slice(args, len) }, |a, b| a > b, ops::gt)
        }
    };
    (gte, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_gte"))]
        pub unsafe extern "C" fn gte(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            fast_cmp_long(unsafe { slice(args, len) }, |a, b| a >= b, ops::gte)
        }
    };
    (eq, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_eq"))]
        pub unsafe extern "C" fn eq(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            fast_eq(unsafe { slice(args, len) }, false, ops::eq)
        }
    };
    (ne, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_ne"))]
        pub unsafe extern "C" fn ne(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            fast_eq(unsafe { slice(args, len) }, true, ops::ne)
        }
    };
    (count, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_count"))]
        pub unsafe extern "C" fn count(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            let handles = unsafe { slice(args, len) };
            if handles.len() == 1 {
                let fast = with(|runtime| {
                    let n = match runtime.handles.get(handles[0])? {
                        RValue::Nil => 0,
                        RValue::Str(s) => {
                            if s.is_ascii() {
                                s.len() as i64
                            } else {
                                s.encode_utf16().count() as i64
                            }
                        }
                        RValue::Vector(v) => v.len() as i64,
                        RValue::Set(s) => s.len() as i64,
                        RValue::Map(m) => m.len() as i64,
                        _ => return None,
                    };
                    Some(runtime.handles.put(RValue::Long(n)))
                });
                if let Some(h) = fast {
                    return h;
                }
            }
            apply(ops::count, handles)
        }
    };
    (nth, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_nth"))]
        pub unsafe extern "C" fn nth(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            let handles = unsafe { slice(args, len) };
            if handles.len() == 2 || handles.len() == 3 {
                let fast = with(|runtime| {
                    if handles.len() == 3 && runtime.handles.get(handles[2]).is_none() {
                        return None;
                    }
                    match (runtime.handles.get(handles[0]), runtime.handles.get(handles[1])) {
                        (Some(RValue::Vector(v)), Some(RValue::Long(i))) => {
                            if *i >= 0
                                && let Some(item) = v.get(*i as usize).cloned()
                            {
                                return Some(runtime.handles.put(item));
                            }
                            if handles.len() == 3 {
                                let default = runtime.handles.get(handles[2])?.clone();
                                return Some(runtime.handles.put(default));
                            }
                            None
                        }
                        (Some(RValue::Nil), Some(_)) => {
                            if handles.len() == 3 {
                                let default = runtime.handles.get(handles[2])?.clone();
                                Some(runtime.handles.put(default))
                            } else {
                                Some(NIL)
                            }
                        }
                        _ => None,
                    }
                });
                if let Some(h) = fast {
                    return h;
                }
            }
            apply(ops::nth, handles)
        }
    };
    (conj, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_conj"))]
        pub unsafe extern "C" fn conj(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            let handles = unsafe { slice(args, len) };
            if handles.len() == 2 {
                let fast = with(|runtime| {
                    let x = runtime.handles.get(handles[1])?;
                    match runtime.handles.get(handles[0])? {
                        RValue::Vector(v) => {
                            let mut v = v.clone();
                            v.push(x.clone());
                            Some(runtime.handles.put(RValue::Vector(v)))
                        }
                        RValue::Nil => {
                            let x = x.clone();
                            Some(runtime.handles.put(RValue::Vector(vec![x].into())))
                        }
                        RValue::Set(s) => {
                            let mut s = s.clone();
                            s.conj(x.clone());
                            Some(runtime.handles.put(RValue::Set(s)))
                        }
                        _ => None,
                    }
                });
                if let Some(h) = fast {
                    return h;
                }
            }
            apply(ops::conj, handles)
        }
    };
    (get, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_get"))]
        pub unsafe extern "C" fn get(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            let handles = unsafe { slice(args, len) };
            if handles.len() == 2 || handles.len() == 3 {
                let fast = with(|runtime| {
                    if handles.len() == 3 && runtime.handles.get(handles[2]).is_none() {
                        return None;
                    }
                    let coll = runtime.handles.get(handles[0])?;
                    let key = runtime.handles.get(handles[1])?;
                    match ops::lookup(coll, key) {
                        Ok(Some(v)) => Some(runtime.handles.put(v)),
                        Ok(None) => {
                            if handles.len() == 3 {
                                let default = runtime.handles.get(handles[2])?.clone();
                                Some(runtime.handles.put(default))
                            } else {
                                Some(NIL)
                            }
                        }
                        Err(_) => None,
                    }
                });
                if let Some(h) = fast {
                    return h;
                }
            }
            apply(ops::get, handles)
        }
    };
    (assoc, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_assoc"))]
        pub unsafe extern "C" fn assoc(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            let handles = unsafe { slice(args, len) };
            if handles.len() == 3 {
                let fast = with(|runtime| {
                    let k = runtime.handles.get(handles[1])?;
                    let v = runtime.handles.get(handles[2])?;
                    match runtime.handles.get(handles[0])? {
                        RValue::Map(m) => {
                            let mut m = m.clone();
                            m.assoc(k.clone(), v.clone());
                            Some(runtime.handles.put(RValue::Map(m)))
                        }
                        RValue::Nil => {
                            let mut m = RMap::new();
                            m.assoc(k.clone(), v.clone());
                            Some(runtime.handles.put(RValue::Map(m)))
                        }
                        _ => None,
                    }
                });
                if let Some(h) = fast {
                    return h;
                }
            }
            apply(ops::assoc, handles)
        }
    };
    (first, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_first"))]
        pub unsafe extern "C" fn first(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            let handles = unsafe { slice(args, len) };
            if handles.len() == 1 {
                let fast = with(|runtime| match runtime.handles.get(handles[0])? {
                    RValue::Vector(v) => {
                        Some(runtime.handles.put(v.get(0).cloned().unwrap_or(RValue::Nil)))
                    }
                    RValue::Nil => Some(NIL),
                    _ => None,
                });
                if let Some(h) = fast {
                    return h;
                }
            }
            apply(ops::first, handles)
        }
    };
    (second, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_second"))]
        pub unsafe extern "C" fn second(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            let handles = unsafe { slice(args, len) };
            if handles.len() == 1 {
                let fast = with(|runtime| match runtime.handles.get(handles[0])? {
                    RValue::Vector(v) => {
                        Some(runtime.handles.put(v.get(1).cloned().unwrap_or(RValue::Nil)))
                    }
                    RValue::Nil => Some(NIL),
                    _ => None,
                });
                if let Some(h) = fast {
                    return h;
                }
            }
            apply(ops::second, handles)
        }
    };
    (deref, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_deref"))]
        pub unsafe extern "C" fn deref(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            let handles = unsafe { slice(args, len) };
            if handles.len() != 1 {
                return give(Err(OpError::Invalid {
                    op: $name,
                    message: format!("expected 1 argument, got {}", handles.len()),
                }
                .to_string()));
            }
            let h = handles[0];
            with(|runtime| match runtime.handles.get(h).cloned() {
                Some(RValue::DeferredError(deferred)) => {
                    raise_deferred(runtime, &deferred);
                    NO_HANDLE
                }
                Some(v) => runtime.handles.put(v),
                None => {
                    runtime.error = Some(handle_not_live(h));
                    NO_HANDLE
                }
            })
        }
    };
    (raise_unread, $name:literal) => {
        #[doc = concat!("`", $name, "`: a future's failure that no `@` raised is raised here.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_raise_unread"))]
        pub unsafe extern "C" fn raise_unread(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            let handles = unsafe { slice(args, len) };
            if handles.len() != 1 {
                return give(Err(OpError::Invalid {
                    op: $name,
                    message: format!("expected 1 argument, got {}", handles.len()),
                }
                .to_string()));
            }
            let h = handles[0];
            with(|runtime| match runtime.handles.get(h).cloned() {
                Some(RValue::DeferredError(deferred)) if !deferred.was_raised() => {
                    raise_deferred(runtime, &deferred);
                    NO_HANDLE
                }
                Some(_) => NIL,
                None => {
                    runtime.error = Some(handle_not_live(h));
                    NO_HANDLE
                }
            })
        }
    };
    (fail, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(target_arch = "wasm32", unsafe(export_name = "rt_op_fail"))]
        pub unsafe extern "C" fn fail(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            let handles = unsafe { slice(args, len) };
            if handles.is_empty() {
                with(|runtime| runtime.raised = Some(Raised::Error(RValue::Nil)));
                return NO_HANDLE;
            }
            if handles.len() == 1 {
                return with(|runtime| match runtime.handles.get(handles[0]).cloned() {
                    Some(error) => {
                        runtime.raised = Some(Raised::Error(error));
                        NO_HANDLE
                    }
                    None => {
                        runtime.error = Some(handle_not_live(handles[0]));
                        NO_HANDLE
                    }
                });
            }
            match values(handles) {
                Ok(mut vals) => {
                    let error = vals.swap_remove(0);
                    with(|runtime| runtime.raised = Some(Raised::Error(error)));
                    NO_HANDLE
                }
                Err(reason) => give(Err(reason)),
            }
        }
    };
    (time_parse, $name:literal) => {
        export_operator!(@time time_parse, $name);
    };
    (time_format_iso, $name:literal) => {
        export_operator!(@time time_format_iso, $name);
    };
    (time_format, $name:literal) => {
        export_operator!(@time time_format, $name);
    };
    (time_plus, $name:literal) => {
        export_operator!(@time time_plus, $name);
    };
    (time_between, $name:literal) => {
        export_operator!(@time time_between, $name);
    };
    (time_round, $name:literal) => {
        export_operator!(@time time_round, $name);
    };
    (time_field, $name:literal) => {
        export_operator!(@time time_field, $name);
    };
    (@time $function:ident, $name:literal) => {
        #[cfg(feature = "time")]
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(
            target_arch = "wasm32",
            unsafe(export_name = concat!("rt_op_", stringify!($function)))
        )]
        pub unsafe extern "C" fn $function(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            apply(ops::$function, unsafe { slice(args, len) })
        }
    };
    ($function:ident, $name:literal) => {
        #[doc = concat!("`", $name, "`.")]
        #[cfg_attr(
                            target_arch = "wasm32",
                            unsafe(export_name = concat!("rt_op_", stringify!($function)))
                        )]
        pub unsafe extern "C" fn $function(args: *const Handle, len: u32) -> Handle {
            // SAFETY: the caller's promise, as the module states it.
            apply(ops::$function, unsafe { slice(args, len) })
        }
    };
}

macro_rules! export_operators {
    ($($variant:ident $name:literal => $function:ident,)*) => {
        /// One export for each operator, `rt_op_` and the operator's function name, taking
        /// the handles of its `len` arguments at `args`.
        pub mod op {
            use super::*;

            $(
                export_operator!($function, $name);
            )*
        }

        /// The name of every operator export, in the operators' order.
        pub const OPERATOR_EXPORTS: &[&str] = &[$(concat!("rt_op_", stringify!($function)),)*];
    };
}

for_each_operator!(export_operators);

/// The name of every export that is not an operator.
pub const RUNTIME_EXPORTS: &[&str] = &[
    "rt_alloc",
    "rt_free",
    "rt_scope_enter",
    "rt_scope_leave",
    "rt_scope_leave_replace",
    "rt_release",
    "rt_error",
    "rt_bool",
    "rt_long",
    "rt_double",
    "rt_str",
    "rt_big",
    "rt_vector",
    "rt_set",
    "rt_map",
    "rt_truthy",
    "rt_str_ptr",
    "rt_str_len",
    "rt_seq_items",
    "rt_len",
    "rt_item",
    "rt_tail",
    "rt_positional",
    "rt_field",
    "rt_get_key",
    "rt_dup",
    "rt_refuse",
    "rt_concat_items",
    "rt_group",
    "rt_sort_by",
    "rt_lookup",
    "rt_tables",
    "rt_effect_begin",
    "rt_effect_args_ptr",
    "rt_effect_args_len",
    "rt_effect_settle",
    "rt_effect_end",
    "rt_effect_expiry",
    "rt_deadline_enter",
    "rt_deadline_leave",
    "rt_effect_started",
    "rt_effect_deferred",
    "rt_ahead_begin",
    "rt_ahead_stopped",
    "rt_ahead_end",
    "rt_tickets_ptr",
    "rt_ticket_next",
    "rt_ticket_settle",
    "rt_catch",
    "rt_wave_defer_error",
    "rt_defer_error",
    "rt_failure_status",
    "rt_failure_text",
    "rt_suspension_hold",
    "rt_suspension_release",
    "rt_suspending",
    "rt_build",
    "rt_snapshot_taken",
    "rt_branch_enter",
    "rt_branch_ended_value",
    "rt_branch_restore_slot",
    "rt_branch_restore_items",
    "rt_branch_restore_pass",
    "rt_branch_restore_deadlines",
    "rt_branch_restore_done",
    "rt_branch_capture_slot",
    "rt_branch_capture_items",
    "rt_branch_capture_end",
    "rt_branch_end",
    "rt_branch_leave",
    "rt_wave_enter",
    "rt_wave_capture_end",
    "rt_wave_end",
    "rt_wave_leave",
    "rt_wave_ahead_clear",
    "rt_ahead_fork_enter",
    "rt_checkpoint",
    "rt_ahead_clear",
    "rt_buffer_alloc",
    "rt_buffer_free",
    "rt_scope_alloc",
    "rt_scope_depth",
    "rt_scope_unwind",
    "rt_group_enter",
    "rt_group_skipped",
    "rt_group_exit",
    "rt_fail_report",
    "rt_json_decode",
    "rt_json_literal",
    "rt_json_encode",
    "rt_exact_encode",
    "rt_exact_decode",
];

#[cfg(test)]
mod tests {
    //! The exports called as compiled code calls them. Each test runs on its own thread, so
    //! each has a runtime of its own.

    use super::*;
    use crate::handles::{FALSE, NIL, TRUE};
    use crate::ops::Op;

    fn str_handle(s: &str) -> Handle {
        unsafe { rt_str(s.as_ptr(), s.len() as u32) }
    }

    /// The text of a string value.
    fn read(handle: Handle) -> String {
        assert_ne!(handle, NO_HANDLE, "refused: {:?}", error());
        let bytes = unsafe { slice(rt_str_ptr(handle), rt_str_len(handle)) };
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    fn json(handle: Handle) -> String {
        assert_ne!(handle, NO_HANDLE, "refused: {:?}", error());
        read(unsafe { rt_json_encode(handle) })
    }

    fn error() -> Option<String> {
        match unsafe { rt_error() } {
            NO_HANDLE => None,
            handle => Some(read(handle)),
        }
    }

    fn call(
        function: unsafe extern "C" fn(*const Handle, u32) -> Handle,
        args: &[Handle],
    ) -> Handle {
        unsafe { function(args.as_ptr(), args.len() as u32) }
    }

    #[test]
    fn an_operator_takes_handles_and_gives_one() {
        let (two, three) = unsafe { (rt_long(2), rt_long(3)) };
        assert_eq!(json(call(op::add, &[two, three])), "5");
        assert_eq!(
            json(call(op::str, &[two, str_handle("x"), three])),
            "\"2x3\""
        );
        assert_eq!(call(op::lt, &[two, three]), TRUE);
        assert_eq!(call(op::not, &[two]), FALSE);
        // No arguments: a null pointer with a length of 0.
        assert_eq!(json(unsafe { op::add(std::ptr::null(), 0) }), "0");
    }

    #[test]
    fn a_refusal_gives_no_handle_and_keeps_the_reason_once() {
        let (one, zero) = unsafe { (rt_long(1), rt_long(0)) };
        assert_eq!(call(op::div, &[one, zero]), NO_HANDLE);
        assert_eq!(error().as_deref(), Some("division by zero"));
        assert_eq!(error(), None);
        assert_eq!(call(op::inc, &[str_handle("a")]), NO_HANDLE);
        assert!(error().unwrap().contains("inc"));
    }

    #[test]
    fn a_handle_that_is_not_live_is_refused() {
        assert_eq!(call(op::inc, &[4242]), NO_HANDLE);
        assert_eq!(error().as_deref(), Some("handle 4242 is not live"));
        assert_eq!(unsafe { rt_truthy(4242) }, 0);
        assert!(error().is_some());
    }

    #[test]
    fn literals_of_every_kind() {
        unsafe {
            assert_eq!(rt_bool(0), FALSE);
            assert_eq!(rt_bool(7), TRUE);
            assert_eq!(json(rt_long(-9)), "-9");
            assert_eq!(json(rt_double(1.5)), "1.5");
        }
        assert_eq!(read(str_handle("héllo")), "héllo");
        let big = "123456789012345678901234567890";
        let handle = unsafe { rt_big(big.as_ptr(), big.len() as u32) };
        assert_eq!(read(call(op::str, &[handle])), big);
        assert_eq!(unsafe { rt_big("12x".as_ptr(), 3) }, NO_HANDLE);
        assert_eq!(error().as_deref(), Some("invalid integer `12x`"));
        assert_eq!(unsafe { rt_str([0xff_u8].as_ptr(), 1) }, NO_HANDLE);
        assert!(error().unwrap().contains("UTF-8"));
    }

    #[test]
    fn collections_are_built_from_handles() {
        let (a, one, two) = (str_handle("a"), unsafe { rt_long(1) }, unsafe {
            rt_long(2)
        });
        assert_eq!(json(call(rt_vector, &[one, two, one])), "[1,2,1]");
        assert_eq!(json(call(rt_set, &[one, two, one])), "[1,2]");
        let entries = [a, one, str_handle("b"), two];
        assert_eq!(
            json(unsafe { rt_map(entries.as_ptr(), 2) }),
            "{\"a\":1,\"b\":2}"
        );
        assert_eq!(json(unsafe { rt_vector(std::ptr::null(), 0) }), "[]");
    }

    #[test]
    fn truthiness_is_an_integer_to_branch_on() {
        unsafe {
            assert_eq!(rt_truthy(NIL), 0);
            assert_eq!(rt_truthy(FALSE), 0);
            assert_eq!(rt_truthy(TRUE), 1);
            assert_eq!(rt_truthy(rt_long(0)), 1);
        }
        assert_eq!(unsafe { rt_truthy(str_handle("")) }, 1);
    }

    #[test]
    fn a_scope_releases_all_but_its_survivors() {
        unsafe {
            let outer = rt_long(1);
            rt_scope_enter();
            let kept = rt_long(2);
            let dropped = rt_long(3);
            assert_eq!(rt_scope_leave([kept].as_ptr(), 1), 1);
            assert_eq!(rt_truthy(dropped), 0);
            assert!(error().is_some());
            assert_eq!(json(kept), "2");
            assert_eq!(json(outer), "1");
            rt_release(kept);
            assert_eq!(rt_truthy(kept), 0);
            assert!(error().is_some());
            // Leaving with nothing entered is refused.
            assert_eq!(rt_scope_leave(std::ptr::null(), 0), 0);
            assert!(error().unwrap().contains("never entered"));
        }
    }

    #[test]
    fn json_arrives_by_the_boundary_rule_and_leaves_as_text() {
        let text = r#"{"b": [1, 2.5, null], "a": "x"}"#;
        let value = unsafe { rt_json_decode(text.as_ptr(), text.len() as u32) };
        assert_eq!(json(value), r#"{"a":"x","b":[1,2.5,null]}"#);
        assert_eq!(unsafe { rt_json_decode("{".as_ptr(), 1) }, NO_HANDLE);
        assert!(error().unwrap().starts_with("invalid JSON"));
        // A literal's whole double stays a double; an input's becomes an integer only if
        // it was written as one.
        let literal = unsafe { rt_json_literal("2.0".as_ptr(), 3) };
        assert_eq!(read(call(op::pr_str, &[literal])), "2.0");
    }

    #[test]
    fn the_exact_encoding_keeps_what_json_would_change() {
        let set = call(rt_set, &[unsafe { rt_long(2) }, unsafe { rt_long(1) }]);
        let stored = read(unsafe { rt_exact_encode(set) });
        let back = unsafe { rt_exact_decode(stored.as_ptr(), stored.len() as u32) };
        assert_eq!(call(op::set_pred, &[back]), TRUE);
        assert_eq!(call(op::eq, &[set, back]), TRUE);
        // Through JSON it would come back a vector.
        let as_json = json(set);
        let through_json = unsafe { rt_json_decode(as_json.as_ptr(), as_json.len() as u32) };
        assert_eq!(call(op::set_pred, &[through_json]), FALSE);
    }

    #[test]
    fn lookup_gives_the_default_only_when_there_is_nothing() {
        let entries = [str_handle("a"), unsafe { rt_long(1) }];
        let map = unsafe { rt_map(entries.as_ptr(), 1) };
        let missing = str_handle("none");
        unsafe {
            assert_eq!(json(rt_lookup(map, str_handle("a"), missing)), "1");
            assert_eq!(rt_lookup(map, str_handle("z"), missing), missing);
            assert_eq!(rt_lookup(NIL, str_handle("z"), NIL), NIL);
            // A number key on a string is refused, not missing.
            assert_eq!(rt_lookup(str_handle("abc"), rt_long(0), missing), NO_HANDLE);
        }
        assert!(error().is_some());
    }

    #[test]
    fn seq_items_gives_what_a_collection_form_walks() {
        let entries = [str_handle("a"), unsafe { rt_long(1) }];
        let map = unsafe { rt_map(entries.as_ptr(), 1) };
        unsafe {
            assert_eq!(json(rt_seq_items(map)), "[[\"a\",1]]");
            assert_eq!(json(rt_seq_items(NIL)), "[]");
            assert_eq!(rt_seq_items(rt_long(1)), NO_HANDLE);
        }
        assert!(error().is_some());
    }

    #[test]
    fn memory_from_alloc_carries_text_and_handles_in() {
        unsafe {
            let text = b"written by compiled code";
            let ptr = rt_alloc(text.len() as u32);
            std::ptr::copy_nonoverlapping(text.as_ptr(), ptr, text.len());
            let handle = rt_str(ptr, text.len() as u32);
            rt_free(ptr, text.len() as u32);
            assert_eq!(read(handle), "written by compiled code");

            // Handles are written as 32-bit integers.
            let args = rt_alloc(8).cast::<Handle>();
            args.write(rt_long(20));
            args.add(1).write(rt_long(22));
            assert_eq!(json(op::add(args, 2)), "42");
            rt_free(args.cast(), 8);

            assert!(rt_alloc(0).is_null());
            rt_free(std::ptr::null_mut(), 0);
        }
    }

    #[test]
    fn a_vector_is_walked_without_copying_it() {
        let (one, two) = unsafe { (rt_long(1), rt_long(2)) };
        let vector = call(rt_vector, &[one, two]);
        unsafe {
            let items = rt_seq_items(vector);
            assert_ne!(items, vector);
            assert_eq!(rt_len(items), 2);
            assert_eq!(json(rt_item(items, 1)), "2");
            assert_eq!(rt_item(items, 2), NIL);
            assert_eq!(rt_item(one, 0), NIL);
            assert_eq!(rt_len(one), 0);
            assert_eq!(json(rt_tail(items, 1)), "[2]");
            assert_eq!(rt_tail(items, 2), NIL);
            assert_eq!(rt_tail(NIL, 0), NIL);
        }
    }

    #[test]
    fn a_vector_pattern_binds_a_vector_or_nil_only() {
        let vector = call(rt_vector, &[]);
        unsafe {
            assert_eq!(rt_positional(vector), vector);
            assert_eq!(rt_positional(NIL), NIL);
            assert_eq!(rt_positional(rt_long(1)), NO_HANDLE);
        }
        assert!(error().unwrap().contains("let"));
    }

    #[test]
    fn a_field_is_read_by_its_name_or_is_missing() {
        let entries = [str_handle("a"), NIL];
        let map = unsafe { rt_map(entries.as_ptr(), 1) };
        unsafe {
            // A key that is there with `nil` is found; one that is not there is missing.
            assert_eq!(rt_field(map, "a".as_ptr(), 1, NO_HANDLE), NIL);
            assert_eq!(rt_field(map, "b".as_ptr(), 1, NO_HANDLE), NO_HANDLE);
            assert_eq!(rt_field(map, "b".as_ptr(), 1, TRUE), TRUE);
            assert_eq!(rt_field(rt_long(1), "a".as_ptr(), 1, NIL), NIL);
        }
        assert_eq!(error(), None);
    }

    #[test]
    fn a_duplicate_outlives_the_release_of_the_other_handle() {
        unsafe {
            let first = rt_long(7);
            let second = rt_dup(first);
            assert_ne!(first, second);
            rt_release(first);
            assert_eq!(json(second), "7");
            assert_eq!(rt_dup(NIL), NIL);
            assert_eq!(rt_dup(4242), NO_HANDLE);
        }
        assert!(error().is_some());
    }

    #[test]
    fn a_refusal_can_be_asked_for() {
        assert_eq!(unsafe { rt_refuse("no".as_ptr(), 2) }, NO_HANDLE);
        assert_eq!(error().as_deref(), Some("no"));
    }

    #[test]
    fn collection_forms_finish_in_the_runtime() {
        let (one, two, three) = unsafe { (rt_long(1), rt_long(2), rt_long(3)) };
        let (a, b) = (str_handle("a"), str_handle("b"));
        let chunks = [call(rt_vector, &[one, two]), NIL, call(rt_set, &[three])];
        assert_eq!(json(call(rt_concat_items, &chunks)), "[1,2,3]");
        assert_eq!(call(rt_concat_items, &[one]), NO_HANDLE);
        assert!(error().unwrap().contains("mapcat"));

        let pairs = [b, one, a, two, b, three];
        unsafe {
            assert_eq!(json(rt_group(pairs.as_ptr(), 3)), r#"{"a":[2],"b":[1,3]}"#);
            assert_eq!(json(rt_sort_by(pairs.as_ptr(), 3)), "[2,1,3]");
            let mixed = [a, one, one, two];
            assert_eq!(rt_sort_by(mixed.as_ptr(), 2), NO_HANDLE);
        }
        assert!(error().is_some());
    }

    // ------------------------------------------------------------------------
    // Effects, groups and failures
    // ------------------------------------------------------------------------

    use crate::hook::Hook;
    use std::collections::HashMap;
    use std::rc::Rc;

    /// A plug that records outcomes under site and path, and what it was called with.
    #[derive(Default)]
    struct Recording {
        effects: HashMap<(u32, Vec<u32>), Outcome>,
        groups: HashMap<(u32, Vec<u32>), GroupOutcome>,
        calls: Rc<RefCell<Vec<String>>>,
    }

    impl Hook for Recording {
        fn before_effect(&mut self, site: Place<'_>, _: Option<i64>, arguments: &[u8]) -> Before {
            let arguments = String::from_utf8_lossy(arguments);
            self.calls
                .borrow_mut()
                .push(format!("before {} {arguments}", site.id));
            match self.effects.get(&(site.id, site.path.to_vec())) {
                Some(outcome) => Before::Use(outcome.clone()),
                None => Before::Run,
            }
        }

        fn after_effect(&mut self, site: Place<'_>, settled: Settled<'_>) -> After {
            self.calls.borrow_mut().push(format!("after {}", site.id));
            match settled {
                Settled::Outcome(outcome) => {
                    self.effects
                        .insert((site.id, site.path.to_vec()), outcome.clone());
                    After::Continue(outcome.clone())
                }
                Settled::NotYet { .. } => After::Suspend,
            }
        }

        fn group_enter(&mut self, group: Place<'_>) -> GroupEnter {
            match self.groups.get(&(group.id, group.path.to_vec())) {
                Some(outcome) => GroupEnter::Skip(outcome.clone()),
                None => GroupEnter::Run,
            }
        }

        fn group_exit(&mut self, group: Place<'_>, outcome: &GroupOutcome) {
            self.groups
                .insert((group.id, group.path.to_vec()), outcome.clone());
        }

        fn fail(&mut self, fail: Place<'_>, error: &[u8]) {
            let error = String::from_utf8_lossy(error);
            self.calls
                .borrow_mut()
                .push(format!("fail {} {:?} {error}", fail.id, fail.path));
        }
    }

    fn map_of(key: &str, value: Handle) -> Handle {
        let entries = [str_handle(key), value];
        unsafe { rt_map(entries.as_ptr(), 1) }
    }

    /// One effect call at `site` as compiled code makes it, the import answering `status`
    /// with `bytes`. Gives the handle "end" gave and whether the import was called.
    fn effect(site: u32, input: Handle, status: i32, bytes: &str) -> (Handle, bool) {
        unsafe {
            let run = rt_effect_begin(site, std::ptr::null(), 0, input, NO_HANDLE);
            if run == 1 {
                let out = rt_alloc(bytes.len() as u32);
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len());
                rt_effect_settle(status, out, bytes.len() as u32);
            }
            (rt_effect_end(), run == 1)
        }
    }

    fn arguments() -> String {
        let bytes = unsafe { slice(rt_effect_args_ptr(), rt_effect_args_len()) };
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[test]
    fn an_effect_with_no_plug_gives_what_its_import_answered() {
        let input = map_of("id", unsafe { rt_long(7) });
        unsafe {
            assert_eq!(
                rt_effect_begin(0, std::ptr::null(), 0, input, map_of("t", TRUE)),
                1
            );
        }
        assert_eq!(arguments(), r#"{"input":{"id":7},"options":{"t":true}}"#);
        unsafe { rt_effect_settle(0, std::ptr::null_mut(), 0) };
        // No bytes are not JSON: the call fails as a refusal would.
        assert_eq!(unsafe { rt_effect_end() }, NO_HANDLE);
        assert!(json(unsafe { rt_catch() }).contains(r#""category":"unknown""#));

        let (value, called) = effect(0, input, 0, r#"{"name":"Ann"}"#);
        assert!(called);
        assert_eq!(json(value), r#"{"name":"Ann"}"#);

        // An error unwinds until it is caught, as the value the import gave.
        let (failed, _) = effect(0, input, 1, r#"{"code":"GONE"}"#);
        assert_eq!(failed, NO_HANDLE);
        assert_eq!(unsafe { rt_failure_status() }, 0);
        assert_eq!(json(unsafe { rt_catch() }), r#"{"code":"GONE"}"#);
        assert_eq!(unsafe { rt_catch() }, NO_HANDLE);
        // An error that is not an object is only a text.
        effect(0, input, 1, "boom");
        assert_eq!(
            json(unsafe { rt_catch() }),
            r#"{"category":"unknown","code":null,"message":"boom","severity":"error"}"#
        );

        // "Not yet" with no plug is an error: nothing could resume the program.
        effect(0, input, 2, r#""timer""#);
        assert!(json(unsafe { rt_catch() }).contains("CANNOT_SUSPEND"));
    }

    #[test]
    fn a_plug_s_recorded_outcome_replaces_the_call() {
        let calls = Rc::new(RefCell::new(Vec::new()));
        plug::install(Box::new(Recording {
            calls: calls.clone(),
            ..Recording::default()
        }));
        let input = map_of("id", unsafe { rt_long(7) });
        let (first, called) = effect(3, input, 0, "1");
        assert!(called);
        assert_eq!(json(first), "1");
        let (again, called) = effect(3, input, 0, "2");
        assert!(!called);
        assert_eq!(json(again), "1");
        assert_eq!(
            *calls.borrow(),
            [
                r#"before 3 {"input":{"id":7}}"#,
                "after 3",
                r#"before 3 {"input":{"id":7}}"#,
                "after 3"
            ]
        );

        // "Not yet" suspends: nothing catches it, and the program ends with what wakes it.
        let (suspended, _) = effect(4, input, 2, r#"{"timer":5}"#);
        assert_eq!(suspended, NO_HANDLE);
        assert_eq!(unsafe { rt_catch() }, NO_HANDLE);
        assert_eq!(unsafe { rt_failure_status() }, 2);
        assert_eq!(read(unsafe { rt_failure_text() }), r#"[{"timer":5}]"#);
        plug::uninstall();
    }

    #[test]
    fn a_required_input_that_is_missing_fails_the_call_before_it_is_made() {
        let written = serde_json::json!({
            "sites": [{"effect": "store/get-order", "group": 0,
                       "required": [{"name": "id", "type": "string"}]}],
            "groups": [{"stepId": "order", "kind": "Agent", "name": null}],
        })
        .to_string();
        assert_eq!(
            unsafe { rt_tables(written.as_ptr(), written.len() as u32) },
            1
        );
        let (failed, called) = effect(0, map_of("id", NIL), 0, "1");
        assert!(!called);
        assert_eq!(failed, NO_HANDLE);
        let caught = json(unsafe { rt_catch() });
        assert!(caught.contains("STEP_REQUIRED_INPUT_NULL"), "{caught}");
        assert!(caught.contains(r#""stepId":"order""#), "{caught}");
        let (value, called) = effect(0, map_of("id", str_handle("o1")), 0, "1");
        assert!(called);
        assert_eq!(json(value), "1");
        assert_eq!(unsafe { rt_tables("{".as_ptr(), 1) }, 0);
        assert!(error().is_some());
    }

    #[test]
    fn a_refusal_is_caught_as_an_error_and_ends_a_program_as_one() {
        let (one, zero) = unsafe { (rt_long(1), rt_long(0)) };
        assert_eq!(call(op::div, &[one, zero]), NO_HANDLE);
        let caught = json(unsafe { rt_catch() });
        assert!(caught.contains(r#""code":null"#), "{caught}");
        assert!(
            caught.contains(r#""message":"division by zero""#),
            "{caught}"
        );
        assert_eq!(error(), None);

        assert_eq!(call(op::div, &[one, zero]), NO_HANDLE);
        assert_eq!(unsafe { rt_failure_status() }, 0);
        assert!(read(unsafe { rt_failure_text() }).contains("division by zero"));
    }

    #[test]
    fn a_parallel_form_holds_each_suspension_until_all_its_bodies_ran() {
        plug::install(Box::new(Recording::default()));
        unsafe {
            effect(1, NIL, 2, r#"{"timer":1}"#);
            assert_eq!(rt_suspension_hold(), 1);
            // Nothing is unwinding now: the next body runs.
            let (value, _) = effect(2, NIL, 0, "7");
            assert_eq!(json(value), "7");
            effect(3, NIL, 2, r#""signal""#);
            assert_eq!(rt_suspension_hold(), 1);
            // An error is not held.
            effect(4, NIL, 1, r#"{"code":"GONE"}"#);
            assert_eq!(rt_suspension_hold(), 0);
            assert_eq!(json(rt_catch()), r#"{"code":"GONE"}"#);
            rt_suspension_release();
            assert_eq!(rt_failure_status(), 2);
            assert_eq!(read(rt_failure_text()), r#"[{"timer":1},"signal"]"#);
        }
        plug::uninstall();
    }

    #[test]
    fn memory_a_scope_owns_is_given_back_with_the_scope() {
        unsafe {
            let depth = rt_scope_depth();
            rt_scope_enter();
            assert!(!rt_scope_alloc(64).is_null());
            rt_scope_enter();
            assert!(!rt_scope_alloc(64).is_null());
            assert!(rt_scope_alloc(0).is_null());
            assert_eq!(with(|runtime| runtime.buffers.len()), 2);
            assert_eq!(rt_scope_leave(std::ptr::null(), 0), 1);
            assert_eq!(with(|runtime| runtime.buffers.len()), 1);
            rt_scope_enter();
            rt_scope_alloc(8);
            rt_scope_unwind(depth);
            assert_eq!(with(|runtime| runtime.buffers.len()), 0);
        }
    }

    #[test]
    fn a_deadline_s_expiry_is_carried_to_the_calls_inside_it() {
        unsafe {
            assert_eq!(rt_effect_expiry(), -1);
            assert_eq!(rt_deadline_enter(rt_long(1_000), rt_long(500)), 1);
            assert_eq!(rt_effect_expiry(), 1_500);
            // An inner deadline does not outlast the one around it.
            assert_eq!(rt_deadline_enter(rt_long(1_100), rt_long(5_000)), 1);
            assert_eq!(rt_effect_expiry(), 1_500);
            rt_deadline_leave();
            assert_eq!(rt_deadline_enter(rt_long(1_100), rt_long(100)), 1);
            assert_eq!(rt_effect_expiry(), 1_200);
            rt_deadline_leave();
            rt_deadline_leave();
            assert_eq!(rt_effect_expiry(), -1);
            assert_eq!(rt_deadline_enter(rt_long(1), str_handle("soon")), 0);
            // Whole doubles and bigints are accepted via `value::whole_i64`; `<= 0` is refused.
            let dbl_now = give(Ok(RValue::Double(1_000.0)));
            let dbl_len = give(Ok(RValue::Double(250.0)));
            assert_eq!(rt_deadline_enter(dbl_now, dbl_len), 1);
            assert_eq!(rt_effect_expiry(), 1_250);
            rt_deadline_leave();
            assert_eq!(rt_deadline_enter(rt_long(1_000), rt_long(0)), 0);
            assert_eq!(rt_deadline_enter(rt_long(1_000), rt_long(-5)), 0);
        }
        assert!(error().unwrap().contains("deadline"));
    }

    #[test]
    fn a_failure_closes_the_scopes_it_passes() {
        unsafe {
            let depth = rt_scope_depth();
            rt_scope_enter();
            rt_scope_enter();
            let inner = rt_long(5);
            rt_scope_unwind(depth);
            assert_eq!(rt_scope_depth(), depth);
            assert_eq!(rt_truthy(inner), 0);
        }
        assert!(error().is_some());
    }

    #[test]
    fn a_plug_is_told_of_a_fail_in_its_turn_and_the_error_goes_on() {
        // With no plug a fail is reported to nobody.
        unsafe {
            assert_eq!(call(op::fail, &[str_handle("first")]), NO_HANDLE);
            rt_fail_report(0, std::ptr::null(), 0);
        }
        assert_eq!(json(unsafe { rt_catch() }), r#""first""#);

        let calls = Rc::new(RefCell::new(Vec::new()));
        plug::install(Box::new(Recording {
            calls: calls.clone(),
            ..Recording::default()
        }));
        let path = [2_u32, 0];
        unsafe {
            let error = call(rt_set, &[rt_long(7)]);
            assert_eq!(call(op::fail, &[error]), NO_HANDLE);
            rt_fail_report(3, path.as_ptr(), 2);
            // The error is unchanged, and unwinding.
            let caught = rt_catch();
            assert_eq!(call(op::set_pred, &[caught]), TRUE);

            // Ahead of its turn, the plug is not told.
            rt_ahead_begin(0);
            assert_eq!(call(op::fail, &[str_handle("ahead")]), NO_HANDLE);
            rt_fail_report(4, std::ptr::null(), 0);
            rt_ahead_stopped();
            rt_ahead_end();

            // An operator's refusal is no `fail`'s error: there is nothing to tell.
            rt_fail_report(5, std::ptr::null(), 0);
        }
        assert_eq!(*calls.borrow(), [r#"fail 3 [2, 0] {"~s":[7]}"#.to_string()]);
    }

    #[test]
    fn a_group_s_outcome_is_recorded_and_skips_its_body_after() {
        // With no plug a group does nothing.
        unsafe {
            assert_eq!(rt_group_enter(1, std::ptr::null(), 0), 0);
            rt_group_exit(1, std::ptr::null(), 0, rt_long(1));
        }
        plug::install(Box::new(Recording::default()));
        let set = call(rt_set, &[unsafe { rt_long(2) }]);
        unsafe {
            assert_eq!(rt_group_enter(1, std::ptr::null(), 0), 0);
            rt_group_exit(1, std::ptr::null(), 0, set);
            assert_eq!(rt_group_enter(1, std::ptr::null(), 0), 1);
            let recorded = rt_group_skipped();
            // The value is kept exactly: the set is still a set.
            assert_eq!(call(op::set_pred, &[recorded]), TRUE);

            // A body that failed: the error is the outcome, and goes on unwinding.
            assert_eq!(rt_group_enter(2, std::ptr::null(), 0), 0);
            effect(9, NIL, 1, r#"{"code":"GONE"}"#);
            rt_group_exit(2, std::ptr::null(), 0, NO_HANDLE);
            assert_eq!(json(rt_catch()), r#"{"code":"GONE"}"#);
            assert_eq!(rt_group_enter(2, std::ptr::null(), 0), 1);
            assert_eq!(rt_group_skipped(), NO_HANDLE);
            assert_eq!(json(rt_catch()), r#"{"code":"GONE"}"#);

            // A body that failed with a rich Lisp value: the error is kept in exact encoding.
            let err_set = call(rt_set, &[rt_long(7), rt_long(8)]);
            assert_eq!(rt_group_enter(4, std::ptr::null(), 0), 0);
            assert_eq!(call(op::fail, &[err_set]), NO_HANDLE);
            rt_group_exit(4, std::ptr::null(), 0, NO_HANDLE);
            let first_err = rt_catch();
            assert_eq!(call(op::set_pred, &[first_err]), TRUE);
            assert_eq!(rt_group_enter(4, std::ptr::null(), 0), 1);
            assert_eq!(rt_group_skipped(), NO_HANDLE);
            let replayed_err = rt_catch();
            assert_eq!(call(op::set_pred, &[replayed_err]), TRUE);
            assert_eq!(call(op::eq, &[replayed_err, err_set]), TRUE);

            // A value that holds a future's failure not yet read cannot be stored: nothing is
            // recorded, and the body runs again rather than replay a value in its place.
            let deferred = with(|runtime| {
                runtime.handles.put(RValue::Vector(
                    vec![RValue::deferred(RValue::Str("boom".into()))].into(),
                ))
            });
            assert_eq!(rt_group_enter(5, std::ptr::null(), 0), 0);
            rt_group_exit(5, std::ptr::null(), 0, deferred);
            assert_eq!(rt_group_enter(5, std::ptr::null(), 0), 0);

            // A body that suspended has no outcome.
            assert_eq!(rt_group_enter(3, std::ptr::null(), 0), 0);
            effect(10, NIL, 2, "1");
            rt_group_exit(3, std::ptr::null(), 0, NO_HANDLE);
            assert_eq!(rt_failure_status(), 2);
            rt_failure_text();
            assert_eq!(rt_group_enter(3, std::ptr::null(), 0), 0);
        }
        plug::uninstall();
    }

    #[test]
    fn fail_raises_values_directly_and_refuses_dead_handles() {
        let set = call(rt_set, &[unsafe { rt_long(2) }, unsafe { rt_long(1) }]);
        assert_eq!(call(op::fail, &[set]), NO_HANDLE);
        let caught = unsafe { rt_catch() };
        assert_eq!(call(op::set_pred, &[caught]), TRUE);
        assert_eq!(call(op::eq, &[caught, set]), TRUE);

        assert_eq!(call(op::fail, &[]), NO_HANDLE);
        assert_eq!(unsafe { rt_catch() }, NIL);

        assert_eq!(call(op::fail, &[4242]), NO_HANDLE);
        assert!(error().unwrap().contains("4242"));
    }

    #[test]
    fn fast_path_operators_preserve_error_and_handle_semantics() {
        let max = unsafe { rt_long(i64::MAX) };
        let one = unsafe { rt_long(1) };
        let vec = call(rt_vector, &[one]);
        assert_eq!(call(op::add, &[max, one]), NO_HANDLE);
        assert!(error().unwrap().contains("overflow"));
        assert_eq!(call(op::inc, &[max]), NO_HANDLE);
        assert!(error().unwrap().contains("overflow"));
        // 3-arg `nth` and `get` still refuse dead default handles.
        assert_eq!(
            call(op::nth, &[vec, unsafe { rt_long(0) }, 4242]),
            NO_HANDLE
        );
        assert!(error().unwrap().contains("4242"));
        assert_eq!(
            call(op::get, &[vec, unsafe { rt_long(0) }, 4242]),
            NO_HANDLE
        );
        assert!(error().unwrap().contains("4242"));
        // 3-arg `get` on missing key returns an independent handle owned by the innermost scope.
        let default = unsafe { rt_long(99) };
        let found = call(op::get, &[vec, unsafe { rt_long(5) }, default]);
        assert_ne!(found, default);
        unsafe { rt_release(default) };
        assert_eq!(json(found), "99");
    }

    #[test]
    fn get_key_reads_maps_and_sets_and_never_refuses() {
        let entries = [str_handle("a"), NIL, str_handle("b"), unsafe { rt_long(7) }];
        let map = unsafe { rt_map(entries.as_ptr(), 2) };
        let set = call(rt_set, &[str_handle("x"), unsafe { rt_long(1) }]);
        let vec = call(rt_vector, &[str_handle("x")]);
        unsafe {
            assert_eq!(rt_get_key(map, "a".as_ptr(), 1, NO_HANDLE), NIL);
            assert_eq!(json(rt_get_key(map, "b".as_ptr(), 1, NO_HANDLE)), "7");
            assert_eq!(rt_get_key(map, "z".as_ptr(), 1, NO_HANDLE), NO_HANDLE);
            assert_eq!(rt_get_key(map, "z".as_ptr(), 1, TRUE), TRUE);

            assert_eq!(read(rt_get_key(set, "x".as_ptr(), 1, NO_HANDLE)), "x");
            assert_eq!(rt_get_key(set, "y".as_ptr(), 1, NIL), NIL);

            // Non-map/non-set values return `missing` without refusing.
            assert_eq!(rt_get_key(vec, "x".as_ptr(), 1, NIL), NIL);
            assert_eq!(rt_get_key(str_handle("abc"), "a".as_ptr(), 1, NIL), NIL);
            assert_eq!(rt_get_key(NIL, "a".as_ptr(), 1, TRUE), TRUE);
        }
        assert_eq!(error(), None);
    }

    #[test]
    fn scope_leave_replace_frees_inner_buffers_and_replaces_carried_handle() {
        unsafe {
            let mut acc = rt_long(1);
            rt_scope_enter();
            assert!(!rt_scope_alloc(32).is_null());
            assert_eq!(with(|runtime| runtime.buffers.len()), 1);
            let next = rt_long(2);
            let replaced = rt_scope_leave_replace(acc, next);
            assert_eq!(replaced, next);
            assert_eq!(with(|runtime| runtime.buffers.len()), 0);
            assert_eq!(rt_truthy(acc), 0);
            assert!(error().is_some());
            assert_eq!(json(replaced), "2");
            acc = replaced;

            // Replacing with self duplicates safely.
            rt_scope_enter();
            let same = rt_scope_leave_replace(acc, acc);
            assert_eq!(json(same), "2");
        }
    }

    #[test]
    fn every_operator_has_an_export_named_after_its_function() {
        assert_eq!(OPERATOR_EXPORTS.len(), Op::ALL.len());
        for (op, export) in Op::ALL.iter().zip(OPERATOR_EXPORTS) {
            assert_eq!(*export, format!("rt_op_{}", op.function_name()));
        }
    }

    #[test]
    fn wave_reverse_index_and_early_exit_limit_long_single_branch_runs() {
        let reset = || {
            with(|runtime| {
                runtime.tickets.clear();
                runtime.started_by_ticket.clear();
                runtime.ahead.clear();
                runtime.wave_single_counts.clear();
                runtime.waited.clear();
                runtime.taken = 0;
                runtime.raised = None;
                runtime.error = None;
                runtime.call = None;
            });
        };
        reset();

        unsafe {
            // Wave 1 probe: 1 pending hit -> allowed (consecutive single = 1 < 2).
            rt_ahead_begin(1);
            assert_eq!(rt_effect_begin(0, [0u32].as_ptr(), 1, NIL, NO_HANDLE), 0);
            assert_eq!(rt_ahead_end(), 1);
            // Wave 1 start -> started_by_ticket tracks ticket 10.
            rt_ahead_begin(0);
            assert_eq!(rt_effect_begin(0, [0u32].as_ptr(), 1, NIL, NO_HANDLE), 2);
            rt_effect_started(10);
            assert!(with(|r| r.started_by_ticket.contains_key(&10)));
            assert_eq!(rt_ahead_end(), 1);
            assert_eq!(rt_ticket_next(), 10);
            assert_eq!(rt_ticket_next(), -1);
            let out = rt_alloc(1);
            *out = b'1';
            rt_ticket_settle(10, 0, out, 1);
            assert!(!with(|r| r.started_by_ticket.contains_key(&10)));
            // Ordered consume removes settled ticket.
            assert_eq!(rt_effect_begin(0, [0u32].as_ptr(), 1, NIL, NO_HANDLE), 0);
            assert_eq!(json(rt_effect_end()), "1");

            // Wave 2 probe: 1 pending hit -> consecutive single reaches 2 -> stops waves (returns 0).
            rt_ahead_begin(1);
            assert_eq!(rt_effect_begin(0, [1u32].as_ptr(), 1, NIL, NO_HANDLE), 0);
            assert_eq!(rt_ahead_end(), 0);
            // Ordered consume removes Pending ticket.
            assert_eq!(rt_effect_begin(0, [1u32].as_ptr(), 1, NIL, NO_HANDLE), 1);
            let out2 = rt_alloc(1);
            *out2 = b'2';
            rt_effect_settle(0, out2, 1);
            assert_eq!(json(rt_effect_end()), "2");

            // Nested probe propagates pending_hits to outer probe.
            rt_ahead_begin(1);
            rt_ahead_begin(1);
            assert_eq!(rt_effect_begin(0, [2u32].as_ptr(), 1, NIL, NO_HANDLE), 0);
            assert_eq!(rt_effect_begin(0, [3u32].as_ptr(), 1, NIL, NO_HANDLE), 0);
            // Inner returns 0 and propagates 2 pending hits to outer.
            assert_eq!(rt_ahead_end(), 0);
            // Outer sees pending_hits = 2, resets single count, returns 1.
            assert_eq!(rt_ahead_end(), 1);
            assert_eq!(
                with(|r| r.wave_single_counts.first().copied().unwrap_or(0)),
                0
            );

            // Bounded wave window: >= MAX_WAVE_TICKETS stops waves immediately.
            with(|r| {
                r.tickets.clear();
                for i in 0..MAX_WAVE_TICKETS {
                    r.tickets
                        .insert((9, vec![i as u32]), (0, Ticketed::Deferred));
                }
            });
            rt_ahead_begin(1);
            assert_eq!(rt_effect_begin(0, [4u32].as_ptr(), 1, NIL, NO_HANDLE), 0);
            assert_eq!(rt_ahead_end(), 0);

            // Removing Started ticket in ordered mode cleans up started_by_ticket.
            with(|r| r.tickets.clear());
            rt_ahead_begin(0);
            assert_eq!(rt_effect_begin(0, [5u32].as_ptr(), 1, NIL, NO_HANDLE), 2);
            rt_effect_started(99);
            assert!(with(|r| r.started_by_ticket.contains_key(&99)));
            assert_eq!(rt_ahead_end(), 1);
            assert_eq!(rt_effect_begin(0, [5u32].as_ptr(), 1, NIL, NO_HANDLE), 1);
            assert!(!with(|r| r.started_by_ticket.contains_key(&99)));
        }
        reset();
    }

    #[derive(Default)]
    struct PairHookState {
        pairs: HashMap<Vec<u8>, Vec<u8>>,
        put_order: Vec<Vec<u8>>,
        group_exits: Vec<(u32, Vec<u32>)>,
        checkpoint_on: bool,
    }

    struct PairHook(Rc<RefCell<PairHookState>>);

    impl Hook for PairHook {
        fn before_effect(&mut self, _: Place<'_>, _: Option<i64>, _: &[u8]) -> Before {
            Before::Run
        }
        fn after_effect(&mut self, _: Place<'_>, settled: Settled<'_>) -> After {
            match settled {
                Settled::Outcome(o) => After::Continue(o.clone()),
                Settled::NotYet { .. } => After::Suspend,
            }
        }
        fn group_enter(&mut self, _: Place<'_>) -> GroupEnter {
            GroupEnter::Run
        }
        fn group_exit(&mut self, group: Place<'_>, _: &GroupOutcome) {
            self.0
                .borrow_mut()
                .group_exits
                .push((group.id, group.path.to_vec()));
        }
        fn checkpoint(&mut self) -> bool {
            self.0.borrow().checkpoint_on
        }
        fn put_pair(&mut self, key: &[u8], pair: &[u8]) {
            let mut st = self.0.borrow_mut();
            st.put_order.push(key.to_vec());
            st.pairs.insert(key.to_vec(), pair.to_vec());
        }
        fn get_pair(&mut self, key: &[u8], _branch_path: &[u32]) -> Option<Vec<u8>> {
            self.0.borrow().pairs.get(key).cloned()
        }
    }

    fn install_pair_tables() -> Rc<RefCell<PairHookState>> {
        use crate::tables::{BranchMeta, Entry, Group, IdFrom, StateMeta, Tables};
        let mut root_states = std::collections::BTreeMap::new();
        root_states.insert(
            4,
            StateMeta {
                open_groups: Vec::new(),
                deadline_depth: 1,
            },
        );
        root_states.insert(
            5,
            StateMeta {
                open_groups: vec![3],
                deadline_depth: 1,
            },
        );
        let mut child_states = std::collections::BTreeMap::new();
        child_states.insert(
            2,
            StateMeta {
                open_groups: Vec::new(),
                deadline_depth: 1,
            },
        );
        child_states.insert(
            5,
            StateMeta {
                open_groups: vec![1],
                deadline_depth: 0,
            },
        );
        tables::set(Tables {
            sites: Vec::new(),
            groups: vec![
                Group {
                    step_id: "f".to_string(),
                    kind: "Future".to_string(),
                    effect: None,
                    name: None,
                    path: vec![Entry::Branch],
                    parent: None,
                    id_from: IdFrom::Name,
                    result_used: true,
                    caught: false,
                    seq_rank: 0,
                    pass_modes: Vec::new(),
                },
                Group {
                    step_id: "step".to_string(),
                    kind: "Call".to_string(),
                    effect: None,
                    name: None,
                    path: vec![Entry::Branch],
                    parent: Some(0),
                    id_from: IdFrom::Name,
                    result_used: true,
                    caught: false,
                    seq_rank: 0,
                    pass_modes: Vec::new(),
                },
                Group {
                    step_id: "g2".to_string(),
                    kind: "Future".to_string(),
                    effect: None,
                    name: None,
                    path: vec![Entry::Branch],
                    parent: None,
                    id_from: IdFrom::Name,
                    result_used: true,
                    caught: false,
                    seq_rank: 1,
                    pass_modes: Vec::new(),
                },
                Group {
                    step_id: "wrap".to_string(),
                    kind: "Call".to_string(),
                    effect: None,
                    name: None,
                    path: Vec::new(),
                    parent: None,
                    id_from: IdFrom::Name,
                    result_used: true,
                    caught: false,
                    seq_rank: 2,
                    pass_modes: Vec::new(),
                },
            ],
            fails: Vec::new(),
            branches: vec![
                BranchMeta {
                    group: None,
                    is_each_item: false,
                    num_states: 10,
                    states: root_states,
                },
                BranchMeta {
                    group: Some(0),
                    is_each_item: false,
                    num_states: 10,
                    states: child_states,
                },
                BranchMeta {
                    group: Some(2),
                    is_each_item: false,
                    num_states: 10,
                    states: std::collections::BTreeMap::new(),
                },
            ],
            carried: None,
        });
        let st = Rc::new(RefCell::new(PairHookState::default()));
        plug::install(Box::new(PairHook(Rc::clone(&st))));
        let build = "b-pair";
        unsafe { rt_build(build.as_ptr(), build.len() as u32) };
        with(|r| {
            r.branch_stack.clear();
            r.wave_pairs.clear();
            r.entered.clear();
            r.tickets.clear();
            r.started_by_ticket.clear();
            r.fork_epochs.clear();
            r.current_fork_epoch = 0;
            r.next_fork_epoch = 0;
            r.deferred_by_id.clear();
            r.wave_deferred_by_id.clear();
            r.deadlines.clear();
            r.snapshot = None;
            r.raised = None;
            r.error = None;
        });
        st
    }

    #[test]
    fn branch_pair_wave_isolation_deadline_slicing_and_pending_ended_flush() {
        let st = install_pair_tables();
        unsafe {
            // Root branch enters in ordered mode with 1 outer deadline (1500).
            assert_eq!(rt_branch_enter(0, std::ptr::null(), 0, 0), -1);
            assert_eq!(rt_deadline_enter(rt_long(1_000), rt_long(500)), 1);

            // Wave mode (mode == 1) on child branch 1: captures into `wave_pairs` only.
            let c1_path = [0_u32];
            assert_eq!(rt_branch_enter(1, c1_path.as_ptr(), 1, 1), -1);
            assert_eq!(rt_deadline_enter(rt_long(1_000), rt_long(200)), 1);
            // Global deadlines are [1500, 1200], but child 1 slices only its own [1200].
            let local_path = [0_u32, 7];
            rt_branch_capture_slot(str_handle("wave-slot"));
            rt_branch_capture_end(1, 2, local_path.as_ptr(), 2, 1, 1, 1);
            rt_branch_leave(1);
            // Parent deadline [1500] is restored and hook received zero puts so far.
            assert_eq!(with(|r| r.deadlines.clone()), vec![1_500]);
            assert!(st.borrow().put_order.is_empty());
            assert!(with(|r| r.snapshot.is_none()));
            assert!(with(|r| r.wave_pairs.contains_key(&(1, c1_path.to_vec()))));

            // Ordered mode (mode == 0) ignores `wave_pairs`, starts at -1, and buffers ended
            // pair on parent's `pending_ended_pairs` without calling `hook.put_pair`.
            assert_eq!(rt_branch_enter(1, c1_path.as_ptr(), 1, 0), -1);
            let done_val = str_handle("child1-done");
            rt_branch_end(1, c1_path.as_ptr(), 1, done_val, 0);
            assert!(st.borrow().put_order.is_empty());

            // When parallel form finishes without suspending, `rt_ahead_clear` drops buffered
            // ended pairs -> zero durable writes!
            rt_ahead_clear(0, 0);
            assert!(with(|r| r
                .branch_stack
                .last()
                .unwrap()
                .pending_ended_pairs
                .is_empty()));
            assert!(st.borrow().put_order.is_empty());

            // Now child 1 ends again in mode == 0, while sibling child 2 suspends -> parent
            // capture writes `_c` FIRST and flushes `f_c` SECOND.
            assert_eq!(rt_branch_enter(1, c1_path.as_ptr(), 1, 0), -1);
            rt_branch_end(1, c1_path.as_ptr(), 1, str_handle("c1-ended"), 0);

            rt_branch_capture_slot(str_handle("root-live"));
            let item = str_handle("each-item");
            rt_branch_capture_items(&item, 1);
            rt_branch_capture_end(0, 4, std::ptr::null(), 0, 0, 1, 0);
            rt_branch_leave(0);

            assert_eq!(st.borrow().put_order, vec![b"_c".to_vec(), b"f_c".to_vec()]);
            assert!(with(|r| r.snapshot.is_some()));

            // Resume run 2: root restores to pc=4 with 1 deadline (1500), child 1 restores -2!
            assert_eq!(rt_branch_enter(0, std::ptr::null(), 0, 0), 4);
            assert_eq!(read(rt_branch_restore_slot()), "root-live");
            let mut items_out = [0 as Handle; 2];
            assert_eq!(rt_branch_restore_items(items_out.as_mut_ptr(), 2), 1);
            assert_eq!(read(items_out[0]), "each-item");
            assert_eq!(rt_branch_restore_deadlines(1), 1);
            assert_eq!(rt_branch_restore_done(), 1);
            assert_eq!(with(|r| r.deadlines.clone()), vec![1_500]);

            // Child 1 enters and immediately gets `-2` with `"c1-ended"`, popping its frame.
            assert_eq!(rt_branch_enter(1, c1_path.as_ptr(), 1, 0), -2);
            assert_eq!(read(rt_branch_ended_value()), "c1-ended");
            assert_eq!(with(|r| r.branch_stack.len()), 1);

            rt_branch_end(0, std::ptr::null(), 0, NIL, 0);
        }
        plug::uninstall();
    }

    #[test]
    fn deferred_id_raised_propagation_and_group_exit_guard() {
        let st = install_pair_tables();
        unsafe {
            // Root branch creates deferred error `f_c` outside `wrap` (group 3).
            assert_eq!(rt_branch_enter(0, std::ptr::null(), 0, 0), -1);
            let c1_path = [0_u32];
            assert_eq!(rt_branch_enter(1, c1_path.as_ptr(), 1, 0), -1);
            assert_eq!(call(op::fail, &[str_handle("boom")]), NO_HANDLE);
            let deferred = rt_defer_error();
            assert_ne!(deferred, NO_HANDLE);
            rt_branch_end(1, c1_path.as_ptr(), 1, deferred, 0);

            // Enter group 3 (`wrap`), spawn child 2 (`g2`) which derefs ancestor `deferred`.
            assert_eq!(rt_group_enter(3, std::ptr::null(), 0), 0);
            let c2_path = [1_u32];
            assert_eq!(rt_branch_enter(2, c2_path.as_ptr(), 1, 0), -1);
            assert_eq!(call(op::deref, &[deferred]), NO_HANDLE);
            let caught = rt_catch();
            assert_eq!(json(caught), "\"boom\"");
            rt_branch_end(2, c2_path.as_ptr(), 1, caught, 0);
            // Flush ended child 2 pair by capturing root at pc=4 (with 0 deadlines -> temporarily push 1 or clear).
            assert_eq!(rt_deadline_enter(rt_long(0), rt_long(10)), 1);
            rt_branch_capture_end(0, 4, std::ptr::null(), 0, 0, 1, 0);
            rt_deadline_leave();
            // `g2_c` carries `"raised": ["f_c"]` and `wrap` saw an ancestor deferred raised,
            // so `rt_group_exit` omits `hook.group_exit`!
            let g2_json: Value =
                serde_json::from_slice(&st.borrow().pairs[b"g2_c".as_slice()]).unwrap();
            assert_eq!(g2_json["raised"], serde_json::json!(["f_c"]));
            rt_group_exit(3, std::ptr::null(), 0, rt_long(42));
            assert!(
                st.borrow().group_exits.is_empty(),
                "outer deferred raised inside group must omit hook.group_exit"
            );

            // By contrast, a deferred created INSIDE group 3 does NOT suppress `hook.group_exit`.
            st.borrow_mut().pairs.clear();
            assert_eq!(rt_group_enter(3, std::ptr::null(), 0), 0);
            assert_eq!(rt_branch_enter(1, c1_path.as_ptr(), 1, 0), -1);
            assert_eq!(call(op::fail, &[str_handle("inner")]), NO_HANDLE);
            let inner_def = rt_defer_error();
            rt_branch_end(1, c1_path.as_ptr(), 1, inner_def, 0);
            assert_eq!(call(op::raise_unread, &[inner_def]), NO_HANDLE);
            let inner_caught = rt_catch();
            assert_eq!(json(inner_caught), "\"inner\"");
            rt_group_exit(3, std::ptr::null(), 0, inner_caught);
            assert_eq!(st.borrow().group_exits, vec![(3, vec![])]);

            rt_branch_end(0, std::ptr::null(), 0, NIL, 0);
        }
        plug::uninstall();
    }

    #[test]
    fn buffer_alloc_free_and_checkpoint_respect_ahead_and_handles() {
        let st = install_pair_tables();
        unsafe {
            let live_before = with(|r| r.handles.live());
            rt_scope_enter();
            let buf = rt_buffer_alloc(16);
            assert!(!buf.is_null());
            *buf = rt_long(10);
            *buf.add(1) = rt_long(20);
            assert_eq!(with(|r| r.handles.live()), live_before + 2);
            // Leaving scope does not free manual `rt_buffer_alloc`.
            assert_eq!(rt_scope_leave([*buf, *buf.add(1)].as_ptr(), 2), 1);
            rt_buffer_free(buf, 16, 2);
            assert_eq!(with(|r| r.handles.live()), live_before);

            assert_eq!(rt_checkpoint(), 0);
            st.borrow_mut().checkpoint_on = true;
            assert_eq!(rt_checkpoint(), 1);
            rt_ahead_begin(0);
            assert_eq!(rt_checkpoint(), 0);
            rt_ahead_end();
            assert_eq!(rt_checkpoint(), 1);
        }
        plug::uninstall();
    }

    #[test]
    fn nested_fork_epochs_do_not_leak_or_clobber_enclosing_siblings() {
        let st = install_pair_tables();
        unsafe {
            // 1. Durable mode (`rt_ahead_clear`): outer fork starts sibling B (`c2_path`) in
            //    epoch 1 while sibling A (`c1_path`) runs an inner loop of forks in epoch 2+.
            assert_eq!(rt_branch_enter(0, std::ptr::null(), 0, 0), -1);
            rt_ahead_fork_enter();
            rt_ahead_begin(0);
            let b_path = [1_u32];
            assert_eq!(rt_effect_begin(0, b_path.as_ptr(), 1, NIL, NO_HANDLE), 2);
            rt_effect_started(77);
            assert_eq!(rt_branch_enter(2, b_path.as_ptr(), 1, 1), -1);
            rt_branch_end(2, b_path.as_ptr(), 1, str_handle("b-done"), 1);
            rt_ahead_end();
            let out = rt_alloc(1);
            *out = b'9';
            rt_ticket_settle(77, 0, out, 1);

            // Simulate 50 nested inner forks inside sibling A during both `mode == 1` and
            // `mode == 0`: none leak into `wave_pairs`, `entered`, `checked_store_pairs`,
            // `wave_deferred_by_id`, or `tickets`, and sibling B's epoch-1 entries survive.
            for i in 0_u32..50 {
                let inner_path = [0_u32, i];
                let mode = if i % 2 == 0 { 1 } else { 0 };
                rt_ahead_fork_enter();
                rt_ahead_begin(1);
                assert_eq!(rt_group_enter(2, inner_path.as_ptr(), 2), 0);
                // Re-insert as if hook had skipped so `entered` holds a cached entry.
                with(|r| {
                    let k = (2, inner_path.to_vec());
                    let ep = r.current_fork_epoch;
                    r.entered.insert(k, (ep, GroupEnter::Skipped));
                });
                assert_eq!(rt_branch_enter(1, inner_path.as_ptr(), 2, 1), -1);
                rt_branch_end(1, inner_path.as_ptr(), 2, str_handle("a-inner"), 1);
                rt_ahead_end();
                rt_ahead_clear(mode, 0);
            }
            // Sibling B's outer epoch-1 entries are still intact; inner ones gone.
            assert_eq!(with(|r| r.tickets.len()), 1);
            assert_eq!(with(|r| r.wave_pairs.len()), 1);
            assert!(with(|r| r.wave_pairs[&(2, b_path.to_vec())]
                .1
                .store_checked
                .is_some()));
            assert!(with(|r| r.entered.is_empty()));
            assert!(with(|r| r.wave_deferred_by_id.is_empty()));
            assert_eq!(with(|r| r.fork_epochs.len()), 1);

            // Ordered pass (`mode == 0`) consumes B's settled ticket and clears outer fork.
            assert_eq!(rt_effect_begin(0, b_path.as_ptr(), 1, NIL, NO_HANDLE), 0);
            assert_eq!(json(rt_effect_end()), "9");
            assert_eq!(rt_branch_enter(2, b_path.as_ptr(), 1, 0), -1);
            rt_branch_end(2, b_path.as_ptr(), 1, str_handle("b-done"), 0);
            rt_ahead_clear(0, 0);
            assert!(with(|r| r.tickets.is_empty()));
            assert!(with(|r| r.wave_pairs.is_empty()));
            assert!(with(|r| r.fork_epochs.is_empty()));
            assert_eq!(with(|r| r.current_fork_epoch), 0);
            rt_branch_end(0, std::ptr::null(), 0, NIL, 0);
        }
        plug::uninstall();

        // 2. Plain mode (`rt_wave_ahead_clear`): inner fork does not clobber outer sibling B.
        unsafe {
            assert_eq!(rt_wave_enter(0, std::ptr::null(), 0, 0), -1);
            rt_ahead_fork_enter();
            rt_ahead_begin(0);
            let b_path = [1_u32];
            assert_eq!(rt_effect_begin(0, b_path.as_ptr(), 1, NIL, NO_HANDLE), 2);
            rt_effect_started(88);
            assert_eq!(rt_wave_enter(2, b_path.as_ptr(), 1, 1), -1);
            rt_wave_end(2, b_path.as_ptr(), 1, str_handle("b-plain"), 1);
            rt_ahead_end();
            let out = rt_alloc(1);
            *out = b'5';
            rt_ticket_settle(88, 0, out, 1);

            for i in 0_u32..20 {
                let inner_path = [0_u32, i];
                rt_ahead_fork_enter();
                assert_eq!(rt_wave_enter(1, inner_path.as_ptr(), 2, 1), -1);
                rt_wave_end(1, inner_path.as_ptr(), 2, str_handle("a-plain"), 1);
                rt_wave_ahead_clear(0, 0);
            }
            assert_eq!(with(|r| r.tickets.len()), 1);
            assert_eq!(with(|r| r.wave_pairs.len()), 1);

            assert_eq!(rt_effect_begin(0, b_path.as_ptr(), 1, NIL, NO_HANDLE), 0);
            assert_eq!(json(rt_effect_end()), "5");
            rt_wave_ahead_clear(0, 0);
            assert!(with(|r| r.tickets.is_empty()));
            assert!(with(|r| r.wave_pairs.is_empty()));
            assert!(with(|r| r.fork_epochs.is_empty()));
            assert_eq!(with(|r| r.current_fork_epoch), 0);
            rt_wave_end(0, std::ptr::null(), 0, NIL, 0);
        }
        let _ = st;
    }

    #[test]
    fn raised_groups_persists_same_branch_deferred_across_pause_and_resume() {
        let st = install_pair_tables();
        unsafe {
            // Root branch (pc=4 has `open_groups: [0]`, `deadline_depth: 1`) creates a
            // deferred error `f_c`, then enters group `0` (`f`) and raises that same-branch
            // deferred inside group `0`.
            assert_eq!(rt_branch_enter(0, std::ptr::null(), 0, 0), -1);
            let c1_path = [0_u32];
            assert_eq!(rt_branch_enter(1, c1_path.as_ptr(), 1, 0), -1);
            assert_eq!(call(op::fail, &[str_handle("boom")]), NO_HANDLE);
            let deferred = rt_defer_error();
            rt_branch_end(1, c1_path.as_ptr(), 1, deferred, 0);

            assert_eq!(rt_group_enter(3, std::ptr::null(), 0), 0);
            assert_eq!(rt_deadline_enter(rt_long(0), rt_long(10)), 1);
            assert_eq!(call(op::deref, &[deferred]), NO_HANDLE);
            let caught = rt_catch();
            assert_eq!(json(caught), "\"boom\"");
            // Suspend inside group 3 (`pc=5` has `open_groups: [3]`, `deadline_depth: 1`)
            // before `rt_group_exit`.
            rt_branch_capture_end(0, 5, std::ptr::null(), 0, 0, 1, 0);
            rt_branch_leave(0);

            let root_json: Value =
                serde_json::from_slice(&st.borrow().pairs[b"_c".as_slice()]).unwrap();
            assert_eq!(root_json["raisedGroups"], serde_json::json!([true]));

            // Resume: restore root at pc=5 -> `open_groups[0].raised_ancestor_deferred == true`
            // so `rt_group_exit` MUST suppress recording group `3`.
            assert_eq!(rt_branch_enter(0, std::ptr::null(), 0, 0), 5);
            assert_eq!(rt_branch_restore_deadlines(1), 1);
            assert_eq!(rt_branch_restore_done(), 1);
            rt_group_exit(3, std::ptr::null(), 0, rt_long(7));
            assert!(
                st.borrow().group_exits.is_empty(),
                "restored raised_ancestor_deferred must suppress hook.group_exit"
            );
            rt_branch_end(0, std::ptr::null(), 0, NIL, 0);
        }
        plug::uninstall();
    }
}

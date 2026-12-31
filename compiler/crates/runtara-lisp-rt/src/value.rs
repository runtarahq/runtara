// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The language's values, for the pure evaluator.
//!
//! Pure expressions compute on [`RValue`], which has the language's types (long, double, big
//! integer, string, vector, set, map), equality, hashing, iteration order and printing.
//! Values cross into and out of an evaluation as JSON, through [`decode`] and [`encode`]: the
//! boundary rule.

use std::borrow::{Borrow, Cow};
use std::cell::{Cell, OnceCell, RefCell};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::rc::Rc;

use num_bigint::{BigInt, Sign};
use num_traits::{Signed, ToPrimitive};
use serde_json::{Map, Number, Value};

/// A value of the language.
#[derive(Debug, Clone)]
pub enum RValue {
    Nil,
    Bool(bool),
    Long(i64),
    Double(f64),
    BigInt(BigInt),
    /// A string; a keyword literal `:a` is the string `"a"`. A copy shares the text.
    Str(Rc<str>),
    /// Every sequence: a literal vector, and what `map`, `filter`, `range`, `keys`… give.
    Vector(RVector),
    Set(RSet),
    Map(RMap),
    /// A failure captured from a `future` branch, to be raised when dereferenced (`@f`).
    /// Cannot be constructed by user Lisp code or decoded from JSON. Its copies share one
    /// [`Deferred`], so each knows whether an `@` has raised it.
    DeferredError(Rc<Deferred>),
}

/// A future's failure, and whether an `@` has raised it yet.
#[derive(Debug)]
pub struct Deferred {
    id: Option<Rc<str>>,
    error: RValue,
    raised: Cell<bool>,
}

impl Deferred {
    /// Deterministic identity of this deferred error (the failing branch's key), if any.
    pub fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    /// Reference-counted identity of this deferred error, if any.
    pub fn id_rc(&self) -> Option<&Rc<str>> {
        self.id.as_ref()
    }

    /// The failure, as `fail` was given it.
    pub fn error(&self) -> &RValue {
        &self.error
    }

    /// The failure, to raise: from now on it has been raised.
    pub fn raise(&self) -> RValue {
        self.raised.set(true);
        self.error.clone()
    }

    /// Whether an `@` has raised it.
    pub fn was_raised(&self) -> bool {
        self.raised.get()
    }

    /// A future's failure as a snapshot held it: whether an `@` had raised it. Every place
    /// that held it is to hold this one.
    pub(crate) fn shared(error: RValue, raised: bool) -> Rc<Self> {
        Self::shared_with_id(None, error, raised)
    }

    /// A future's failure as a snapshot held it, with an optional deterministic identity.
    pub(crate) fn shared_with_id(id: Option<Rc<str>>, error: RValue, raised: bool) -> Rc<Self> {
        Rc::new(Self {
            id,
            error,
            raised: Cell::new(raised),
        })
    }
}

impl RValue {
    /// A future's failure, not yet raised.
    pub fn deferred(error: RValue) -> Self {
        RValue::DeferredError(Deferred::shared_with_id(None, error, false))
    }

    /// A future's failure with a deterministic identity, not yet raised.
    pub fn deferred_with_id(id: impl Into<Rc<str>>, error: RValue) -> Self {
        RValue::DeferredError(Deferred::shared_with_id(Some(id.into()), error, false))
    }
}

/// An error a value operation reports; the evaluator wraps it with the operation's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueError(pub String);

impl std::fmt::Display for ValueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

type VResult<T> = Result<T, ValueError>;

fn err<T>(message: impl Into<String>) -> VResult<T> {
    Err(ValueError(message.into()))
}

// ============================================================================
// Vectors
// ============================================================================

/// A vector.
///
/// A copy shares its items with what it was copied from, and costs the same however many
/// there are. So does a part of one: [`RVector::slice`] is a view. An item added to the end
/// goes into the shared items in place when nothing was added there before, so building a
/// vector an item at a time costs each item once; otherwise the items are copied first.
/// Nothing a vector holds ever changes under another that shares it: a place is written
/// once. An item put where the vector already has one is kept beside the places, in a map
/// from the place to the item, until there are half as many of those as items: then the
/// vector takes places of its own.
#[derive(Clone, Default)]
pub struct RVector {
    /// The places: those of this vector, any before `start` that a longer one it was cut
    /// from has, and any after its end, written or not.
    cells: Rc<[OnceCell<RValue>]>,
    start: usize,
    len: usize,
    /// The items that stand in for what a place holds, by the place's number.
    replaced: Option<Box<RMap>>,
}

impl RVector {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, index: usize) -> Option<&RValue> {
        if index >= self.len {
            return None;
        }
        let place = self.start + index;
        if let Some(replaced) = &self.replaced
            && let Some(item) = replaced.get(&RValue::Long(place as i64))
        {
            return Some(item);
        }
        self.cells[place].get()
    }

    /// Put `value` where the item at `index` is, which must be within the vector.
    pub fn set(&mut self, index: usize, value: RValue) {
        assert!(index < self.len, "an index within the vector");
        let replaced = self.replaced.get_or_insert_with(Box::default);
        replaced.assoc(RValue::Long((self.start + index) as i64), value);
        if replaced.len() * 2 > self.len.max(8) {
            *self = self.to_vec().into();
        }
    }

    pub fn first(&self) -> Option<&RValue> {
        self.get(0)
    }

    pub fn last(&self) -> Option<&RValue> {
        self.len.checked_sub(1).and_then(|at| self.get(at))
    }

    pub fn iter(&self) -> Items<'_> {
        Items {
            vector: self,
            next: 0,
            end: self.len,
        }
    }

    pub fn to_vec(&self) -> Vec<RValue> {
        self.iter().cloned().collect()
    }

    /// The items from `from` up to `to`, which are held to this vector's length: a view.
    pub fn slice(&self, from: usize, to: usize) -> Self {
        let to = to.min(self.len);
        let from = from.min(to);
        Self {
            cells: Rc::clone(&self.cells),
            start: self.start + from,
            len: to - from,
            replaced: self.replaced.clone(),
        }
    }

    /// Add `value` to the end.
    pub fn push(&mut self, value: RValue) {
        let end = self.start + self.len;
        let value = match self.cells.get(end) {
            // The place after the end is free, unless a vector that shares the places
            // wrote it first.
            Some(cell) => match cell.set(value) {
                Ok(()) => {
                    self.len += 1;
                    return;
                }
                Err(value) => value,
            },
            None => value,
        };
        // No room, or the place is taken: the items go to places of their own, with as
        // many again free.
        let mut cells: Vec<OnceCell<RValue>> = Vec::with_capacity((self.len * 2).max(4));
        cells.extend(self.iter().cloned().map(OnceCell::from));
        cells.push(OnceCell::from(value));
        cells.resize_with(cells.capacity(), OnceCell::new);
        self.cells = cells.into();
        self.start = 0;
        self.len += 1;
        self.replaced = None;
    }
}

/// A vector's items, in order.
pub struct Items<'a> {
    vector: &'a RVector,
    next: usize,
    end: usize,
}

impl<'a> Iterator for Items<'a> {
    type Item = &'a RValue;

    fn next(&mut self) -> Option<&'a RValue> {
        if self.next >= self.end {
            return None;
        }
        self.next += 1;
        self.vector.get(self.next - 1)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.end - self.next;
        (left, Some(left))
    }
}

impl DoubleEndedIterator for Items<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.next >= self.end {
            return None;
        }
        self.end -= 1;
        self.vector.get(self.end)
    }
}

impl ExactSizeIterator for Items<'_> {}

impl<'a> IntoIterator for &'a RVector {
    type Item = &'a RValue;
    type IntoIter = Items<'a>;

    fn into_iter(self) -> Items<'a> {
        self.iter()
    }
}

impl From<Vec<RValue>> for RVector {
    fn from(items: Vec<RValue>) -> Self {
        let len = items.len();
        Self {
            cells: items.into_iter().map(OnceCell::from).collect(),
            start: 0,
            len,
            replaced: None,
        }
    }
}

impl FromIterator<RValue> for RVector {
    fn from_iter<I: IntoIterator<Item = RValue>>(items: I) -> Self {
        items.into_iter().collect::<Vec<_>>().into()
    }
}

impl std::ops::Index<usize> for RVector {
    type Output = RValue;

    fn index(&self, index: usize) -> &RValue {
        self.get(index).expect("an index within the vector")
    }
}

impl std::fmt::Debug for RVector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

// ============================================================================
// Keys: hashing (`hasheq`) and equality (`=`)
// ============================================================================

/// A value used as a map key or set member: hashed by [`hasheq`], compared by [`equiv`].
#[repr(transparent)]
#[derive(Debug, Clone)]
pub struct RKey(pub RValue);

/// Borrowed view of an [`RValue`] for zero-clone lookups in `HashMap<RKey, _>`.
#[repr(transparent)]
struct RKeyRef(RValue);

impl RKeyRef {
    fn new(v: &RValue) -> &Self {
        // SAFETY: `RKeyRef` is `#[repr(transparent)]` over `RValue`.
        unsafe { &*(std::ptr::from_ref(v) as *const Self) }
    }
}

impl Borrow<RKeyRef> for RKey {
    fn borrow(&self) -> &RKeyRef {
        RKeyRef::new(&self.0)
    }
}

impl PartialEq for RKey {
    fn eq(&self, other: &Self) -> bool {
        equiv(&self.0, &other.0)
    }
}

impl Eq for RKey {}

impl Hash for RKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_i32(hasheq(&self.0));
    }
}

impl PartialEq for RKeyRef {
    fn eq(&self, other: &Self) -> bool {
        equiv(&self.0, &other.0)
    }
}

impl Eq for RKeyRef {}

impl Hash for RKeyRef {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_i32(hasheq(&self.0));
    }
}

/// Deterministic hasher for [`RKey`], whose `Hash` implementation already emits a
/// Murmur3-mixed `i32` (`hasheq`). Avoids SipHash and `std::hash::RandomState` TLS overhead.
#[derive(Default)]
struct HasheqHasher(u64);

impl Hasher for HasheqHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self
                .0
                .wrapping_mul(0x100_0000_01b3)
                .wrapping_add(u64::from(b));
        }
    }

    fn write_i32(&mut self, i: i32) {
        // Spread the 32-bit Murmur3 hash across 64 bits so hashbrown's top-7-bit H2 tag
        // and low-bit bucket index both carry full entropy.
        self.0 = u64::from(i as u32).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

/// Up to this many log entries, `RMap` scans `cells` linearly without allocating a `HashMap`.
const SMALL_MAP_LIMIT: usize = 8;

/// Positions of one key in a `Log`, inline for the common single-write case.
enum Pos {
    One(u32),
    Many(Vec<u32>),
}

impl Pos {
    fn as_slice(&self) -> &[u32] {
        match self {
            Self::One(at) => std::slice::from_ref(at),
            Self::Many(list) => list,
        }
    }

    fn push(&mut self, at: u32) {
        match self {
            Self::One(first) => *self = Self::Many(vec![*first, at]),
            Self::Many(list) => list.push(at),
        }
    }
}

type KeyIndex = HashMap<RKey, Pos, BuildHasherDefault<HasheqHasher>>;

/// A map: it iterates in insertion order (a new key goes last; an existing key keeps its place).
///
/// A copy shares its entries with what it was copied from, and costs the same whatever the
/// map holds. The entries are a log that is only added to: `assoc` writes an entry after the
/// last, for a new key or for one the map has, and a map sees the log up to where it was
/// when the map was made. So a map built an entry at a time costs each entry once, and
/// nothing changes under a map that shares the log. Where the log is full, or another map
/// wrote the next place first, the entries a map sees are copied to a log of its own.
#[derive(Clone, Default)]
pub struct RMap {
    log: Rc<Log>,
    /// How much of the log this map sees.
    upto: usize,
    /// How many keys it has.
    count: usize,
}

/// A key, and its value from there on: none where the key was taken out.
type Entry = (RKey, Option<RValue>);

// A key is hashed by what it holds, and what a value holds is written once: a vector's
// places are cells only so that a longer vector can share them.
#[allow(clippy::mutable_key_type)]
#[derive(Default)]
struct Log {
    /// The entries, in the order they were written. A place is written once.
    /// An entry with no value says the key was taken out there.
    cells: Box<[OnceCell<Entry>]>,
    /// Where each key's entries are, in order. `None` while every written cell sits below
    /// `SMALL_MAP_LIMIT`; populated lazily once a log grows beyond that threshold.
    index: RefCell<Option<KeyIndex>>,
}

#[allow(clippy::mutable_key_type)]
impl RMap {
    pub fn new() -> Self {
        Self::default()
    }

    /// A map of `entries`, whose keys are already unique, with room to grow in place.
    pub(crate) fn from_unique(entries: Vec<(RKey, RValue)>) -> Self {
        Self::of(entries)
    }

    /// A map built from key/value pairs that may repeat keys (later value wins, first key keeps
    /// its insertion position).
    pub(crate) fn from_pairs(
        pairs: impl IntoIterator<Item = (RValue, RValue)>,
        len_hint: usize,
    ) -> Self {
        if len_hint <= SMALL_MAP_LIMIT {
            let mut entries: Vec<(RKey, RValue)> = Vec::with_capacity(len_hint);
            for (k, v) in pairs {
                if let Some((_, existing)) = entries.iter_mut().find(|(ek, _)| equiv(&ek.0, &k)) {
                    *existing = v;
                } else {
                    entries.push((RKey(k), v));
                }
            }
            return Self::of(entries);
        }
        let mut entries: Vec<(RKey, RValue)> = Vec::with_capacity(len_hint);
        let mut seen: HashMap<RKey, usize, BuildHasherDefault<HasheqHasher>> =
            HashMap::with_capacity_and_hasher(len_hint, BuildHasherDefault::default());
        for (k, v) in pairs {
            if let Some(&pos) = seen.get(RKeyRef::new(&k)) {
                entries[pos].1 = v;
            } else {
                let pos = entries.len();
                let key = RKey(k);
                seen.insert(key.clone(), pos);
                entries.push((key, v));
            }
        }
        Self::of(entries)
    }

    /// A map of `entries`, whose keys differ, with room to grow in place.
    fn of(entries: Vec<(RKey, RValue)>) -> Self {
        let count = entries.len();
        if count == 0 {
            return Self::new();
        }
        let index = if count > SMALL_MAP_LIMIT {
            let mut map: KeyIndex =
                HashMap::with_capacity_and_hasher(count * 2, BuildHasherDefault::default());
            for (at, (key, _)) in entries.iter().enumerate() {
                map.insert(key.clone(), Pos::One(at as u32));
            }
            Some(map)
        } else {
            None
        };
        // Give small maps room up to `SMALL_MAP_LIMIT` (at least 2 free slots) so subsequent
        // `assoc`s (like `(assoc o :total ...)`) stay in-place and index-free; larger maps keep
        // amortized doubling.
        let cap = if count <= SMALL_MAP_LIMIT {
            (count + 2).max(SMALL_MAP_LIMIT)
        } else {
            (count + 1) * 2
        };
        let mut cells: Vec<OnceCell<Entry>> = Vec::with_capacity(cap);
        cells.extend(
            entries
                .into_iter()
                .map(|(key, value)| OnceCell::from((key, Some(value)))),
        );
        cells.resize_with(cap, OnceCell::new);
        Self {
            log: Rc::new(Log {
                cells: cells.into(),
                index: RefCell::new(index),
            }),
            upto: count,
            count,
        }
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    fn entry(&self, at: usize) -> &Entry {
        self.log.cells[at]
            .get()
            .expect("a place of the log a map sees is written")
    }

    /// Of a key's `positions`, where this map has the key among its keys and where its
    /// value is; or `None` when the map does not have the key.
    fn seen(&self, positions: &[u32]) -> Option<(usize, usize)> {
        let mut found = None;
        for at in positions.iter().map(|at| *at as usize) {
            if at >= self.upto {
                break;
            }
            found = match (&self.entry(at).1, found) {
                (None, _) => None,
                (Some(_), None) => Some((at, at)),
                (Some(_), Some((place, _))) => Some((place, at)),
            };
        }
        found
    }

    pub fn get(&self, key: &RValue) -> Option<&RValue> {
        if self.count == 0 {
            return None;
        }
        let at = {
            let index = self.log.index.borrow();
            match index.as_ref() {
                Some(map) => self.seen(map.get(RKeyRef::new(key))?.as_slice())?.1,
                None => {
                    for at in (0..self.upto).rev() {
                        let entry = self.entry(at);
                        if equiv(&entry.0.0, key) {
                            return entry.1.as_ref();
                        }
                    }
                    return None;
                }
            }
        };
        self.entry(at).1.as_ref()
    }

    /// Look up a string key without allocating when the map is small.
    pub fn get_str(&self, key: &str) -> Option<&RValue> {
        if self.count == 0 {
            return None;
        }
        let has_index = self.log.index.borrow().is_some();
        if !has_index {
            for at in (0..self.upto).rev() {
                let entry = self.entry(at);
                if matches!(&entry.0.0, RValue::Str(s) if &**s == key) {
                    return entry.1.as_ref();
                }
            }
            return None;
        }
        self.get(&RValue::Str(Rc::from(key)))
    }

    pub fn contains(&self, key: &RValue) -> bool {
        self.get(key).is_some()
    }

    pub fn contains_str(&self, key: &str) -> bool {
        self.get_str(key).is_some()
    }

    /// Write `entry` after the last this map sees, when that place is free. It is not when
    /// the log is full or another map wrote there first: then the entry is given back.
    fn write(&mut self, entry: Entry) -> Option<Entry> {
        let Some(cell) = self.log.cells.get(self.upto) else {
            return Some(entry);
        };
        if let Err(entry) = cell.set(entry) {
            return Some(entry);
        }
        let at = self.upto;
        let mut index = self.log.index.borrow_mut();
        if let Some(map) = index.as_mut() {
            let key = self.entry(at).0.clone();
            match map.get_mut(&key) {
                Some(pos) => pos.push(at as u32),
                None => {
                    map.insert(key, Pos::One(at as u32));
                }
            }
        } else if at >= SMALL_MAP_LIMIT {
            let mut map: KeyIndex = HashMap::with_capacity_and_hasher(
                self.log.cells.len(),
                BuildHasherDefault::default(),
            );
            for i in 0..=at {
                if let Some(written) = self.log.cells[i].get() {
                    match map.get_mut(&written.0) {
                        Some(pos) => pos.push(i as u32),
                        None => {
                            map.insert(written.0.clone(), Pos::One(i as u32));
                        }
                    }
                }
            }
            *index = Some(map);
        }
        drop(index);
        self.upto += 1;
        None
    }

    /// `assoc`: an existing key keeps its place; a new one is added last.
    pub fn assoc(&mut self, key: RValue, value: RValue) {
        let new = !self.contains(&key);
        if let Some(entry) = self.write((RKey(key), Some(value))) {
            // The entries this map sees go to a log of its own, which has room.
            if self.count == 0 {
                let (k, Some(v)) = entry else {
                    unreachable!("assoc always writes Some(value)");
                };
                *self = Self::of(vec![(k, v)]);
                return;
            }
            *self = Self::of(self.owned());
            let left = self.write(entry);
            debug_assert!(left.is_none(), "a new log has room");
        }
        self.count += usize::from(new);
    }

    /// `dissoc`: the rest keep their order.
    pub fn dissoc(&mut self, key: &RValue) {
        if !self.contains(key) {
            return;
        }
        match self.write((RKey(key.clone()), None)) {
            None => self.count -= 1,
            Some((gone, _)) => {
                let mut entries = self.owned();
                entries.retain(|(key, _)| *key != gone);
                *self = Self::of(entries);
            }
        }
    }

    fn owned(&self) -> Vec<(RKey, RValue)> {
        let mut out = Vec::with_capacity(self.count);
        self.for_each(|key, value| out.push((RKey(key.clone()), value.clone())));
        out
    }

    /// Call `f` for each live entry in insertion order, stopping early if `f` returns `false`.
    /// Does not allocate when the log has no overwritten/removed entries or is small.
    pub fn all_entries<'a>(&'a self, mut f: impl FnMut(&'a RValue, &'a RValue) -> bool) -> bool {
        if self.count == 0 {
            return true;
        }
        if self.upto == self.count {
            for at in 0..self.upto {
                let (key, value) = self.entry(at);
                if let Some(value) = value
                    && !f(&key.0, value)
                {
                    return false;
                }
            }
            return true;
        }
        let index = self.log.index.borrow();
        if let Some(map) = index.as_ref() {
            for at in 0..self.upto {
                let (key, _) = self.entry(at);
                let Some((place, latest)) = self.seen(map[key].as_slice()) else {
                    continue;
                };
                if place != at {
                    continue;
                }
                if let Some(value) = &self.entry(latest).1
                    && !f(&key.0, value)
                {
                    return false;
                }
            }
            return true;
        }
        drop(index);
        // Small map (`self.upto <= SMALL_MAP_LIMIT`) with updates or removals.
        for at in 0..self.upto {
            let (key, _) = self.entry(at);
            let mut found = None;
            for i in 0..self.upto {
                let (k2, v2) = self.entry(i);
                if equiv(&k2.0, &key.0) {
                    found = match (v2, found) {
                        (None, _) => None,
                        (Some(_), None) => Some((i, i)),
                        (Some(_), Some((place, _))) => Some((place, i)),
                    };
                }
            }
            let Some((place, latest)) = found else {
                continue;
            };
            if place != at {
                continue;
            }
            if let Some(value) = &self.entry(latest).1
                && !f(&key.0, value)
            {
                return false;
            }
        }
        true
    }

    /// Call `f` for each live entry in insertion order without allocating.
    pub fn for_each<'a>(&'a self, mut f: impl FnMut(&'a RValue, &'a RValue)) {
        self.all_entries(|k, v| {
            f(k, v);
            true
        });
    }

    /// The entries in insertion order.
    pub fn iter(&self) -> Vec<(&RValue, &RValue)> {
        let mut out = Vec::with_capacity(self.count);
        self.for_each(|k, v| out.push((k, v)));
        out
    }
}

impl std::fmt::Debug for RMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

/// A set: it iterates in insertion order. It is a map's keys, and shares them with its
/// copies as a map does: a member is added without copying the rest.
#[derive(Debug, Clone, Default)]
pub struct RSet {
    members: RMap,
}

impl RSet {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.members.len()
    }

    pub fn is_empty(&self) -> bool {
        self.members.is_empty()
    }

    pub fn contains(&self, value: &RValue) -> bool {
        self.members.contains(value)
    }

    pub fn contains_str(&self, value: &str) -> bool {
        self.members.contains_str(value)
    }

    /// Build a set from items in one pass.
    pub(crate) fn from_items(items: impl IntoIterator<Item = RValue>, len_hint: usize) -> Self {
        Self {
            members: RMap::from_pairs(items.into_iter().map(|x| (x, RValue::Nil)), len_hint),
        }
    }

    pub fn conj(&mut self, value: RValue) {
        if !self.members.contains(&value) {
            self.members.assoc(value, RValue::Nil);
        }
    }

    pub fn disj(&mut self, value: &RValue) {
        self.members.dissoc(value);
    }

    pub fn for_each<'a>(&'a self, mut f: impl FnMut(&'a RValue)) {
        self.members.for_each(|member, _| f(member));
    }

    pub fn iter(&self) -> Vec<&RValue> {
        let mut out = Vec::with_capacity(self.members.len());
        self.for_each(|member| out.push(member));
        out
    }
}

// ============================================================================
// `=`
// ============================================================================

/// `=`: numbers compare by value (`(= 1 1.0)` holds), vectors with equal elements are equal,
/// and sets and maps compare without regard to order.
pub fn equiv(a: &RValue, b: &RValue) -> bool {
    use RValue::*;
    match (a, b) {
        (Nil, Nil) => true,
        (Bool(x), Bool(y)) => x == y,
        (Long(x), Long(y)) => x == y,
        (Long(x), BigInt(y)) | (BigInt(y), Long(x)) => y == &num_bigint::BigInt::from(*x),
        (BigInt(x), BigInt(y)) => x == y,
        (Double(x), Double(y)) => x == y,
        // Numbers compare by value: `(= 1 1.0)` holds.
        (Long(x), Double(y)) | (Double(y), Long(x)) => {
            whole_double(*y).is_some_and(|w| w == num_bigint::BigInt::from(*x))
        }
        (BigInt(x), Double(y)) | (Double(y), BigInt(x)) => {
            whole_double(*y).is_some_and(|w| &w == x)
        }
        (Str(x), Str(y)) => x == y,
        (Vector(x), Vector(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| equiv(p, q)),
        (Map(x), Map(y)) => {
            x.len() == y.len() && x.all_entries(|k, v| y.get(k).is_some_and(|w| equiv(v, w)))
        }
        (Set(x), Set(y)) => x.len() == y.len() && x.members.all_entries(|k, _| y.contains(k)),
        // Equal as what they hold, as `hasheq` hashes them: a value is equal to itself.
        (DeferredError(x), DeferredError(y)) => equiv(&x.error, &y.error),
        _ => false,
    }
}

/// The integer a finite whole double is, for comparing it with an integer by value.
fn whole_double(f: f64) -> Option<num_bigint::BigInt> {
    use num_traits::FromPrimitive;
    (f.is_finite() && f.fract() == 0.0)
        .then(|| num_bigint::BigInt::from_f64(f))
        .flatten()
}

// ============================================================================
// `hasheq` (Murmur3): the hash of a map key or set member, consistent with `=`
// ============================================================================

const C1: u32 = 0xcc9e_2d51;
const C2: u32 = 0x1b87_3593;

fn mix_k1(k1: u32) -> u32 {
    k1.wrapping_mul(C1).rotate_left(15).wrapping_mul(C2)
}

fn mix_h1(h1: u32, k1: u32) -> u32 {
    (h1 ^ k1)
        .rotate_left(13)
        .wrapping_mul(5)
        .wrapping_add(0xe654_6b64)
}

fn fmix(mut h1: u32, length: u32) -> u32 {
    h1 ^= length;
    h1 ^= h1 >> 16;
    h1 = h1.wrapping_mul(0x85eb_ca6b);
    h1 ^= h1 >> 13;
    h1 = h1.wrapping_mul(0xc2b2_ae35);
    h1 ^= h1 >> 16;
    h1
}

fn hash_int(input: i32) -> i32 {
    if input == 0 {
        return 0;
    }
    fmix(mix_h1(0, mix_k1(input as u32)), 4) as i32
}

fn hash_long(input: i64) -> i32 {
    if input == 0 {
        return 0;
    }
    let low = input as u32;
    let high = ((input as u64) >> 32) as u32;
    let h1 = mix_h1(mix_h1(0, mix_k1(low)), mix_k1(high));
    fmix(h1, 8) as i32
}

/// Java's `String.hashCode`, over UTF-16 code units.
fn java_string_hash(s: &str) -> i32 {
    s.encode_utf16().fold(0i32, |h, unit| {
        h.wrapping_mul(31).wrapping_add(i32::from(unit))
    })
}

fn mix_coll_hash(hash: i32, count: u32) -> i32 {
    fmix(mix_h1(0, mix_k1(hash as u32)), count) as i32
}

fn hash_ordered<'a>(items: impl Iterator<Item = &'a RValue>) -> i32 {
    let mut hash = 1i32;
    let mut n = 0u32;
    for item in items {
        hash = hash.wrapping_mul(31).wrapping_add(hasheq(item));
        n += 1;
    }
    mix_coll_hash(hash, n)
}

/// Java's `BigInteger.hashCode`.
fn big_integer_hash(n: &BigInt) -> i32 {
    let (sign, digits) = n.to_u32_digits();
    // Java's magnitude array is big-endian ints.
    let mut h: i32 = 0;
    for d in digits.iter().rev() {
        h = (i64::from(h).wrapping_mul(31).wrapping_add(i64::from(*d))) as i32;
    }
    match sign {
        Sign::Minus => h.wrapping_neg(),
        _ => h,
    }
}

/// `hash`.
pub fn hasheq(v: &RValue) -> i32 {
    match v {
        RValue::Nil => 0,
        RValue::Bool(true) => 1231,
        RValue::Bool(false) => 1237,
        RValue::Long(n) => hash_long(*n),
        RValue::BigInt(n) => match n.to_i64() {
            Some(small) => hash_long(small),
            None => big_integer_hash(n),
        },
        // A whole double hashes as the integer it equals (`=` compares numbers by value).
        RValue::Double(f) => match whole_double(*f) {
            Some(n) => match n.to_i64() {
                Some(small) => hash_long(small),
                None => big_integer_hash(&n),
            },
            None => {
                let bits = f.to_bits();
                (bits ^ (bits >> 32)) as i32
            }
        },
        RValue::Str(s) => hash_int(java_string_hash(s)),
        RValue::Vector(items) => hash_ordered(items.iter()),
        RValue::Set(set) => {
            let mut hash = 0i32;
            let mut n = 0u32;
            set.for_each(|item| {
                hash = hash.wrapping_add(hasheq(item));
                n += 1;
            });
            mix_coll_hash(hash, n)
        }
        RValue::Map(map) => {
            let mut hash = 0i32;
            let mut n = 0u32;
            map.for_each(|k, v| {
                hash = hash.wrapping_add(hash_ordered([k, v].into_iter()));
                n += 1;
            });
            mix_coll_hash(hash, n)
        }
        RValue::DeferredError(err) => mix_coll_hash(hasheq(&err.error), 1),
    }
}

// ============================================================================
// `compare`
// ============================================================================

fn type_name(v: &RValue) -> &'static str {
    match v {
        RValue::Nil => "nil",
        RValue::Bool(_) => "boolean",
        RValue::Long(_) | RValue::BigInt(_) => "integer",
        RValue::Double(_) => "double",
        RValue::Str(_) => "string",
        RValue::Vector(_) => "vector",
        RValue::Set(_) => "set",
        RValue::Map(_) => "map",
        RValue::DeferredError(_) => "deferred-error",
    }
}

impl RValue {
    pub fn type_name(&self) -> &'static str {
        type_name(self)
    }

    /// truthiness: only `nil` and `false` are falsy.
    pub fn truthy(&self) -> bool {
        !matches!(self, RValue::Nil | RValue::Bool(false))
    }

    pub fn is_number(&self) -> bool {
        matches!(
            self,
            RValue::Long(_) | RValue::Double(_) | RValue::BigInt(_)
        )
    }
}

/// Numeric comparison across longs, doubles and big integers.
pub fn compare_numbers(a: &RValue, b: &RValue) -> VResult<Ordering> {
    use RValue::*;
    Ok(match (a, b) {
        (Long(x), Long(y)) => x.cmp(y),
        (Long(x), BigInt(y)) => num_bigint::BigInt::from(*x).cmp(y),
        (BigInt(x), Long(y)) => x.cmp(&num_bigint::BigInt::from(*y)),
        (BigInt(x), BigInt(y)) => x.cmp(y),
        (Double(x), Double(y)) => x.partial_cmp(y).unwrap_or(Ordering::Equal),
        (Long(x), Double(y)) => compare_bigint_double(&num_bigint::BigInt::from(*x), *y),
        (Double(x), Long(y)) => compare_bigint_double(&num_bigint::BigInt::from(*y), *x).reverse(),
        (BigInt(x), Double(y)) => compare_bigint_double(x, *y),
        (Double(x), BigInt(y)) => compare_bigint_double(y, *x).reverse(),
        _ => {
            return err(format!(
                "cannot compare {} with {}",
                type_name(a),
                type_name(b)
            ));
        }
    })
}

/// Exact comparison between an arbitrary-precision integer and an `f64`, agreeing with
/// [`equiv`] without precision loss or overflow to NaN.
fn compare_bigint_double(i: &num_bigint::BigInt, f: f64) -> Ordering {
    use num_traits::FromPrimitive;
    if f.is_nan() {
        return Ordering::Equal;
    }
    if f.is_infinite() {
        return if f.is_sign_positive() {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let trunc = num_bigint::BigInt::from_f64(f.trunc()).expect("finite truncated f64 fits BigInt");
    match i.cmp(&trunc) {
        Ordering::Equal => {
            let frac = f.fract();
            if frac > 0.0 {
                Ordering::Less
            } else if frac < 0.0 {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        }
        ord => ord,
    }
}

pub fn to_f64(v: &RValue) -> f64 {
    match v {
        RValue::Long(n) => *n as f64,
        RValue::Double(f) => *f,
        RValue::BigInt(n) => n.to_f64().unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}

fn compare_utf16(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// `compare`: numbers, strings (by UTF-16 code units), booleans,
/// `nil` (lowest) and vectors (by length, then element by element). Anything else, or two
/// values of different types, cannot be compared.
pub fn compare(a: &RValue, b: &RValue) -> VResult<Ordering> {
    use RValue::*;
    match (a, b) {
        (Nil, Nil) => Ok(Ordering::Equal),
        (Nil, _) => Ok(Ordering::Less),
        (_, Nil) => Ok(Ordering::Greater),
        (x, y) if x.is_number() => compare_numbers(x, y),
        (Str(x), Str(y)) => Ok(compare_utf16(x, y)),
        (Bool(x), Bool(y)) => Ok(x.cmp(y)),
        (Vector(x), Vector(y)) => {
            if x.len() != y.len() {
                return Ok(x.len().cmp(&y.len()));
            }
            for (p, q) in x.iter().zip(y) {
                let o = compare(p, q)?;
                if o != Ordering::Equal {
                    return Ok(o);
                }
            }
            Ok(Ordering::Equal)
        }
        _ => err(format!(
            "cannot compare {} with {}",
            type_name(a),
            type_name(b)
        )),
    }
}

// ============================================================================
// Printing: `str` and `pr-str`
// ============================================================================

/// A double as Java's `Double.toString` writes it: plain for 10⁻³ ≤ |x| < 10⁷, otherwise
/// `d.dddE±n`, always with a fractional digit.
pub fn java_double(f: f64) -> String {
    if f == 0.0 {
        return if f.is_sign_negative() { "-0.0" } else { "0.0" }.to_string();
    }
    let abs = f.abs();
    if (1e-3..1e7).contains(&abs) {
        let s = format!("{f}");
        return if s.contains('.') { s } else { format!("{s}.0") };
    }
    let s = format!("{f:e}");
    let (mantissa, exponent) = s.split_once('e').unwrap_or((&s, "0"));
    let mantissa = if mantissa.contains('.') {
        mantissa.to_string()
    } else {
        format!("{mantissa}.0")
    };
    format!("{mantissa}E{exponent}")
}

fn pr_string_into(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\u{c}' => out.push_str("\\f"),
            '\u{8}' => out.push_str("\\b"),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `pr-str`: the readable form.
pub fn pr_str(v: &RValue) -> String {
    let mut out = String::new();
    pr_into(&mut out, v);
    out
}

fn pr_into(out: &mut String, v: &RValue) {
    match v {
        RValue::Nil => out.push_str("nil"),
        RValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        RValue::Long(n) => out.push_str(&n.to_string()),
        RValue::BigInt(n) => {
            out.push_str(&n.to_string());
            out.push('N');
        }
        RValue::Double(f) => out.push_str(&java_double(*f)),
        RValue::Str(s) => pr_string_into(out, s),
        RValue::Vector(items) => pr_seq(out, "[", items.iter(), "]"),
        RValue::Set(set) => pr_seq(out, "#{", set.iter().into_iter(), "}"),
        RValue::Map(map) => {
            out.push('{');
            for (i, (k, val)) in map.iter().into_iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                pr_into(out, k);
                out.push(' ');
                pr_into(out, val);
            }
            out.push('}');
        }
        RValue::DeferredError(_) => out.push_str("<deferred-error>"),
    }
}

fn pr_seq<'a>(out: &mut String, open: &str, items: impl Iterator<Item = &'a RValue>, close: &str) {
    out.push_str(open);
    for (i, item) in items.enumerate() {
        if i > 0 {
            out.push(' ');
        }
        pr_into(out, item);
    }
    out.push_str(close);
}

/// `str` of one value: strings as they are, `nil` as nothing, big
/// integers without `N`, collections in their readable form.
pub fn str_of(v: &RValue) -> VResult<String> {
    Ok(match v {
        RValue::Nil => String::new(),
        RValue::Str(s) => s.clone().to_string(),
        RValue::BigInt(n) => n.to_string(),
        other => pr_str(other),
    })
}

// ============================================================================
// The JSON boundary
// ============================================================================

/// JSON → value: object keys become string keys, inserted in code-point order (`serde_json`'s
/// map order), whole numbers become
/// longs (big integers when they don't fit), other numbers doubles, arrays vectors.
pub fn decode(v: &Value) -> VResult<RValue> {
    decode_with(v, true)
}

/// [`decode`] for a literal the compiler wrote: its doubles are doubles, never damaged integers.
pub fn decode_literal(v: &Value) -> VResult<RValue> {
    decode_with(v, false)
}

/// Owned JSON → value, moving strings out of `Value` and building `RMap`s in one pass.
pub fn decode_owned(v: Value) -> VResult<RValue> {
    decode_owned_with(v, true)
}

/// [`decode_owned`] for a literal the compiler wrote: its doubles are doubles, never damaged integers.
pub fn decode_literal_owned(v: Value) -> VResult<RValue> {
    decode_owned_with(v, false)
}

fn decode_owned_with(v: Value, from_input: bool) -> VResult<RValue> {
    Ok(match v {
        Value::Null => RValue::Nil,
        Value::Bool(b) => RValue::Bool(b),
        Value::Number(n) if from_input => decode_number(&n)?,
        Value::Number(n) => match (n.as_i64(), n.as_u64()) {
            (Some(i), _) => RValue::Long(i),
            (None, Some(u)) => RValue::BigInt(BigInt::from(u)),
            _ => RValue::Double(n.as_f64().unwrap_or(f64::NAN)),
        },
        Value::String(s) => RValue::Str(s.into()),
        Value::Array(items) => RValue::Vector(
            items
                .into_iter()
                .map(|i| decode_owned_with(i, from_input))
                .collect::<VResult<Vec<_>>>()?
                .into(),
        ),
        Value::Object(mut obj) => {
            if obj.len() == 2
                && obj.contains_key(CARRIED_JSON_KEY)
                && obj.contains_key(CARRIED_EXACT_KEY)
            {
                let exact = obj.remove(CARRIED_EXACT_KEY).expect("checked");
                return decode_exact_owned(exact);
            }
            let mut entries = Vec::with_capacity(obj.len());
            for (k, val) in obj {
                entries.push((
                    RKey(RValue::Str(k.into())),
                    decode_owned_with(val, from_input)?,
                ));
            }
            RValue::Map(RMap::from_unique(entries))
        }
    })
}

fn decode_with(v: &Value, from_input: bool) -> VResult<RValue> {
    Ok(match v {
        Value::Null => RValue::Nil,
        Value::Bool(b) => RValue::Bool(*b),
        Value::Number(n) if from_input => decode_number(n)?,
        Value::Number(n) => match (n.as_i64(), n.as_u64()) {
            (Some(i), _) => RValue::Long(i),
            (None, Some(u)) => RValue::BigInt(BigInt::from(u)),
            _ => RValue::Double(n.as_f64().unwrap_or(f64::NAN)),
        },
        Value::String(s) => RValue::Str(Rc::from(s.as_str())),
        Value::Array(items) => RValue::Vector(
            items
                .iter()
                .map(|i| decode_with(i, from_input))
                .collect::<VResult<Vec<_>>>()?
                .into(),
        ),
        Value::Object(obj) if carried_exact(v).is_some() => {
            decode_exact(carried_exact(v).expect("checked"))?
        }
        Value::Object(obj) => {
            let mut entries = Vec::with_capacity(obj.len());
            for (k, val) in obj {
                entries.push((
                    RKey(RValue::Str(Rc::from(k.as_str()))),
                    decode_with(val, from_input)?,
                ));
            }
            RValue::Map(RMap::from_unique(entries))
        }
    })
}

/// 2⁶³: the first magnitude a long cannot hold.
const LONG_LIMIT: f64 = 9_223_372_036_854_775_808.0;

fn decode_number(n: &Number) -> VResult<RValue> {
    if let Some(i) = n.as_i64() {
        return Ok(RValue::Long(i));
    }
    if let Some(u) = n.as_u64() {
        return Ok(RValue::BigInt(BigInt::from(u)));
    }
    match n.as_f64() {
        // The platform parses JSON without arbitrary precision: an integer beyond 64 bits arrives
        // as a double, already rounded. Such a double cannot be told from one written as a
        // double, and the integer it stood for is lost, so it is refused.
        Some(f) if f.fract() == 0.0 && f.abs() >= LONG_LIMIT => err(format!(
            "the number {} may be an integer too large to arrive intact (beyond 64 bits)",
            java_double(f)
        )),
        Some(f) => Ok(RValue::Double(f)),
        None => Ok(RValue::Nil),
    }
}

/// The JSON text of a map key: a string as it is, `nil` as `""`, anything else as `str` does.
fn key_text(k: &RValue) -> VResult<String> {
    Ok(match k {
        RValue::Str(s) => s.clone().to_string(),
        RValue::Nil => String::new(),
        other => str_of(other)?,
    })
}

/// The JSON text of a map key, borrowing when the key is already a string or `nil`.
fn key_text_cow(k: &RValue) -> VResult<Cow<'_, str>> {
    Ok(match k {
        RValue::Str(s) => Cow::Borrowed(&**s),
        RValue::Nil => Cow::Borrowed(""),
        other => Cow::Owned(str_of(other)?),
    })
}

/// Write `s` as a JSON string literal directly into `out`.
fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let esc = match b {
            b'"' => Some("\\\""),
            b'\\' => Some("\\\\"),
            0x08 => Some("\\b"),
            0x0c => Some("\\f"),
            b'\n' => Some("\\n"),
            b'\r' => Some("\\r"),
            b'\t' => Some("\\t"),
            0x00..=0x1f => {
                if start < i {
                    out.push_str(&s[start..i]);
                }
                let _ = write!(out, "\\u{b:04x}");
                start = i + 1;
                continue;
            }
            _ => None,
        };
        if let Some(esc) = esc {
            if start < i {
                out.push_str(&s[start..i]);
            }
            out.push_str(esc);
            start = i + 1;
        }
    }
    if start < s.len() {
        out.push_str(&s[start..]);
    }
    out.push('"');
}

/// Serialize `v` directly to JSON text without building an intermediate `serde_json::Value` tree.
pub fn encode_to_string(v: &RValue) -> VResult<String> {
    let mut out = String::new();
    encode_into(&mut out, v)?;
    Ok(out)
}

/// Serialize `v` directly into `out` as JSON text.
pub fn encode_into(out: &mut String, v: &RValue) -> VResult<()> {
    match v {
        RValue::Nil => out.push_str("null"),
        RValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        RValue::Long(n) => {
            let _ = write!(out, "{n}");
        }
        RValue::BigInt(n) => {
            if let Some(i) = n.to_i64() {
                let _ = write!(out, "{i}");
            } else if let Some(u) = n.to_u64() {
                let _ = write!(out, "{u}");
            } else {
                return err(format!(
                    "the integer {n} is too large to pass on as JSON here (beyond 64 bits)"
                ));
            }
        }
        RValue::Double(f) => match Number::from_f64(*f) {
            Some(n) => {
                let _ = write!(out, "{n}");
            }
            None => return err("NaN and infinity have no JSON form"),
        },
        RValue::Str(s) => push_json_str(out, s),
        RValue::Vector(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                encode_into(out, item)?;
            }
            out.push(']');
        }
        RValue::Set(set) => {
            out.push('[');
            let mut first = true;
            let mut failure = None;
            set.for_each(|item| {
                if failure.is_some() {
                    return;
                }
                if !first {
                    out.push(',');
                }
                first = false;
                if let Err(e) = encode_into(out, item) {
                    failure = Some(e);
                }
            });
            if let Some(e) = failure {
                return Err(e);
            }
            out.push(']');
        }
        RValue::Map(map) => {
            let mut pairs: Vec<(Cow<'_, str>, &RValue)> = Vec::with_capacity(map.len());
            let mut failure = None;
            map.for_each(|k, val| {
                if failure.is_some() {
                    return;
                }
                match key_text_cow(k) {
                    Ok(text) => pairs.push((text, val)),
                    Err(e) => failure = Some(e),
                }
            });
            if let Some(e) = failure {
                return Err(e);
            }
            pairs.sort_by(|(a, _), (b, _)| a.cmp(b));
            for w in pairs.windows(2) {
                if w[0].0 == w[1].0 {
                    return err(format!(
                        "two keys of this map both write the JSON key \"{}\"",
                        w[0].0
                    ));
                }
            }
            out.push('{');
            for (i, (k, val)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                push_json_str(out, k);
                out.push(':');
                encode_into(out, val)?;
            }
            out.push('}');
        }
        RValue::DeferredError(_) => {
            return err("a deferred error cannot be encoded as JSON");
        }
    }
    Ok(())
}

/// Value → JSON: sets as arrays, map keys as [`key_text`]. Two keys that write the same text are
/// refused rather than letting the last one win.
pub fn encode(v: &RValue) -> VResult<Value> {
    Ok(match v {
        RValue::Nil => Value::Null,
        RValue::Bool(b) => Value::Bool(*b),
        RValue::Long(n) => Value::from(*n),
        RValue::BigInt(n) => {
            if let Some(i) = n.to_i64() {
                Value::from(i)
            } else if let Some(u) = n.to_u64() {
                Value::from(u)
            } else {
                return err(format!(
                    "the integer {n} is too large to pass on as JSON here (beyond 64 bits)"
                ));
            }
        }
        RValue::Double(f) => match Number::from_f64(*f) {
            Some(n) => Value::Number(n),
            None => return err("NaN and infinity have no JSON form"),
        },
        RValue::Str(s) => Value::String(s.clone().to_string()),
        RValue::Vector(items) => Value::Array(items.iter().map(encode).collect::<VResult<_>>()?),
        RValue::Set(set) => {
            Value::Array(set.iter().into_iter().map(encode).collect::<VResult<_>>()?)
        }
        RValue::Map(map) => {
            let mut obj = Map::new();
            for (k, val) in map.iter() {
                let text = key_text(k)?;
                if obj.insert(text.clone(), encode(val)?).is_some() {
                    return err(format!(
                        "two keys of this map both write the JSON key \"{text}\""
                    ));
                }
            }
            Value::Object(obj)
        }
        RValue::DeferredError(_) => {
            return err("a deferred error cannot be encoded as JSON");
        }
    })
}

/// A big integer, narrowed to a long when it fits (results of mixed arithmetic stay big).
pub fn big(n: BigInt) -> RValue {
    RValue::BigInt(n)
}

/// `n` as an exact integer (a long or a big integer that fits), if it is one.
pub fn as_i64(v: &RValue) -> Option<i64> {
    match v {
        RValue::Long(n) => Some(*n),
        RValue::BigInt(n) => n.to_i64(),
        _ => None,
    }
}

/// A whole number as an `i64`, for a function that takes an instant or a count: an integer, or
/// a double with no fraction. A magnitude an `i64` cannot hold saturates, and is then out of
/// range for whatever takes it.
pub fn whole_i64(v: &RValue) -> Option<i64> {
    match v {
        RValue::Long(n) => Some(*n),
        RValue::BigInt(n) => {
            Some(
                n.to_i64()
                    .unwrap_or(if n.is_negative() { i64::MIN } else { i64::MAX }),
            )
        }
        RValue::Double(f) if f.is_finite() && f.fract() == 0.0 => Some(*f as i64),
        _ => None,
    }
}

pub fn is_integer(v: &RValue) -> bool {
    matches!(v, RValue::Long(_) | RValue::BigInt(_))
}

pub fn bigint_of(v: &RValue) -> Option<BigInt> {
    match v {
        RValue::Long(n) => Some(BigInt::from(*n)),
        RValue::BigInt(n) => Some(n.clone()),
        _ => None,
    }
}

/// Most decimal places `(math/round x places)` takes: a double holds about 15 significant
/// digits.
pub const MAX_ROUND_PLACES: i64 = 15;

/// `x` rounded to `places` decimal places, halves toward +inf as `(math/round x)` does. It
/// rounds the digits `x` prints as (its shortest exact form), so `1.005` to 2 places is `1.01`,
/// though the double nearest 1.005 is a little below it.
pub fn round_to_places(x: f64, places: u32) -> f64 {
    if !x.is_finite() {
        return x;
    }
    let text = format!("{}", x.abs());
    let (whole, frac) = text.split_once('.').unwrap_or((text.as_str(), ""));
    let places = places as usize;
    if frac.len() <= places {
        return x;
    }
    let mut kept: BigInt = format!("{whole}{}", &frac[..places])
        .parse()
        .expect("decimal digits");
    let next = frac.as_bytes()[places] - b'0';
    let rest = frac[places + 1..].bytes().any(|b| b != b'0');
    // Toward +inf: a positive half goes up, a negative half goes toward zero.
    if (x >= 0.0 && next >= 5) || (x < 0.0 && (next > 5 || (next == 5 && rest))) {
        kept += 1;
    }
    let magnitude: f64 = format!("{kept}e-{places}").parse().expect("a decimal");
    if x < 0.0 && magnitude != 0.0 {
        -magnitude
    } else {
        magnitude
    }
}

pub fn big_abs(n: &BigInt) -> BigInt {
    n.abs()
}

// ============================================================================
// Carrying a value between steps
// ============================================================================
//
// A value a workflow computes is handed from one compiled step to the next, and kept in
// checkpoints, as JSON. JSON has no sets, sorts an object's keys and has only string keys, so
// a value holding a set, or a map whose keys are out of that order or not strings, would come
// back different from what the step computed.
// [`carry`] writes such a value as a wrapper that also holds it exactly:
// `{"$runtara:exact": <exact>, "$runtara:json": <the JSON>}`. [`decode`] reads the exact form
// wherever it meets a wrapper; whatever reads plain JSON (a path into it, an agent's input, the
// run's output) reads the `"$runtara:json"` side, or [`plain`] strips the wrappers.

/// The key of a carried value's exact form.
pub const CARRIED_EXACT_KEY: &str = "$runtara:exact";
/// The key of a carried value's JSON form.
pub const CARRIED_JSON_KEY: &str = "$runtara:json";

/// The exact form, if `v` is a carried-value wrapper.
pub fn carried_exact(v: &Value) -> Option<&Value> {
    let obj = v.as_object()?;
    if obj.len() != 2 || !obj.contains_key(CARRIED_JSON_KEY) {
        return None;
    }
    obj.get(CARRIED_EXACT_KEY)
}

/// The JSON form, if `v` is a carried-value wrapper.
pub fn carried_json(v: &Value) -> Option<&Value> {
    carried_exact(v)?;
    v.get(CARRIED_JSON_KEY)
}

/// `v` as JSON to hand to the next step: its plain JSON when that decodes back to the same
/// value, else a wrapper that also holds it exactly.
pub fn carry(v: &RValue) -> VResult<Value> {
    let json = encode(v)?;
    if decode(&json).is_ok_and(|back| identical(&back, v)) {
        return Ok(json);
    }
    let mut wrapper = Map::new();
    wrapper.insert(CARRIED_EXACT_KEY.to_string(), encode_exact(v)?);
    wrapper.insert(CARRIED_JSON_KEY.to_string(), json);
    Ok(Value::Object(wrapper))
}

/// `v` with every carried-value wrapper replaced by its JSON form: what leaves the workflow.
pub fn plain(v: Value) -> Value {
    if let Some(json) = carried_json(&v) {
        return plain(json.clone());
    }
    match v {
        Value::Array(items) => Value::Array(items.into_iter().map(plain).collect()),
        Value::Object(obj) => Value::Object(obj.into_iter().map(|(k, x)| (k, plain(x))).collect()),
        other => other,
    }
}

/// The child a path segment names in a carried value: a wrapper again when the child needs
/// one. `None` when the segment names nothing.
pub fn carried_child(v: &Value, segment: &str) -> Option<Value> {
    let exact = decode_exact(carried_exact(v)?).ok()?;
    let child = match &exact {
        RValue::Map(map) => map
            .iter()
            .into_iter()
            .find(|(k, _)| key_text(k).is_ok_and(|t| t == segment))
            .map(|(_, x)| x.clone()),
        RValue::Vector(items) => items.get(segment.parse::<usize>().ok()?).cloned(),
        RValue::Set(set) => set
            .iter()
            .get(segment.parse::<usize>().ok()?)
            .map(|x| (*x).clone()),
        _ => None,
    }?;
    carry(&child).ok()
}

/// The elements of a carried collection (a vector or set), each carried; `None` when `v` is not
/// a carried collection.
pub fn carried_items(v: &Value) -> Option<Vec<Value>> {
    let items = match decode_exact(carried_exact(v)?).ok()? {
        RValue::Vector(items) => items,
        RValue::Set(set) => set.iter().into_iter().cloned().collect(),
        _ => return None,
    };
    items.iter().map(|i| carry(i).ok()).collect()
}

/// Whether `a` and `b` are the same value, collection kind and order included. Stricter than
/// `=` on collections; integers compare by value (a big integer that fits comes back a long).
fn identical(a: &RValue, b: &RValue) -> bool {
    use RValue::*;
    match (a, b) {
        (Nil, Nil) => true,
        (Bool(x), Bool(y)) => x == y,
        (Long(_) | BigInt(_), Long(_) | BigInt(_)) => equiv(a, b),
        (Double(x), Double(y)) => x.to_bits() == y.to_bits(),
        (Str(x), Str(y)) => x == y,
        (Vector(x), Vector(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| identical(p, q))
        }
        (Set(x), Set(y)) => {
            let (x, y) = (x.iter(), y.iter());
            x.len() == y.len() && x.iter().zip(&y).all(|(p, q)| identical(p, q))
        }
        (Map(x), Map(y)) => {
            let (xs, ys) = (x.iter(), y.iter());
            xs.len() == ys.len()
                && xs
                    .iter()
                    .zip(&ys)
                    .all(|((k1, v1), (k2, v2))| identical(k1, k2) && identical(v1, v2))
        }
        (DeferredError(x), DeferredError(y)) => identical(&x.error, &y.error),
        _ => false,
    }
}

/// A value's exact form. Strings, numbers, booleans and `nil` are their JSON; a vector is an
/// array; a set is `{"~s": [...]}` and a map `{"~m": [[k, v], ...]}` in insertion order. Only
/// what [`encode`] accepts is carried, so a number here always has a JSON form. A deferred
/// error has no form, and is refused, as [`encode_exact_to_string`] refuses it.
pub fn encode_exact(v: &RValue) -> VResult<Value> {
    let tagged = |tag: &str, x: Value| {
        let mut obj = Map::new();
        obj.insert(tag.to_string(), x);
        Value::Object(obj)
    };
    let all = |items: &RVector| -> VResult<Value> {
        Ok(Value::Array(
            items.iter().map(encode_exact).collect::<VResult<_>>()?,
        ))
    };
    Ok(match v {
        RValue::Nil => Value::Null,
        RValue::Bool(b) => Value::Bool(*b),
        RValue::Long(n) => Value::from(*n),
        RValue::BigInt(n) => tagged("~n", Value::String(n.to_string())),
        RValue::Double(f) => {
            if !f.is_finite() {
                Value::Null
            } else if f.fract() == 0.0 && f.abs() >= (1i64 << 53) as f64 {
                Number::from_f64(*f).map_or(Value::Null, |n| tagged("~f", Value::Number(n)))
            } else {
                Number::from_f64(*f).map_or(Value::Null, Value::Number)
            }
        }
        RValue::Str(s) => Value::String(s.clone().to_string()),
        RValue::Vector(items) => all(items)?,
        RValue::Set(set) => tagged(
            "~s",
            Value::Array(
                set.iter()
                    .into_iter()
                    .map(encode_exact)
                    .collect::<VResult<_>>()?,
            ),
        ),
        RValue::Map(map) => {
            let entries = map
                .iter()
                .into_iter()
                .map(|(k, x)| Ok(Value::Array(vec![encode_exact(k)?, encode_exact(x)?])))
                .collect::<VResult<_>>()?;
            let mut obj = Map::new();
            obj.insert("~m".to_string(), Value::Array(entries));
            Value::Object(obj)
        }
        RValue::DeferredError(_) => {
            return err("a deferred error (a future's failure not yet read) cannot be stored");
        }
    })
}

/// Serialize `v` directly to its exact JSON encoding without building an intermediate
/// `serde_json::Value` tree. A deferred error (a future's failure not yet read) has no form
/// to store: it is refused, never written as `null`, so that what is read back is never a
/// value in place of a failure.
pub fn encode_exact_to_string(v: &RValue) -> VResult<String> {
    let mut out = String::new();
    encode_exact_into(&mut out, v)?;
    Ok(out)
}

fn encode_exact_into(out: &mut String, v: &RValue) -> VResult<()> {
    match v {
        RValue::Nil => out.push_str("null"),
        RValue::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        RValue::Long(n) => {
            let _ = write!(out, "{n}");
        }
        RValue::BigInt(n) => {
            out.push_str("{\"~n\":\"");
            let _ = write!(out, "{n}");
            out.push_str("\"}");
        }
        RValue::Double(f) => {
            if !f.is_finite() {
                out.push_str("null");
            } else if f.fract() == 0.0 && f.abs() >= (1i64 << 53) as f64 {
                match Number::from_f64(*f) {
                    Some(n) => {
                        out.push_str("{\"~f\":");
                        let _ = write!(out, "{n}");
                        out.push('}');
                    }
                    None => out.push_str("null"),
                }
            } else {
                match Number::from_f64(*f) {
                    Some(n) => {
                        let _ = write!(out, "{n}");
                    }
                    None => out.push_str("null"),
                }
            }
        }
        RValue::Str(s) => push_json_str(out, s),
        RValue::Vector(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                encode_exact_into(out, item)?;
            }
            out.push(']');
        }
        RValue::Set(set) => {
            out.push_str("{\"~s\":[");
            let mut first = true;
            let mut result = Ok(());
            set.for_each(|item| {
                if result.is_err() {
                    return;
                }
                if !first {
                    out.push(',');
                }
                first = false;
                result = encode_exact_into(out, item);
            });
            result?;
            out.push_str("]}");
        }
        RValue::Map(map) => {
            out.push_str("{\"~m\":[");
            let mut first = true;
            let mut result = Ok(());
            map.for_each(|k, val| {
                if result.is_err() {
                    return;
                }
                if !first {
                    out.push(',');
                }
                first = false;
                out.push('[');
                result = encode_exact_into(out, k).and_then(|()| {
                    out.push(',');
                    encode_exact_into(out, val)
                });
                out.push(']');
            });
            result?;
            out.push_str("]}");
        }
        RValue::DeferredError(_) => {
            return err("a deferred error (a future's failure not yet read) cannot be stored");
        }
    }
    Ok(())
}

/// Owned exact-encoded JSON → value, moving strings and building collections in one pass.
pub fn decode_exact_owned(v: Value) -> VResult<RValue> {
    let items = |x: Value| -> VResult<Vec<RValue>> {
        let Value::Array(arr) = x else {
            return err("a carried sequence must be an array");
        };
        arr.into_iter().map(decode_exact_owned).collect()
    };
    Ok(match v {
        Value::Null => RValue::Nil,
        Value::Bool(b) => RValue::Bool(b),
        Value::Number(n) => decode_number(&n)?,
        Value::String(s) => RValue::Str(s.into()),
        Value::Array(arr) => RValue::Vector(
            arr.into_iter()
                .map(decode_exact_owned)
                .collect::<VResult<Vec<_>>>()?
                .into(),
        ),
        Value::Object(mut obj) => {
            if obj.len() == 1
                && let Some(Value::String(s)) = obj.get("~n")
            {
                let big = s
                    .parse::<BigInt>()
                    .map_err(|_| ValueError(format!("invalid carried bigint `{s}`")))?;
                return Ok(RValue::BigInt(big));
            }
            if obj.len() == 1
                && let Some(f) = obj.get("~f").and_then(Value::as_f64)
            {
                return Ok(RValue::Double(f));
            }
            if obj.len() == 1
                && let Some(entries) = obj.remove("~m")
            {
                let Value::Array(entries) = entries else {
                    return err("a carried map must be an array");
                };
                let len = entries.len();
                let mut pairs = Vec::with_capacity(len);
                for entry in entries {
                    let Value::Array(mut pair) = entry else {
                        return err("a carried map entry must be [key, value]");
                    };
                    if pair.len() != 2 {
                        return err("a carried map entry must be [key, value]");
                    }
                    let val = pair.pop().expect("len 2");
                    let key = pair.pop().expect("len 2");
                    pairs.push((decode_exact_owned(key)?, decode_exact_owned(val)?));
                }
                return Ok(RValue::Map(RMap::from_pairs(pairs, len)));
            }
            if obj.len() != 1 {
                return err(
                    "a carried object is a set (`~s`), a map (`~m`), a bigint (`~n`), or a float (`~f`)",
                );
            }
            let Some(x) = obj.remove("~s") else {
                return err(
                    "a carried object is a set (`~s`), a map (`~m`), a bigint (`~n`), or a float (`~f`)",
                );
            };
            let decoded = items(x)?;
            let len = decoded.len();
            RValue::Set(RSet::from_items(decoded, len))
        }
    })
}

/// The value [`encode_exact`] wrote.
pub fn decode_exact(v: &Value) -> VResult<RValue> {
    let items = |x: &Value| -> VResult<Vec<RValue>> {
        x.as_array()
            .ok_or_else(|| ValueError("a carried sequence must be an array".into()))?
            .iter()
            .map(decode_exact)
            .collect()
    };
    Ok(match v {
        Value::Null => RValue::Nil,
        Value::Bool(b) => RValue::Bool(*b),
        Value::Number(n) => decode_number(n)?,
        Value::String(s) => RValue::Str(Rc::from(s.as_str())),
        Value::Array(_) => RValue::Vector(items(v)?.into()),
        Value::Object(obj) => {
            if obj.len() == 1
                && let Some(s) = obj.get("~n").and_then(Value::as_str)
            {
                let big = s
                    .parse::<BigInt>()
                    .map_err(|_| ValueError(format!("invalid carried bigint `{s}`")))?;
                return Ok(RValue::BigInt(big));
            }
            if obj.len() == 1
                && let Some(f) = obj.get("~f").and_then(Value::as_f64)
            {
                return Ok(RValue::Double(f));
            }
            if obj.len() == 1
                && let Some(entries) = obj.get("~m")
            {
                let entries = entries
                    .as_array()
                    .ok_or_else(|| ValueError("a carried map must be an array".into()))?;
                let mut pairs = Vec::with_capacity(entries.len());
                for entry in entries {
                    let [k, x] = entry.as_array().map(Vec::as_slice).unwrap_or_default() else {
                        return err("a carried map entry must be [key, value]");
                    };
                    pairs.push((decode_exact(k)?, decode_exact(x)?));
                }
                let len = pairs.len();
                return Ok(RValue::Map(RMap::from_pairs(pairs, len)));
            }
            let Some(x) = obj.get("~s").filter(|_| obj.len() == 1) else {
                return err(
                    "a carried object is a set (`~s`), a map (`~m`), a bigint (`~n`), or a float (`~f`)",
                );
            };
            let decoded = items(x)?;
            let len = decoded.len();
            RValue::Set(RSet::from_items(decoded, len))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn long(n: i64) -> RValue {
        RValue::Long(n)
    }

    #[test]
    fn hashes_are_stable() {
        // The hashes of (hash 1) (hash "a") (hash 1.5)
        // (hash true) (hash [1 2]) (hash #{1 2}) (hash {"a" 1}) (hash -0.0)
        // (hash 12345678901234567890N) (hash "héllo👍") (hash nil).
        let kw = |s: &str| RValue::Str(s.to_string().into());
        let mut set = RSet::new();
        set.conj(long(1));
        set.conj(long(2));
        let mut map = RMap::new();
        map.assoc(kw("a"), long(1));
        let cases: [(RValue, i32); 11] = [
            (long(1), 1_392_991_556),
            (RValue::Str("a".into()), 1_455_541_201),
            (RValue::Double(1.5), 1_073_217_536),
            (RValue::Bool(true), 1231),
            (RValue::Vector(vec![long(1), long(2)].into()), 156_247_261),
            (RValue::Set(set), 460_223_544),
            (RValue::Map(map), -206_765_979),
            (RValue::Double(-0.0), 0),
            (
                RValue::BigInt("12345678901234567890".parse().unwrap()),
                -1_436_577_082,
            ),
            (RValue::Str("héllo👍".into()), 1_075_213_704),
            (RValue::Nil, 0),
        ];
        for (v, want) in cases {
            assert_eq!(hasheq(&v), want, "{}", pr_str(&v));
        }
    }

    #[test]
    fn sets_and_maps_iterate_in_insertion_order() {
        let mut set = RSet::new();
        for v in [long(3), long(1), long(2), long(1)] {
            set.conj(v);
        }
        let items: Vec<i64> = set.iter().into_iter().filter_map(as_i64).collect();
        assert_eq!(items, vec![3, 1, 2]);
        let mut map = RMap::new();
        for i in (0..12).rev() {
            map.assoc(long(i), long(i));
        }
        map.assoc(long(5), long(50));
        let keys: Vec<i64> = map
            .iter()
            .into_iter()
            .filter_map(|(k, _)| as_i64(k))
            .collect();
        assert_eq!(keys, (0..12).rev().collect::<Vec<_>>());
    }

    #[test]
    fn the_json_boundary_keeps_integers_exact_or_refuses() {
        // Up to 2^64 an integer arrives exactly (a big integer past the long range).
        let big: Value = serde_json::from_str("12345678901234567890").unwrap();
        assert_eq!(pr_str(&decode(&big).unwrap()), "12345678901234567890N");
        // Past it the platform's JSON parser has already rounded it to a double, which cannot be
        // told from a double: refused, not passed on changed.
        let damaged: Value = serde_json::from_str("123456789012345678901234567890").unwrap();
        assert!(decode(&damaged).is_err());
        // A literal the compiler wrote is a double, as written.
        assert_eq!(
            pr_str(&decode_literal(&damaged).unwrap()),
            "1.2345678901234568E29"
        );
        // Every double from 2^63 up is integral, so every one of them is refused; below, doubles
        // pass.
        assert!(decode(&serde_json::json!(1.5e300)).is_err());
        assert_eq!(
            pr_str(&decode(&serde_json::json!(1.5e18)).unwrap()),
            "1.5E18"
        );
    }

    #[test]
    fn doubles_print_as_java() {
        assert_eq!(java_double(1.0), "1.0");
        assert_eq!(java_double(1e20), "1.0E20");
        assert_eq!(java_double(1e-6), "1.0E-6");
        assert_eq!(java_double(0.001), "0.001");
        assert_eq!(java_double(1234567.5), "1234567.5");
        assert_eq!(java_double(1e7), "1.0E7");
        assert_eq!(java_double(9999999.0), "9999999.0");
        assert_eq!(java_double(1.2345678901234567e19), "1.2345678901234567E19");
        assert_eq!(java_double(-0.0), "-0.0");
    }

    #[test]
    fn a_carried_value_comes_back_as_it_was() {
        let kw = |s: &str| RValue::Str(s.to_string().into());
        let mut small = RMap::new();
        small.assoc(kw("z"), RValue::Long(1));
        small.assoc(RValue::Str("a".into()), kw("x/y"));
        let mut big = RMap::new();
        for i in 0..10 {
            big.assoc(kw(&format!("k{i}")), RValue::Long(i));
        }
        big.dissoc(&kw("k0"));
        big.dissoc(&kw("k1"));
        let mut set = RSet::new();
        for i in [3, 1, 2] {
            set.conj(RValue::Long(i));
        }
        for v in [
            RValue::Map(small),
            RValue::Map(big),
            RValue::Set(set),
            RValue::Vector(vec![RValue::Long(1)].into()),
            RValue::Vector(vec![kw("a")].into()),
            RValue::Vector(vec![RValue::Double(1.0), RValue::Long(1), RValue::Nil].into()),
            RValue::Set({
                let mut s = RSet::new();
                s.conj(RValue::BigInt(5.into()));
                s.conj(RValue::Double(-0.0));
                s
            }),
        ] {
            let carried = carry(&v).unwrap();
            assert!(identical(&decode(&carried).unwrap(), &v), "{carried}");
            let json = encode(&v).unwrap();
            assert_eq!(plain(carried), json);
        }
    }

    #[test]
    fn a_number_without_a_json_form_is_not_carried() {
        assert!(
            carry(&RValue::BigInt(
                "123456789012345678901234567890".parse().unwrap()
            ))
            .is_err()
        );
        assert!(carry(&RValue::Double(f64::NAN)).is_err());
    }

    #[test]
    fn plain_json_is_carried_as_it_is() {
        let v = decode(&serde_json::json!({"a": [1, 2.5, "x", null], "b": {"c": true}})).unwrap();
        let carried = carry(&v).unwrap();
        assert!(carried_exact(&carried).is_none(), "{carried}");
    }

    #[test]
    fn rmap_small_to_large_transition_preserves_sharing_and_get_str() {
        let mut small = RMap::from_pairs(
            [
                (RValue::Str("a".into()), long(1)),
                (RValue::Str("b".into()), long(2)),
                (RValue::Str("a".into()), long(10)),
            ],
            3,
        );
        assert_eq!(small.len(), 2);
        assert_eq!(small.get_str("a").and_then(as_i64), Some(10));
        assert_eq!(small.get_str("b").and_then(as_i64), Some(2));
        assert!(small.get_str("missing").is_none());

        // Clone while small (no HashMap index), then grow the clone past SMALL_MAP_LIMIT.
        let snapshot = small.clone();
        for i in 0..16 {
            small.assoc(RValue::Str(format!("k{i}").into()), long(i));
        }
        small.dissoc(&RValue::Str("b".into()));
        small.assoc(RValue::Str("a".into()), long(99));

        // Snapshot sees only its original entries in original order.
        assert_eq!(snapshot.len(), 2);
        assert_eq!(snapshot.get_str("a").and_then(as_i64), Some(10));
        assert_eq!(snapshot.get_str("b").and_then(as_i64), Some(2));
        assert!(snapshot.get_str("k0").is_none());

        // Grown map sees all updates and removals.
        assert_eq!(small.len(), 17);
        assert_eq!(small.get_str("a").and_then(as_i64), Some(99));
        assert!(small.get_str("b").is_none());
        assert_eq!(small.get_str("k15").and_then(as_i64), Some(15));

        let set = RSet::from_items([RValue::Str("x".into()), RValue::Str("y".into())], 2);
        assert!(set.contains_str("x"));
        assert!(!set.contains_str("z"));
    }

    #[test]
    fn streaming_encode_matches_value_encode() {
        let mut map = RMap::new();
        map.assoc(
            RValue::Str("escaped".into()),
            RValue::Str("a\"b\\c\n\r\t\x08\x0c\x01".into()),
        );
        map.assoc(RValue::Str("z".into()), RValue::Double(1.5));
        map.assoc(
            RValue::Str("a".into()),
            RValue::BigInt(BigInt::from(u64::MAX)),
        );
        let v = RValue::Map(map);
        assert_eq!(
            encode_to_string(&v).unwrap(),
            encode(&v).unwrap().to_string()
        );
        assert_eq!(
            encode_exact_to_string(&v).unwrap(),
            encode_exact(&v).unwrap().to_string()
        );
        let parsed: Value = serde_json::from_str(&encode_exact_to_string(&v).unwrap()).unwrap();
        assert!(identical(&decode_exact_owned(parsed).unwrap(), &v));

        // A future's failure not yet read has no form to store, at any depth: it is refused,
        // never written as `null`.
        let deferred = RValue::deferred(RValue::Str("boom".into()));
        let mut holding = RMap::new();
        holding.assoc(RValue::Str("k".into()), deferred.clone());
        for v in [
            deferred.clone(),
            RValue::Map(holding),
            RValue::Set(RSet::from_items(vec![long(1), deferred.clone()], 2)),
        ] {
            assert!(encode_exact_to_string(&v).is_err(), "{v:?}");
            assert!(encode_exact(&v).is_err(), "{v:?}");
        }
        // It is equal to itself, as its hash says, and its copies share whether it was raised.
        let RValue::DeferredError(shared) = deferred.clone() else {
            unreachable!()
        };
        assert_eq!(shared.id(), None);
        assert_eq!(shared.id_rc(), None);
        assert!(!shared.was_raised());
        shared.raise();
        assert!(matches!(&deferred, RValue::DeferredError(d) if d.was_raised()));
        assert!(equiv(&deferred, &deferred.clone()));
        assert_eq!(hasheq(&deferred), hasheq(&deferred.clone()));
        assert!(!equiv(
            &deferred,
            &RValue::deferred(RValue::Str("other".into()))
        ));

        let with_id = RValue::deferred_with_id("branch-1", RValue::Str("boom".into()));
        let RValue::DeferredError(id_d) = &with_id else {
            unreachable!()
        };
        assert_eq!(id_d.id(), Some("branch-1"));
        assert_eq!(id_d.id_rc().map(|s| s.as_ref()), Some("branch-1"));
        assert!(!id_d.was_raised());

        // Duplicate JSON keys (e.g. `1` and `"1"`) are refused identically.
        let mut colliding = RMap::new();
        colliding.assoc(long(1), long(10));
        colliding.assoc(RValue::Str("1".into()), long(20));
        let colliding = RValue::Map(colliding);
        assert_eq!(
            encode_to_string(&colliding).is_err(),
            encode(&colliding).is_err()
        );
    }

    #[test]
    fn a_path_reads_through_a_carried_value() {
        let mut inner = RSet::new();
        inner.conj(RValue::Long(1));
        let mut map = RMap::new();
        map.assoc(RValue::Str("z".into()), RValue::Set(inner));
        map.assoc(RValue::Str("a".into()), RValue::Long(2));
        let carried = carry(&RValue::Map(map)).unwrap();
        let z = carried_child(&carried, "z").unwrap();
        assert!(matches!(decode(&z).unwrap(), RValue::Set(_)), "{z}");
        assert_eq!(carried_child(&carried, "a").unwrap(), serde_json::json!(2));
        assert!(carried_child(&carried, "missing").is_none());
    }

    #[test]
    fn compare_numbers_is_exact_across_integers_bigints_and_doubles() {
        let huge = RValue::BigInt(BigInt::from(10u64).pow(400));
        let neg_huge = RValue::BigInt(-BigInt::from(10u64).pow(400));
        assert_eq!(
            compare_numbers(&huge, &RValue::Double(1.0)).unwrap(),
            Ordering::Greater
        );
        assert_eq!(
            compare_numbers(&RValue::Double(1.0), &huge).unwrap(),
            Ordering::Less
        );
        assert_eq!(
            compare_numbers(&neg_huge, &RValue::Double(1.0)).unwrap(),
            Ordering::Less
        );
        assert_eq!(
            compare_numbers(
                &RValue::Long(9_007_199_254_740_993),
                &RValue::Double(9_007_199_254_740_992.0)
            )
            .unwrap(),
            Ordering::Greater
        );
        assert_eq!(
            compare_numbers(&RValue::Long(0), &RValue::Double(-0.5)).unwrap(),
            Ordering::Greater
        );
        assert_eq!(
            compare_numbers(&RValue::Long(-1), &RValue::Double(-1.5)).unwrap(),
            Ordering::Greater
        );
        assert_eq!(
            compare_numbers(&RValue::Long(-2), &RValue::Double(-1.5)).unwrap(),
            Ordering::Less
        );
        assert_eq!(
            compare_numbers(&RValue::Long(0), &RValue::Double(-0.0)).unwrap(),
            Ordering::Equal
        );
    }

    #[test]
    fn decode_exact_rejects_carried_map_with_extra_keys() {
        let bad = serde_json::json!({"~m": [], "extra": 1});
        assert!(decode_exact(&bad).is_err());
        assert!(decode_exact_owned(bad).is_err());
    }
}

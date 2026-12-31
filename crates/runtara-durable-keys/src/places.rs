// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The key of a place, from a program's tables: the frames of the steps around it.
//!
//! Like [`codec`](crate::codec), this module is verified: Aeneas translates it to Lean
//! (`proofs/`), where it is proved that tables [`check_tables`] passes give every place a key
//! of its own. So it is written in the Rust Aeneas reads. [`crate::group_key`] and
//! [`crate::site_key`] are this module's, with the step ID rule and the record kinds checked
//! around it.

// `?` and `vec![]` go through a trait and a macro Aeneas does not model, and `is_empty` on a
// vector Aeneas has proved empty is translated to Lean that does not type-check.
#![allow(
    clippy::question_mark,
    clippy::vec_init_then_push,
    clippy::len_zero,
    clippy::redundant_pattern_matching
)]

use crate::codec::{RawFrame, RawKey, RawRecord, is_id_byte};

/// What an entry of a path is.
pub enum RawEntry {
    /// A loop or a mapping form, counted by this group.
    Pass(u32),
    /// A body of a parallel form.
    Branch,
}

pub struct RawGroup {
    pub step_id: Vec<u8>,
    pub parent: Option<u32>,
    pub path: Vec<RawEntry>,
}

pub struct RawSite {
    pub group: Option<u32>,
    pub ordinal: u32,
    pub path: Vec<RawEntry>,
}

/// A program's tables: group `i` is `groups[i]`, site `i` is `sites[i]`.
pub struct RawTables {
    pub groups: Vec<RawGroup>,
    pub sites: Vec<RawSite>,
}

/// Why the tables do not describe a place.
pub enum PlaceError {
    /// A group the tables do not have.
    NoGroup,
    /// A group inside itself.
    Cycle,
    /// A site the tables do not have.
    NoSite,
    /// A path that does not nest as the tables say paths nest.
    Nesting,
    /// A path with more or fewer entries than its place.
    PathLength,
    /// An effect's record, asked of a group.
    EffectRecord,
}

/// The groups around `innermost`, outermost first, ending with it; none outside every group.
pub fn chain(tables: &RawTables, innermost: Option<u32>) -> Result<Vec<u32>, PlaceError> {
    let n = tables.groups.len();
    // innermost first
    let mut up: Vec<u32> = Vec::new();
    let mut at = innermost;
    // 0: walking, 1: done, 2: no such group, 3: a cycle
    let mut status: u8 = 0;
    while status == 0 {
        match at {
            None => status = 1,
            Some(id) => {
                if id as usize >= n {
                    status = 2;
                } else if up.len() >= n {
                    status = 3;
                } else {
                    up.push(id);
                    at = tables.groups[id as usize].parent;
                }
            }
        }
    }
    if status == 2 {
        return Err(PlaceError::NoGroup);
    }
    if status == 3 {
        return Err(PlaceError::Cycle);
    }
    let mut down: Vec<u32> = Vec::new();
    let mut i = up.len();
    while i > 0 {
        i -= 1;
        down.push(up[i]);
    }
    Ok(down)
}

pub fn same_entry(a: &RawEntry, b: &RawEntry) -> bool {
    match a {
        RawEntry::Pass(x) => match b {
            RawEntry::Pass(y) => *x == *y,
            RawEntry::Branch => false,
        },
        RawEntry::Branch => match b {
            RawEntry::Pass(_) => false,
            RawEntry::Branch => true,
        },
    }
}

/// Whether `entries` are `base`'s, then passes of `owner`, then, where `branch`, at most one
/// [`RawEntry::Branch`] at the end.
pub fn extends(entries: &[RawEntry], base: &[RawEntry], owner: Option<u32>, branch: bool) -> bool {
    if entries.len() < base.len() {
        return false;
    }
    let mut ok = true;
    let mut i = 0;
    while ok && i < entries.len() {
        if i < base.len() {
            ok = same_entry(&entries[i], &base[i]);
        } else if is_branch(&entries[i]) {
            ok = branch && i + 1 == entries.len();
        } else {
            ok = is_pass_of_owner(&entries[i], owner);
        }
        i += 1;
    }
    ok
}

/// Whether the groups of `chain` nest: each one's path is its parent's, then passes of the
/// parent's loops, then at most the parallel body it is the step of.
pub fn nests(tables: &RawTables, chain: &[u32]) -> bool {
    let empty: Vec<RawEntry> = Vec::new();
    let mut ok = true;
    let mut i = 0;
    while ok && i < chain.len() {
        let group = &tables.groups[chain[i] as usize];
        if i == 0 {
            ok = extends(&group.path, &empty, None, true);
        } else {
            let parent = chain[i - 1];
            ok = extends(
                &group.path,
                &tables.groups[parent as usize].path,
                Some(parent),
                true,
            );
        }
        i += 1;
    }
    ok
}

pub fn is_branch(entry: &RawEntry) -> bool {
    match entry {
        RawEntry::Pass(_) => false,
        RawEntry::Branch => true,
    }
}

/// Whether `entry` is a pass of `owner`: none is, where `owner` is no group.
pub fn is_pass_of_owner(entry: &RawEntry, owner: Option<u32>) -> bool {
    match owner {
        Some(w) => is_pass_of(entry, w),
        None => false,
    }
}

pub fn is_pass_of(entry: &RawEntry, group: u32) -> bool {
    match entry {
        RawEntry::Pass(o) => *o == group,
        RawEntry::Branch => false,
    }
}

/// The frames of `chain` at `path`, whose entries are `entries`: for each group, its step ID
/// and the path's numbers at the entries it counts. `path` has `entries`' length.
pub fn frames(
    tables: &RawTables,
    chain: &[u32],
    path: &[u32],
    entries: &[RawEntry],
) -> Vec<RawFrame> {
    let mut frames: Vec<RawFrame> = Vec::new();
    let mut c = 0;
    while c < chain.len() {
        let id = chain[c];
        let mut passes: Vec<u32> = Vec::new();
        let mut j = 0;
        while j < entries.len() {
            if is_pass_of(&entries[j], id) {
                passes.push(path[j]);
            }
            j += 1;
        }
        frames.push(RawFrame {
            step_id: tables.groups[id as usize].step_id.clone(),
            passes,
        });
        c += 1;
    }
    frames
}

/// Like [`frames`], appending `item` to the innermost frame's passes.
pub fn frames_with_item(
    tables: &RawTables,
    chain: &[u32],
    path: &[u32],
    entries: &[RawEntry],
    item: u32,
) -> Vec<RawFrame> {
    let mut fs: Vec<RawFrame> = Vec::new();
    let mut c = 0;
    while c < chain.len() {
        let id = chain[c];
        let mut passes: Vec<u32> = Vec::new();
        let mut j = 0;
        while j < entries.len() {
            if is_pass_of(&entries[j], id) {
                passes.push(path[j]);
            }
            j += 1;
        }
        if c + 1 == chain.len() {
            passes.push(item);
        }
        fs.push(RawFrame {
            step_id: tables.groups[id as usize].step_id.clone(),
            passes,
        });
        c += 1;
    }
    fs
}

/// Whether `record` is an effect's outcome, `e`: a site's record only.
pub fn is_effect(record: &Option<RawRecord>) -> bool {
    match record {
        Some(r) => r.letters.len() == 1 && r.letters[0] == b'e',
        None => false,
    }
}

/// The key of group `group` at `path`: its step's result, or `record` of that step.
pub fn group_key(
    tables: &RawTables,
    group: u32,
    path: &[u32],
    record: Option<RawRecord>,
) -> Result<RawKey, PlaceError> {
    if is_effect(&record) {
        return Err(PlaceError::EffectRecord);
    }
    let ch = match chain(tables, Some(group)) {
        Ok(ch) => ch,
        Err(e) => return Err(e),
    };
    if !nests(tables, &ch) {
        return Err(PlaceError::Nesting);
    }
    let entries = &tables.groups[group as usize].path;
    if path.len() != entries.len() {
        return Err(PlaceError::PathLength);
    }
    Ok(RawKey {
        frames: frames(tables, &ch, path, entries),
        record,
    })
}

/// The key of `record` of the run itself: no frames. An effect's outcome is a site's record,
/// not the run's: [`site_key`].
pub fn run_key(record: RawRecord) -> Result<RawKey, PlaceError> {
    let record = Some(record);
    if is_effect(&record) {
        return Err(PlaceError::EffectRecord);
    }
    Ok(RawKey {
        frames: Vec::new(),
        record,
    })
}

/// The pair key (`_c`) of a branch: the run itself (`group = None`), a step (`group = Some(g),
/// item = None`), or an overlapping mapping item (`group = Some(g), item = Some(idx)`).
pub fn pair_key(
    tables: &RawTables,
    group: Option<u32>,
    path: &[u32],
    item: Option<u32>,
) -> Result<RawKey, PlaceError> {
    match group {
        None => {
            if path.len() != 0 {
                return Err(PlaceError::PathLength);
            }
            match item {
                Some(_) => Err(PlaceError::Nesting),
                None => {
                    let mut letters: Vec<u8> = Vec::new();
                    letters.push(b'c');
                    Ok(RawKey {
                        frames: Vec::new(),
                        record: Some(RawRecord {
                            letters,
                            number: None,
                        }),
                    })
                }
            }
        }
        Some(g) => {
            let ch = match chain(tables, Some(g)) {
                Ok(ch) => ch,
                Err(e) => return Err(e),
            };
            if !nests(tables, &ch) {
                return Err(PlaceError::Nesting);
            }
            let entries = &tables.groups[g as usize].path;
            if path.len() != entries.len() {
                return Err(PlaceError::PathLength);
            }
            let fs = match item {
                None => frames(tables, &ch, path, entries),
                Some(idx) => frames_with_item(tables, &ch, path, entries, idx),
            };
            let mut letters: Vec<u8> = Vec::new();
            letters.push(b'c');
            Ok(RawKey {
                frames: fs,
                record: Some(RawRecord {
                    letters,
                    number: None,
                }),
            })
        }
    }
}

/// The key of site `site`'s outcome at `path`: the record `e<ordinal>`.
pub fn site_key(tables: &RawTables, site: u32, path: &[u32]) -> Result<RawKey, PlaceError> {
    if site as usize >= tables.sites.len() {
        return Err(PlaceError::NoSite);
    }
    let s = &tables.sites[site as usize];
    let ch = match chain(tables, s.group) {
        Ok(ch) => ch,
        Err(e) => return Err(e),
    };
    if !nests(tables, &ch) {
        return Err(PlaceError::Nesting);
    }
    let empty: Vec<RawEntry> = Vec::new();
    let fits = match s.group {
        Some(g) => extends(&s.path, &tables.groups[g as usize].path, s.group, false),
        None => extends(&s.path, &empty, None, false),
    };
    if !fits {
        return Err(PlaceError::Nesting);
    }
    if path.len() != s.path.len() {
        return Err(PlaceError::PathLength);
    }
    let mut letters: Vec<u8> = Vec::new();
    letters.push(b'e');
    Ok(RawKey {
        frames: frames(tables, &ch, path, &s.path),
        record: Some(RawRecord {
            letters,
            number: Some(s.ordinal),
        }),
    })
}

/// Whether `id` is a step ID: 1 to 64 of `a-z`, `0-9` and `-`.
pub fn valid_step_id(id: &[u8]) -> bool {
    if id.len() == 0 || id.len() > 64 {
        return false;
    }
    let mut ok = true;
    let mut i = 0;
    while ok && i < id.len() {
        ok = is_id_byte(id[i]);
        i += 1;
    }
    ok
}

pub fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut same = true;
    let mut i = 0;
    while same && i < a.len() {
        same = a[i] == b[i];
        i += 1;
    }
    same
}

pub fn same_parent(a: Option<u32>, b: Option<u32>) -> bool {
    match a {
        Some(x) => match b {
            Some(y) => x == y,
            None => false,
        },
        None => match b {
            Some(_) => false,
            None => true,
        },
    }
}

/// Whether group `g`'s place is described: its chain exists and nests, and its step ID is one.
pub fn group_ok(tables: &RawTables, g: u32) -> bool {
    match chain(tables, Some(g)) {
        Ok(ch) => nests(tables, &ch) && valid_step_id(&tables.groups[g as usize].step_id),
        Err(_) => false,
    }
}

/// Whether site `s`'s place is described: its group's chain exists and nests, and its path is
/// its group's, then passes of its group's loops.
pub fn site_ok(tables: &RawTables, s: u32) -> bool {
    let site = &tables.sites[s as usize];
    let empty: Vec<RawEntry> = Vec::new();
    match chain(tables, site.group) {
        Ok(ch) => {
            nests(tables, &ch)
                && match site.group {
                    Some(g) => extends(
                        &site.path,
                        &tables.groups[g as usize].path,
                        site.group,
                        false,
                    ),
                    None => extends(&site.path, &empty, None, false),
                }
        }
        Err(_) => false,
    }
}

/// Whether the tables give every place a key of its own: every group's and site's place is
/// described, steps directly inside one group (or outside every group) have distinct IDs, and
/// sites inside one group (or outside every group) distinct ordinals.
pub fn check_tables(tables: &RawTables) -> bool {
    let n = tables.groups.len();
    let m = tables.sites.len();
    if n > u32::MAX as usize || m > u32::MAX as usize {
        return false;
    }
    let mut ok = true;
    let mut a = 0;
    while ok && a < n {
        ok = group_ok(tables, a as u32);
        let mut b = 0;
        while ok && b < a {
            ok = !(same_parent(tables.groups[a].parent, tables.groups[b].parent)
                && same_bytes(&tables.groups[a].step_id, &tables.groups[b].step_id));
            b += 1;
        }
        a += 1;
    }
    let mut a = 0;
    while ok && a < m {
        ok = site_ok(tables, a as u32);
        let mut b = 0;
        while ok && b < a {
            ok = !(same_parent(tables.sites[a].group, tables.sites[b].group)
                && tables.sites[a].ordinal == tables.sites[b].ordinal);
            b += 1;
        }
        a += 1;
    }
    ok
}

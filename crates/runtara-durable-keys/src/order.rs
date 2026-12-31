// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Program-derived partial order on durability keys.
//!
//! Keys name steps by ID, so execution order comes from the program's static tables
//! ([`OrderTables`]): each group and site carries a unified `seq_rank` within its parent,
//! and each loop or mapping pass level carries a [`PassMode`] (`Sequential`, `Concurrent`, or
//! `Chunked(limit)`). [`compare`] partitions pairs of keys into `Equal`, `Ancestor` /
//! `Descendant`, `Before` / `After`, and `Concurrent`.

use crate::{Key, Kind, Record};

/// Concurrency mode of a loop or mapping form pass level counted by a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PassMode {
    /// Sequential loop or mapping form: earlier pass indices come before later ones.
    Sequential,
    /// Unbounded concurrent mapping form: distinct pass indices are concurrent.
    Concurrent,
    /// Bounded concurrent mapping form (`:parallelism L`): items in the same chunk
    /// (`p / L`) are concurrent, while earlier chunks come before later chunks.
    Chunked(u32),
}

/// Three-way structural and causal ordering between two durability keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyOrd {
    /// Same path and same record (or both step outcomes at the same path).
    Equal,
    /// First key's path is strictly an ancestor of the second key's path.
    Ancestor,
    /// First key's path is strictly a descendant of the second key's path.
    Descendant,
    /// Strictly earlier in program execution order.
    Before,
    /// Strictly later in program execution order.
    After,
    /// Unordered / split across concurrent branches or host records.
    Concurrent,
}

impl KeyOrd {
    /// Reverse the direction of an ordering (`Before` <-> `After`, `Ancestor` <-> `Descendant`).
    #[must_use]
    pub const fn flip(self) -> Self {
        match self {
            Self::Equal => Self::Equal,
            Self::Ancestor => Self::Descendant,
            Self::Descendant => Self::Ancestor,
            Self::Before => Self::After,
            Self::After => Self::Before,
            Self::Concurrent => Self::Concurrent,
        }
    }
}

/// Ordering metadata for one pass level counted by a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OrderPass {
    pub mode: PassMode,
    pub seq_rank: u32,
}

/// Ordering metadata for a step group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderGroup {
    pub step_id: String,
    pub parent: Option<u32>,
    pub seq_rank: u32,
    pub passes: Vec<OrderPass>,
}

/// Ordering metadata for an effect site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderSite {
    pub group: Option<u32>,
    pub ordinal: u32,
    pub seq_rank: u32,
}

/// Static program tables required by [`compare`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OrderTables {
    pub groups: Vec<OrderGroup>,
    pub sites: Vec<OrderSite>,
}

fn find_group(tables: &OrderTables, parent: Option<u32>, step_id: &str) -> Option<u32> {
    tables
        .groups
        .iter()
        .position(|g| g.parent == parent && g.step_id == step_id)
        .map(|i| i as u32)
}

fn find_site(tables: &OrderTables, group: Option<u32>, ordinal: u32) -> Option<&OrderSite> {
    tables
        .sites
        .iter()
        .find(|s| s.group == group && s.ordinal == ordinal)
}

fn compare_rank(r_a: u32, r_b: u32) -> KeyOrd {
    if r_a < r_b {
        KeyOrd::Before
    } else if r_b < r_a {
        KeyOrd::After
    } else {
        KeyOrd::Concurrent
    }
}

fn compare_pass(mode: PassMode, p_a: u32, p_b: u32) -> KeyOrd {
    if p_a == p_b {
        return KeyOrd::Equal;
    }
    match mode {
        PassMode::Sequential => {
            if p_a < p_b {
                KeyOrd::Before
            } else {
                KeyOrd::After
            }
        }
        PassMode::Concurrent => KeyOrd::Concurrent,
        PassMode::Chunked(limit) => {
            let l = limit.max(1);
            let c_a = p_a / l;
            let c_b = p_b / l;
            if c_a == c_b {
                KeyOrd::Concurrent
            } else if c_a < c_b {
                KeyOrd::Before
            } else {
                KeyOrd::After
            }
        }
    }
}

fn compare_pass_vs_record(
    pass_seq_rank: u32,
    rec: Option<Record>,
    parent: Option<u32>,
    tables: &OrderTables,
) -> KeyOrd {
    match rec {
        None => KeyOrd::Descendant,
        Some(r) => match r.kind() {
            Kind::Capture => KeyOrd::Descendant,
            Kind::Effect => {
                let Some(ord) = r.number() else {
                    return KeyOrd::Concurrent;
                };
                let Some(site) = find_site(tables, parent, ord) else {
                    return KeyOrd::Concurrent;
                };
                compare_rank(pass_seq_rank, site.seq_rank)
            }
            _ => KeyOrd::Concurrent,
        },
    }
}

fn compare_child_vs_record(
    child_group: u32,
    rec: Option<Record>,
    parent: Option<u32>,
    tables: &OrderTables,
) -> KeyOrd {
    match rec {
        None => KeyOrd::Descendant,
        Some(r) => match r.kind() {
            Kind::Capture => KeyOrd::Descendant,
            Kind::Effect => {
                let Some(ord) = r.number() else {
                    return KeyOrd::Concurrent;
                };
                let Some(site) = find_site(tables, parent, ord) else {
                    return KeyOrd::Concurrent;
                };
                compare_rank(tables.groups[child_group as usize].seq_rank, site.seq_rank)
            }
            _ => KeyOrd::Concurrent,
        },
    }
}

fn compare_record(
    ra: Option<Record>,
    rb: Option<Record>,
    parent: Option<u32>,
    tables: &OrderTables,
) -> KeyOrd {
    if ra == rb {
        return KeyOrd::Equal;
    }
    match (ra, rb) {
        (None, None) => KeyOrd::Equal,
        (Some(_), None) => KeyOrd::Before,
        (None, Some(_)) => KeyOrd::After,
        (Some(a), Some(b)) => match (a.kind(), b.kind()) {
            (Kind::Capture, Kind::Capture) => KeyOrd::Equal,
            (Kind::Capture, _) => KeyOrd::Before,
            (_, Kind::Capture) => KeyOrd::After,
            (Kind::Effect, Kind::Effect) => {
                let (Some(ord_a), Some(ord_b)) = (a.number(), b.number()) else {
                    return KeyOrd::Concurrent;
                };
                let (Some(sa), Some(sb)) = (
                    find_site(tables, parent, ord_a),
                    find_site(tables, parent, ord_b),
                ) else {
                    return KeyOrd::Concurrent;
                };
                compare_rank(sa.seq_rank, sb.seq_rank)
            }
            _ => KeyOrd::Concurrent,
        },
    }
}

/// Compare two durability keys according to the program's static ordering tables.
pub fn compare(a: &Key, b: &Key, tables: &OrderTables) -> KeyOrd {
    if a == b {
        return KeyOrd::Equal;
    }
    let fa = a.frames();
    let fb = b.frames();
    let mut i = 0;
    let mut current_parent: Option<u32> = None;

    loop {
        match (fa.get(i), fb.get(i)) {
            (None, None) => {
                return compare_record(a.record(), b.record(), current_parent, tables);
            }
            (Some(frame_a), None) => {
                let Some(g_a) = find_group(tables, current_parent, frame_a.step_id()) else {
                    return KeyOrd::Concurrent;
                };
                return compare_child_vs_record(g_a, b.record(), current_parent, tables);
            }
            (None, Some(frame_b)) => {
                let Some(g_b) = find_group(tables, current_parent, frame_b.step_id()) else {
                    return KeyOrd::Concurrent;
                };
                return compare_child_vs_record(g_b, a.record(), current_parent, tables).flip();
            }
            (Some(frame_a), Some(frame_b)) => {
                if frame_a.step_id() != frame_b.step_id() {
                    let (Some(g_a), Some(g_b)) = (
                        find_group(tables, current_parent, frame_a.step_id()),
                        find_group(tables, current_parent, frame_b.step_id()),
                    ) else {
                        return KeyOrd::Concurrent;
                    };
                    return compare_rank(
                        tables.groups[g_a as usize].seq_rank,
                        tables.groups[g_b as usize].seq_rank,
                    );
                }
                let Some(g) = find_group(tables, current_parent, frame_a.step_id()) else {
                    return KeyOrd::Concurrent;
                };
                let pa = frame_a.passes();
                let pb = frame_b.passes();
                let group = &tables.groups[g as usize];
                let mut k = 0;
                loop {
                    match (pa.get(k), pb.get(k)) {
                        (Some(&p_a), Some(&p_b)) => {
                            if p_a != p_b {
                                let Some(pass_spec) = group.passes.get(k) else {
                                    return KeyOrd::Concurrent;
                                };
                                return compare_pass(pass_spec.mode, p_a, p_b);
                            }
                            k += 1;
                        }
                        (Some(_), None) => {
                            let Some(pass_spec) = group.passes.get(k) else {
                                return KeyOrd::Concurrent;
                            };
                            if let Some(child_b) = fb.get(i + 1) {
                                let Some(g_b) = find_group(tables, Some(g), child_b.step_id())
                                else {
                                    return KeyOrd::Concurrent;
                                };
                                return compare_rank(
                                    pass_spec.seq_rank,
                                    tables.groups[g_b as usize].seq_rank,
                                );
                            } else {
                                return compare_pass_vs_record(
                                    pass_spec.seq_rank,
                                    b.record(),
                                    Some(g),
                                    tables,
                                );
                            }
                        }
                        (None, Some(_)) => {
                            let Some(pass_spec) = group.passes.get(k) else {
                                return KeyOrd::Concurrent;
                            };
                            if let Some(child_a) = fa.get(i + 1) {
                                let Some(g_a) = find_group(tables, Some(g), child_a.step_id())
                                else {
                                    return KeyOrd::Concurrent;
                                };
                                return compare_rank(
                                    pass_spec.seq_rank,
                                    tables.groups[g_a as usize].seq_rank,
                                )
                                .flip();
                            } else {
                                return compare_pass_vs_record(
                                    pass_spec.seq_rank,
                                    a.record(),
                                    Some(g),
                                    tables,
                                )
                                .flip();
                            }
                        }
                        (None, None) => break,
                    }
                }
                current_parent = Some(g);
                i += 1;
            }
        }
    }
}

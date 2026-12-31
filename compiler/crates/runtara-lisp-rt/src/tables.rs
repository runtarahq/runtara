// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The site, group and fail tables: what is known about each effect site, each group and
//! each `fail` the author wrote before a program runs.
//!
//! A plug is built before any program exists, so it cannot hold a program's ids. The compiler
//! writes the tables into the program as JSON, the program hands them to the runtime when it
//! starts, and a plug reads an entry by the id its hook was called with ([`site`],
//! [`group`], [`fail`]).
//!
//! The tables also hold what the embedder had the program carry to its own runtime module
//! ([`carried`]): a text the compiler was given and does not read.

#[cfg(not(target_arch = "wasm32"))]
use std::cell::RefCell;
#[cfg(target_arch = "wasm32")]
use std::cell::UnsafeCell;
use std::collections::BTreeMap;

use serde_json::Value;

pub use runtara_durable_keys::{Entry, PassMode};

/// Ordering metadata for one pass level counted by a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OrderPassSpec {
    pub mode: PassMode,
    pub seq_rank: u32,
}

/// Capturable state metadata for one branch state `pc`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StateMeta {
    pub open_groups: Vec<u32>,
    pub deadline_depth: u32,
}

/// Static metadata for a compiled branch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchMeta {
    pub group: Option<u32>,
    pub is_each_item: bool,
    pub num_states: u32,
    /// Sparse map from capturable `pc` to `(open_groups, deadline_depth)`.
    pub states: BTreeMap<u32, StateMeta>,
}

/// An input an effect's declaration requires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequiredInput {
    pub name: String,
    /// The declared type's name, or `any`.
    pub data_type: String,
}

/// What is known of an effect site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    /// The effect called, `namespace/member`.
    pub effect: String,
    /// The innermost group the site is in.
    pub group: Option<u32>,
    /// The site's 0-based ordinal within `group`, used for its `_e<ordinal>` durability key.
    pub ordinal: u32,
    /// What each entry of the site's path is, outermost first: its group's path, then a
    /// pass of the group's loop for each loop around the site inside the group.
    pub path: Vec<Entry>,
    /// The inputs the call must give, checked just before the call.
    pub required: Vec<RequiredInput>,
    /// Execution-order rank within `group` (shared with sibling groups and pass levels).
    pub seq_rank: u32,
}

/// Where a step's ID came from. It says how the ID was made, not whether the step has a name
/// to show: that is the step's `name`, its `:name`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IdFrom {
    /// A name the author gave: the step's `:id`, or the name it is bound to.
    Name,
    /// What the step does: a call is named after its effect, a loop `while`, a mapping form
    /// `split`. An edit that adds or removes a step doing the same can make two steps want
    /// one such ID.
    Derived,
}

impl IdFrom {
    /// The name in the tables and the description: `name` or `derived`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Derived => "derived",
        }
    }

    /// The value of [`as_str`](Self::as_str).
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "name" => Some(Self::Name),
            "derived" => Some(Self::Derived),
            _ => None,
        }
    }
}

/// What is known of a group: the step it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub step_id: String,
    /// The form the step was written as: `Agent`, `Delay`, and so on.
    pub kind: String,
    /// The primary effect this step calls (`namespace/member`), when the step is a call of an
    /// effect. `None` for composite control-flow steps (`Loop`, `Each`).
    pub effect: Option<String>,
    pub name: Option<String>,
    /// What each entry of the group's path is, outermost first: a pass of the group around
    /// the loop or mapping form that counts it, or a parallel body, which the group is the
    /// step of where it is the last entry.
    pub path: Vec<Entry>,
    /// The group this one is directly inside: the step whose recorded outcome stands for
    /// this one's as well. `None` for a group no other is around.
    pub parent: Option<u32>,
    /// Where the step ID came from.
    pub id_from: IdFrom,
    /// Whether any downstream expression reads this step's value (conservative: `true` if
    /// bound to any referenced local, destructured, or in a used tail/argument position).
    pub result_used: bool,
    /// Whether an enclosing `GExpr::Group` has an error handler (`try` or custom form handler).
    pub caught: bool,
    /// Execution-order rank within `parent` (shared by sibling `Parallel` bodies).
    pub seq_rank: u32,
    /// Concurrency mode and rank for each pass level counted by this group.
    pub pass_modes: Vec<OrderPassSpec>,
}

/// What is known of a `fail` the author wrote. It is no step and has no key: nothing records
/// it, and a plug is only told it ran ([`crate::hook::Hook::fail`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fail {
    /// The `fail`'s id, as a canvas has it: the name it is bound to, or a number (`fail-1`).
    pub id: String,
    pub id_from: IdFrom,
    /// The innermost group the `fail` is in.
    pub group: Option<u32>,
    /// What each entry of the `fail`'s path is, outermost first, as a site's.
    pub path: Vec<Entry>,
    /// Whether its failure is held where it is raised: a `try` around it catches it, or a
    /// `future` keeps it until `@` reads it. One that is not ends the run there.
    pub caught: bool,
}

/// A program's tables.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tables {
    pub sites: Vec<Site>,
    pub groups: Vec<Group>,
    /// Every `fail` the author wrote, by its id. Not part of any key.
    pub fails: Vec<Fail>,
    /// Static metadata for each compiled branch, indexed by `BranchId`.
    pub branches: Vec<BranchMeta>,
    /// What the embedder had the program carry to its runtime module: a text of the
    /// embedder's own, which nothing here reads. `None` where it gave none.
    pub carried: Option<String>,
}

impl Tables {
    /// The JSON the compiler writes: `{"sites": [...], "groups": [...]}`, `"fails"` where
    /// the program has any, and `"carried"` where the embedder gave a text to carry.
    pub fn to_json(&self) -> Value {
        let sites: Vec<Value> = self
            .sites
            .iter()
            .map(|site| {
                let required: Vec<Value> = site
                    .required
                    .iter()
                    .map(|r| serde_json::json!({"name": r.name, "type": r.data_type}))
                    .collect();
                serde_json::json!({
                    "effect": site.effect,
                    "group": site.group,
                    "ordinal": site.ordinal,
                    "path": entries_json(&site.path),
                    "required": required,
                })
            })
            .collect();
        let groups: Vec<Value> = self
            .groups
            .iter()
            .map(|g| {
                serde_json::json!({
                    "stepId": g.step_id,
                    "kind": g.kind,
                    "effect": g.effect,
                    "name": g.name,
                    "path": entries_json(&g.path),
                    "parent": g.parent,
                    "idFrom": g.id_from.as_str(),
                    "resultUsed": g.result_used,
                    "caught": g.caught,
                })
            })
            .collect();
        let mut tables = serde_json::json!({"sites": sites, "groups": groups});
        if !self.fails.is_empty() {
            let fails: Vec<Value> = self
                .fails
                .iter()
                .map(|f| {
                    serde_json::json!({
                        "id": f.id,
                        "idFrom": f.id_from.as_str(),
                        "group": f.group,
                        "path": entries_json(&f.path),
                        "caught": f.caught,
                    })
                })
                .collect();
            tables["fails"] = Value::Array(fails);
        }
        if let Some(carried) = &self.carried {
            tables["carried"] = Value::String(carried.clone());
        }
        tables
    }

    /// Metadata for branch `id`, if present.
    pub fn branch(&self, id: u32) -> Option<&BranchMeta> {
        self.branches.get(id as usize)
    }

    /// Convert to [`runtara_durable_keys::OrderTables`] for program-derived key ordering.
    pub fn to_order_tables(&self) -> runtara_durable_keys::OrderTables {
        runtara_durable_keys::OrderTables {
            groups: self
                .groups
                .iter()
                .map(|g| runtara_durable_keys::OrderGroup {
                    step_id: g.step_id.clone(),
                    parent: g.parent,
                    seq_rank: g.seq_rank,
                    passes: g
                        .pass_modes
                        .iter()
                        .map(|p| runtara_durable_keys::OrderPass {
                            mode: p.mode,
                            seq_rank: p.seq_rank,
                        })
                        .collect(),
                })
                .collect(),
            sites: self
                .sites
                .iter()
                .map(|s| runtara_durable_keys::OrderSite {
                    group: s.group,
                    ordinal: s.ordinal,
                    seq_rank: s.seq_rank,
                })
                .collect(),
        }
    }

    /// The JSON the compiler writes for the runtime module, extending [`Tables::to_json`]
    /// with `seqRank`, `passModes`, and `branches`.
    pub fn to_runtime_json(&self) -> Value {
        let mut tables = self.to_json();
        if let Some(sites) = tables.get_mut("sites").and_then(Value::as_array_mut) {
            for (site, obj) in self.sites.iter().zip(sites.iter_mut()) {
                if let Some(map) = obj.as_object_mut() {
                    map.insert("seqRank".to_string(), Value::from(site.seq_rank));
                }
            }
        }
        if let Some(groups) = tables.get_mut("groups").and_then(Value::as_array_mut) {
            for (group, obj) in self.groups.iter().zip(groups.iter_mut()) {
                if let Some(map) = obj.as_object_mut() {
                    map.insert("seqRank".to_string(), Value::from(group.seq_rank));
                    map.insert(
                        "passModes".to_string(),
                        Value::Array(group.pass_modes.iter().map(pass_mode_json).collect()),
                    );
                }
            }
        }
        if let Some(map) = tables.as_object_mut() {
            map.insert(
                "branches".to_string(),
                Value::Array(self.branches.iter().map(branch_json).collect()),
            );
        }
        tables
    }

    /// Read the tables back from [`Tables::to_json`] or [`Tables::to_runtime_json`].
    pub fn parse(json: &[u8]) -> Result<Self, String> {
        #[inline(never)]
        fn field<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
            v.get(key)
        }
        #[inline(never)]
        fn opt_str(v: &Value, key: &str) -> Option<String> {
            field(v, key).and_then(Value::as_str).map(str::to_string)
        }
        #[inline(never)]
        fn opt_bool(v: &Value, key: &str, default: bool) -> bool {
            field(v, key).and_then(Value::as_bool).unwrap_or(default)
        }
        #[inline(never)]
        fn bad(msg: &str) -> String {
            #[cfg(target_arch = "wasm32")]
            {
                let _ = msg;
                "invalid tables".to_string()
            }
            #[cfg(not(target_arch = "wasm32"))]
            format!("invalid tables: {msg}")
        }
        #[inline(never)]
        fn text(v: &Value, key: &str) -> Result<String, String> {
            opt_str(v, key).ok_or_else(|| {
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = key;
                    "invalid tables".to_string()
                }
                #[cfg(not(target_arch = "wasm32"))]
                format!("invalid tables: no `{key}`")
            })
        }
        #[inline(never)]
        fn list<'a>(value: &'a Value, key: &str) -> Result<&'a Vec<Value>, String> {
            field(value, key).and_then(Value::as_array).ok_or_else(|| {
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = key;
                    "invalid tables".to_string()
                }
                #[cfg(not(target_arch = "wasm32"))]
                format!("invalid tables: no `{key}`")
            })
        }
        #[cfg(target_arch = "wasm32")]
        let value: Value = serde_json::from_slice(json).map_err(|_| bad("json"))?;
        #[cfg(not(target_arch = "wasm32"))]
        let value: Value = serde_json::from_slice(json).map_err(|e| bad(&e.to_string()))?;
        let mut tables = Self::default();
        for (index, site) in list(&value, "sites")?.iter().enumerate() {
            let mut required = Vec::new();
            if let Some(req_arr) = field(site, "required").and_then(Value::as_array) {
                required.reserve(req_arr.len());
                for r in req_arr {
                    required.push(RequiredInput {
                        name: text(r, "name")?,
                        data_type: text(r, "type")?,
                    });
                }
            }
            tables.sites.push(Site {
                effect: text(site, "effect")?,
                group: opt_u32(site, "group")?,
                ordinal: match field(site, "ordinal") {
                    None | Some(Value::Null) => index as u32,
                    Some(v) => v
                        .as_u64()
                        .and_then(|o| u32::try_from(o).ok())
                        .ok_or_else(|| bad("bad `ordinal`"))?,
                },
                path: entries(site)?,
                required,
                #[cfg(not(target_arch = "wasm32"))]
                seq_rank: opt_u32(site, "seqRank")?.unwrap_or(0),
                #[cfg(target_arch = "wasm32")]
                seq_rank: 0,
            });
        }
        for group in list(&value, "groups")? {
            tables.groups.push(Group {
                step_id: text(group, "stepId")?,
                kind: text(group, "kind")?,
                effect: opt_str(group, "effect"),
                name: opt_str(group, "name"),
                path: entries(group)?,
                // And tables written before a group had this say of no group around it.
                parent: opt_u32(group, "parent")?,
                id_from: match field(group, "idFrom") {
                    Some(from) => from
                        .as_str()
                        .and_then(IdFrom::parse)
                        .ok_or_else(|| bad("bad `idFrom`"))?,
                    // Tables written before it said so as `named`.
                    None => match opt_bool(group, "named", false) {
                        true => IdFrom::Name,
                        false => IdFrom::Derived,
                    },
                },
                // Fail-closed defaults for older tables: assume used and caught.
                result_used: opt_bool(group, "resultUsed", true),
                caught: opt_bool(group, "caught", true),
                #[cfg(not(target_arch = "wasm32"))]
                seq_rank: opt_u32(group, "seqRank")?.unwrap_or(0),
                #[cfg(target_arch = "wasm32")]
                seq_rank: 0,
                #[cfg(not(target_arch = "wasm32"))]
                pass_modes: parse_pass_modes(group)?,
                #[cfg(target_arch = "wasm32")]
                pass_modes: Vec::new(),
            });
        }
        // Tables written before a `fail` had a place have none.
        if let Some(fails) = field(&value, "fails").and_then(Value::as_array) {
            for fail in fails {
                tables.fails.push(Fail {
                    id: text(fail, "id")?,
                    id_from: field(fail, "idFrom")
                        .and_then(Value::as_str)
                        .and_then(IdFrom::parse)
                        .ok_or_else(|| bad("a fail has no `idFrom`"))?,
                    group: opt_u32(fail, "group")?,
                    path: entries(fail)?,
                    caught: opt_bool(fail, "caught", true),
                });
            }
        }
        if let Some(branches) = field(&value, "branches").and_then(Value::as_array) {
            tables.branches.reserve(branches.len());
            for branch in branches {
                tables.branches.push(parse_branch(branch)?);
            }
        }
        // Tables written before a program could carry anything carry nothing.
        tables.carried = opt_str(&value, "carried");
        Ok(tables)
    }
}

fn pass_mode_json(spec: &OrderPassSpec) -> Value {
    let mode = match spec.mode {
        PassMode::Sequential => Value::String("sequential".to_string()),
        PassMode::Concurrent => Value::String("concurrent".to_string()),
        PassMode::Chunked(limit) => serde_json::json!({"chunked": limit}),
    };
    serde_json::json!({
        "mode": mode,
        "seqRank": spec.seq_rank,
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_pass_modes(group: &Value) -> Result<Vec<OrderPassSpec>, String> {
    let Some(raw) = group.get("passModes") else {
        return Ok(Vec::new());
    };
    if raw.is_null() {
        return Ok(Vec::new());
    }
    let arr = raw
        .as_array()
        .ok_or_else(|| "invalid tables: `passModes` must be an array".to_string())?;
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let mode = match entry.get("mode") {
            Some(Value::String(s)) if s == "sequential" => PassMode::Sequential,
            Some(Value::String(s)) if s == "concurrent" => PassMode::Concurrent,
            Some(Value::Object(obj)) => {
                let limit = obj
                    .get("chunked")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or_else(|| "invalid tables: bad chunked `passModes`".to_string())?;
                PassMode::Chunked(limit)
            }
            _ => {
                return Err("invalid tables: bad `passModes` mode".to_string());
            }
        };
        let seq_rank = opt_u32(entry, "seqRank")?.unwrap_or(0);
        out.push(OrderPassSpec { mode, seq_rank });
    }
    Ok(out)
}

fn branch_json(branch: &BranchMeta) -> Value {
    let states: Vec<Value> = branch
        .states
        .iter()
        .map(|(pc, st)| {
            serde_json::json!({
                "pc": pc,
                "openGroups": st.open_groups,
                "deadlineDepth": st.deadline_depth,
            })
        })
        .collect();
    serde_json::json!({
        "group": branch.group,
        "isEachItem": branch.is_each_item,
        "numStates": branch.num_states,
        "states": states,
    })
}

#[inline(never)]
fn parse_branch(value: &Value) -> Result<BranchMeta, String> {
    let req_u32 = |v: &Value, key: &str| -> Result<u32, String> {
        v.get(key)
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| "invalid tables: bad branch state field".to_string())
    };
    let group = opt_u32(value, "group")?;
    let is_each_item = value
        .get("isEachItem")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let num_states = opt_u32(value, "numStates")?.unwrap_or(0);
    let mut states = BTreeMap::new();
    if let Some(raw_states) = value.get("states").and_then(Value::as_array) {
        for state in raw_states {
            let pc = req_u32(state, "pc")?;
            let mut open_groups = Vec::new();
            if let Some(groups) = state.get("openGroups").and_then(Value::as_array) {
                open_groups.reserve(groups.len());
                for g in groups {
                    let gid = g
                        .as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                        .ok_or_else(|| "invalid tables: bad openGroup".to_string())?;
                    open_groups.push(gid);
                }
            }
            let deadline_depth = opt_u32(state, "deadlineDepth")?.unwrap_or(0);
            states.insert(
                pc,
                StateMeta {
                    open_groups,
                    deadline_depth,
                },
            );
        }
    }
    Ok(BranchMeta {
        group,
        is_each_item,
        num_states,
        states,
    })
}

/// Path entries in JSON: a pass as the number of the group that counts it, a parallel body as
/// `null`.
fn entries_json(path: &[Entry]) -> Vec<Value> {
    path.iter()
        .map(|entry| match entry {
            Entry::Pass(group) => Value::from(*group),
            Entry::Branch => Value::Null,
        })
        .collect()
}

#[inline(never)]
fn opt_u32(value: &Value, key: &str) -> Result<Option<u32>, String> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| {
                #[cfg(target_arch = "wasm32")]
                {
                    let _ = key;
                    "invalid tables".to_string()
                }
                #[cfg(not(target_arch = "wasm32"))]
                format!("invalid tables: bad `{key}`")
            }),
    }
}

/// The path entries of a group or a site in JSON: none, in tables written before it had them.
#[inline(never)]
fn entries(value: &Value) -> Result<Vec<Entry>, String> {
    let Some(raw) = value.get("path") else {
        return Ok(Vec::new());
    };
    let arr = raw
        .as_array()
        .ok_or_else(|| "invalid tables: `path` must be an array".to_string())?;
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        if entry.is_null() {
            out.push(Entry::Branch);
        } else if let Some(group) = entry.as_u64().and_then(|g| u32::try_from(g).ok()) {
            out.push(Entry::Pass(group));
        } else {
            return Err("invalid tables: bad path entry".to_string());
        }
    }
    Ok(out)
}

impl runtara_durable_keys::Tables for Tables {
    fn group(&self, id: u32) -> Option<runtara_durable_keys::Group<'_>> {
        self.groups
            .get(id as usize)
            .map(|group| runtara_durable_keys::Group {
                step_id: &group.step_id,
                parent: group.parent,
                path: &group.path,
            })
    }

    fn site(&self, id: u32) -> Option<runtara_durable_keys::Site<'_>> {
        self.sites
            .get(id as usize)
            .map(|site| runtara_durable_keys::Site {
                group: site.group,
                ordinal: site.ordinal,
                path: &site.path,
            })
    }
}

impl Tables {
    /// Whether the tables give every place a key of its own:
    /// [`runtara_durable_keys::check_tables`], which is proved to mean it.
    pub fn check_keys(&self) -> Result<(), String> {
        runtara_durable_keys::check_tables(&runtara_durable_keys::KeyTables::new(self))
            .map_err(|e| format!("invalid tables: {e}"))
    }
}

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static TABLES: RefCell<Tables> = RefCell::new(Tables::default());
    static KEY_TABLES: RefCell<runtara_durable_keys::KeyTables> =
        RefCell::new(runtara_durable_keys::KeyTables::new(&Tables::default()));
}

#[cfg(target_arch = "wasm32")]
struct WasmTables(UnsafeCell<Tables>);

// SAFETY: `wasm32-unknown-unknown` is single-threaded.
#[cfg(target_arch = "wasm32")]
unsafe impl Sync for WasmTables {}

#[cfg(target_arch = "wasm32")]
static TABLES: WasmTables = WasmTables(UnsafeCell::new(Tables {
    sites: Vec::new(),
    groups: Vec::new(),
    fails: Vec::new(),
    branches: Vec::new(),
    carried: None,
}));

/// The running program's tables as keys are made from them: made when the tables are set.
#[cfg(target_arch = "wasm32")]
struct WasmKeyTables(UnsafeCell<Option<runtara_durable_keys::KeyTables>>);

// SAFETY: `wasm32-unknown-unknown` is single-threaded.
#[cfg(target_arch = "wasm32")]
unsafe impl Sync for WasmKeyTables {}

#[cfg(target_arch = "wasm32")]
static KEY_TABLES: WasmKeyTables = WasmKeyTables(UnsafeCell::new(None));

/// Make `tables` the running program's.
pub fn set(tables: Tables) {
    let keys = runtara_durable_keys::KeyTables::new(&tables);
    #[cfg(not(target_arch = "wasm32"))]
    {
        KEY_TABLES.with(|slot| *slot.borrow_mut() = keys);
        TABLES.with(|slot| *slot.borrow_mut() = tables);
    }
    #[cfg(target_arch = "wasm32")]
    // SAFETY: single-threaded wasm; no reference to `TABLES` or `KEY_TABLES` is live across
    // `set`.
    unsafe {
        *KEY_TABLES.0.get() = Some(keys);
        *TABLES.0.get() = tables;
    }
}

/// `f` of the running program's tables as keys are made from them, without a copy.
pub fn with_keys<R>(f: impl FnOnce(&runtara_durable_keys::KeyTables) -> R) -> R {
    #[cfg(not(target_arch = "wasm32"))]
    {
        KEY_TABLES.with(|slot| f(&slot.borrow()))
    }
    #[cfg(target_arch = "wasm32")]
    {
        // SAFETY: single-threaded wasm; shared read reference only.
        match unsafe { &*KEY_TABLES.0.get() } {
            Some(keys) => f(keys),
            None => f(&runtara_durable_keys::KeyTables::new(&Tables::default())),
        }
    }
}

/// The entry of an effect site.
pub fn site(id: u32) -> Option<Site> {
    with(|tables| tables.sites.get(id as usize).cloned())
}

/// The entry of a group.
pub fn group(id: u32) -> Option<Group> {
    with(|tables| tables.groups.get(id as usize).cloned())
}

/// The entry of a `fail` in the running program.
pub fn fail(id: u32) -> Option<Fail> {
    with(|tables| tables.fails.get(id as usize).cloned())
}

/// The metadata of a branch in the running program.
pub fn branch(id: u32) -> Option<BranchMeta> {
    with(|tables| tables.branch(id).cloned())
}

/// `f` of the running program's tables, without a copy.
pub fn with<R>(f: impl FnOnce(&Tables) -> R) -> R {
    #[cfg(not(target_arch = "wasm32"))]
    {
        TABLES.with(|slot| f(&slot.borrow()))
    }
    #[cfg(target_arch = "wasm32")]
    {
        // SAFETY: single-threaded wasm; shared read reference only.
        f(unsafe { &*TABLES.0.get() })
    }
}

/// What the embedder had the running program carry, once the program has handed over its
/// tables: before that, and where the embedder gave nothing, `None`.
pub fn carried() -> Option<String> {
    with(|tables| tables.carried.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_read_back_as_written() {
        let tables = Tables {
            sites: vec![
                Site {
                    effect: "store/get-order".to_string(),
                    group: Some(0),
                    ordinal: 0,
                    path: vec![Entry::Pass(3), Entry::Branch, Entry::Pass(0)],
                    required: vec![RequiredInput {
                        name: "id".to_string(),
                        data_type: "string".to_string(),
                    }],
                    seq_rank: 0,
                },
                Site {
                    effect: "clock/now".to_string(),
                    group: None,
                    ordinal: 0,
                    path: Vec::new(),
                    required: Vec::new(),
                    seq_rank: 0,
                },
            ],
            groups: vec![Group {
                step_id: "order".to_string(),
                kind: "Agent".to_string(),
                effect: Some("store/get-order".to_string()),
                name: None,
                path: vec![Entry::Pass(3), Entry::Branch],
                parent: Some(3),
                id_from: IdFrom::Name,
                result_used: true,
                caught: false,
                seq_rank: 0,
                pass_modes: Vec::new(),
            }],
            fails: vec![Fail {
                id: "fail-1".to_string(),
                id_from: IdFrom::Derived,
                group: Some(0),
                path: vec![Entry::Pass(3), Entry::Branch],
                caught: true,
            }],
            branches: Vec::new(),
            carried: Some("report-steps".to_string()),
        };
        let text = tables.to_json().to_string();
        assert_eq!(Tables::parse(text.as_bytes()).unwrap(), tables);
        assert!(Tables::parse(b"{}").is_err());

        // `to_runtime_json` carries `seqRank`, `passModes`, and `branches`, while `to_json`
        // keeps the public schema unchanged.
        let mut rich = tables.clone();
        rich.sites[0].seq_rank = 2;
        rich.groups[0].seq_rank = 1;
        rich.groups[0].pass_modes = vec![
            OrderPassSpec {
                mode: PassMode::Sequential,
                seq_rank: 0,
            },
            OrderPassSpec {
                mode: PassMode::Chunked(4),
                seq_rank: 3,
            },
        ];
        let mut states = BTreeMap::new();
        states.insert(
            7,
            StateMeta {
                open_groups: vec![0],
                deadline_depth: 1,
            },
        );
        rich.branches.push(BranchMeta {
            group: Some(0),
            is_each_item: false,
            num_states: 12,
            states,
        });
        assert_eq!(rich.to_json(), tables.to_json());
        let runtime_text = rich.to_runtime_json().to_string();
        let reparsed = Tables::parse(runtime_text.as_bytes()).unwrap();
        assert_eq!(reparsed, rich);
        assert_eq!(reparsed.branch(0), rich.branches.first());
        assert_eq!(reparsed.branch(1), None);
        let order = reparsed.to_order_tables();
        assert_eq!(order.groups[0].seq_rank, 1);
        assert_eq!(order.groups[0].passes.len(), 2);
        assert_eq!(order.sites[0].seq_rank, 2);

        set(tables.clone());
        assert_eq!(site(0), Some(tables.sites[0].clone()));
        assert_eq!(group(0), Some(tables.groups[0].clone()));
        assert_eq!(fail(0), Some(tables.fails[0].clone()));
        assert_eq!(fail(1), None);
        assert_eq!(branch(0), None);
        assert_eq!(site(2), None);
        assert_eq!(carried().as_deref(), Some("report-steps"));
    }

    #[test]
    fn where_a_step_id_came_from_is_read_and_older_tables_say_it_as_named() {
        let id_from = |group: &str| {
            let text = format!(r#"{{"sites": [], "groups": [{group}]}}"#);
            Tables::parse(text.as_bytes()).map(|t| t.groups[0].id_from)
        };
        let base = r#""stepId": "a", "kind": "Call", "path": []"#;
        assert_eq!(
            id_from(&format!(r#"{{{base}, "idFrom": "name"}}"#)),
            Ok(IdFrom::Name)
        );
        assert_eq!(
            id_from(&format!(r#"{{{base}, "idFrom": "derived"}}"#)),
            Ok(IdFrom::Derived)
        );
        assert!(id_from(&format!(r#"{{{base}, "idFrom": "binding"}}"#)).is_err());
        assert_eq!(
            id_from(&format!(r#"{{{base}, "named": true}}"#)),
            Ok(IdFrom::Name)
        );
        assert_eq!(
            id_from(&format!(r#"{{{base}, "named": false}}"#)),
            Ok(IdFrom::Derived)
        );
        assert_eq!(id_from(&format!("{{{base}}}")), Ok(IdFrom::Derived));
    }

    #[test]
    fn tables_that_could_give_two_places_one_key_are_refused() {
        let group = |step_id: &str, parent: Option<u32>, path: Vec<Entry>| Group {
            step_id: step_id.to_string(),
            kind: "Call".to_string(),
            effect: None,
            name: None,
            path,
            parent,
            id_from: IdFrom::Name,
            result_used: true,
            caught: false,
            seq_rank: 0,
            pass_modes: Vec::new(),
        };
        let good = Tables {
            groups: vec![group("a", None, vec![]), group("b", None, vec![])],
            ..Tables::default()
        };
        assert_eq!(good.check_keys(), Ok(()));
        // Two steps of one ID outside every step: both keyed `a`.
        let twins = Tables {
            groups: vec![group("a", None, vec![]), group("a", None, vec![])],
            ..Tables::default()
        };
        assert!(twins.check_keys().is_err());
        // A loop no step counts: every pass keyed alike.
        let uncounted = Tables {
            groups: vec![group("a", None, vec![Entry::Pass(0)])],
            ..Tables::default()
        };
        assert!(uncounted.check_keys().is_err());
    }

    #[test]
    fn tables_that_carry_nothing_say_nothing_of_it() {
        let tables = Tables::default();
        let json = tables.to_json();
        assert!(json.get("carried").is_none());
        assert_eq!(Tables::parse(json.to_string().as_bytes()).unwrap(), tables);
    }

    #[test]
    fn tables_with_no_fail_say_nothing_of_fails() {
        let json = Tables::default().to_json();
        assert!(json.get("fails").is_none());
        let read = Tables::parse(br#"{"sites": [], "groups": []}"#).unwrap();
        assert!(read.fails.is_empty());
    }
}

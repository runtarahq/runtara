// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Step and site metadata carried by a workflow compiled by the Runtara Lisp
//! compiler.
//!
//! Each compiled workflow carries its description (its steps and effect sites)
//! in a custom section, [`DESCRIPTION_SECTION`], which the compile step writes
//! and the engine reads when registering the image (`workflow_manifest.rs`,
//! `runtara-server`'s `api/services/lisp_module_steps.rs`).

use anyhow::{Context, Result};
use serde_json::Value;

/// The custom section a compiled module carries its description in, as JSON:
/// what `runtara_compiler::workflow::Description::to_json` gives.
pub const DESCRIPTION_SECTION: &str = "runtara.lisp_module.description";

/// A step: a group of a compiled module that has an id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleStep {
    pub step_id: String,
    pub kind: String,
    pub name: Option<String>,
    /// For each entry of the step's path, outermost first, the id of the step
    /// whose loop, mapping form or parallel bodies count it; `None` where no
    /// step is around that form.
    pub path: Vec<Option<String>>,
    /// The place, among the module's steps, of the step this one is directly
    /// inside; `None` for a step no other is around.
    pub parent: Option<u32>,
    /// Whether the step ID was made from a name (an `:id`, or the name the
    /// step is bound to), not from what the step does: the description's
    /// `idFrom` is `name`. It says nothing of a name to show, which is `name`.
    pub id_from_name: bool,
    /// The effect the step calls (`namespace/member`), where it is a call;
    /// `None` for a step that calls none itself (a loop, a mapping form).
    pub effect: Option<String>,
    /// Whether anything reads the step's value. Conservative: `false` only
    /// where the value is provably discarded. A description written before
    /// the compiler said so reads `true`.
    pub result_used: bool,
    /// Whether the step runs inside a `try` or a handler of errors. A
    /// description written before the compiler said so reads `true`.
    pub caught: bool,
}

/// The first of the steps a retry from the step at `from` runs again: the
/// outermost step around it. A step's recorded outcome stands for those of
/// the steps inside it, so a step is run again only with every step around
/// it; and the steps are listed in the program's order, a step before those
/// inside it, so everything from that outermost step on is at or after the
/// step in the program.
pub fn first_retried_step(parents: &[Option<u32>], from: usize) -> usize {
    let mut first = from;
    // A parent is earlier in the list; anything else is no parent.
    while let Some(parent) = parents
        .get(first)
        .copied()
        .flatten()
        .map(|parent| parent as usize)
        .filter(|parent| *parent < first)
    {
        first = parent;
    }
    first
}

/// The frame paths of the steps a retry from the step at `first` runs again
/// (`first_retried_step`), whose records it clears: `first` and every step
/// after it that no other step is around. Everything a step left is under its
/// frame path, its step ID (`runtara_core::persistence::RetryRecordTarget`),
/// with the state writes, the requests and the waits its records name. A site
/// in no step is not cleared: nothing says where in the program it is.
pub fn retried_records(step_ids: &[String], parents: &[Option<u32>], first: usize) -> Vec<String> {
    step_ids
        .iter()
        .enumerate()
        .skip(first)
        .filter(|(at, _)| parents.get(*at).copied().flatten().is_none())
        .map(|(_, step_id)| step_id.clone())
        .collect()
}

/// No groups and no sites.
struct EmptyTables;

impl runtara_durable_keys::Tables for EmptyTables {
    fn group(&self, _: u32) -> Option<runtara_durable_keys::Group<'_>> {
        None
    }

    fn site(&self, _: u32) -> Option<runtara_durable_keys::Site<'_>> {
        None
    }
}

/// An effect site: one place in a workflow where an effect is called.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleSite {
    pub effect: String,
    /// The step the call is in: an index into [`ModuleDescription::steps`].
    pub step: Option<u32>,
    /// The site's place among the sites of its step, from 0: what its
    /// record's key numbers it by (`_e<ordinal>`).
    pub ordinal: u32,
    /// What each entry of the site's path is, as the durability keys read it.
    pub path: Vec<runtara_durable_keys::Entry>,
}

/// The description's tables as durability keys are made from them, made once when it is read.
/// They follow from the rest of the description, so two descriptions equal in the rest have
/// equal ones.
#[derive(Clone)]
pub struct KeyCache(std::sync::Arc<runtara_durable_keys::KeyTables>);

impl Default for KeyCache {
    fn default() -> Self {
        Self(std::sync::Arc::new(runtara_durable_keys::KeyTables::new(
            &EmptyTables,
        )))
    }
}

impl std::fmt::Debug for KeyCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KeyCache")
    }
}

impl PartialEq for KeyCache {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for KeyCache {}

/// Path entries in a description's JSON: a pass as the number of the step that counts it, a
/// parallel body as `null`.
fn entries(value: &Value) -> Vec<runtara_durable_keys::Entry> {
    value["path"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|at| match at.as_u64() {
            Some(at) => runtara_durable_keys::Entry::Pass(at as u32),
            None => runtara_durable_keys::Entry::Branch,
        })
        .collect()
}

/// A `fail` site the author wrote in the workflow's body: not a durable step,
/// reported via `Hook::fail` with its compiler-assigned id (e.g. `fail-1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleFail {
    pub id: String,
    pub group: Option<u32>,
    pub caught: bool,
}

/// What a compiled module says of itself.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModuleDescription {
    pub steps: Vec<ModuleStep>,
    pub sites: Vec<ModuleSite>,
    pub fails: Vec<ModuleFail>,
    pub has_plug: bool,
    pub fingerprint: String,
    /// For each step, what each entry of its path is, as the durability keys read it.
    counted_in: Vec<Vec<runtara_durable_keys::Entry>>,
    keys: KeyCache,
}

impl runtara_durable_keys::Tables for ModuleDescription {
    fn group(&self, id: u32) -> Option<runtara_durable_keys::Group<'_>> {
        let step = self.steps.get(id as usize)?;
        Some(runtara_durable_keys::Group {
            step_id: &step.step_id,
            parent: step.parent,
            path: self.counted_in.get(id as usize)?,
        })
    }

    fn site(&self, site: u32) -> Option<runtara_durable_keys::Site<'_>> {
        self.sites
            .get(site as usize)
            .map(|site| runtara_durable_keys::Site {
                group: site.step,
                ordinal: site.ordinal,
                path: &site.path,
            })
    }
}

impl ModuleDescription {
    /// The pass the step `group` is in at `path` and the pass around that
    /// one, as an event names them (`runtara_dsl::lisp_steps::pass_scopes`):
    /// frame paths, `None` where no frame around the step is on a pass. A
    /// call inside the step may be deeper than the step (an attempt of a
    /// retried call), and that is no pass of the step's. The runtime module
    /// of a component makes the same (`runtara-lisp-component`).
    pub fn scopes(&self, group: u32, path: &[u32]) -> (Option<String>, Option<String>) {
        let own = self.counted_in.get(group as usize).map_or(0, Vec::len);
        let path = &path[..path.len().min(own)];
        match runtara_durable_keys::group_key(group, path, &self.keys.0, None) {
            Ok(key) => {
                let frames = key.frames();
                runtara_dsl::lisp_steps::pass_scopes(&frames[..frames.len().saturating_sub(1)])
            }
            Err(_) => (None, None),
        }
    }

    /// The steps of a description, from the JSON the compiler gives: all a
    /// reader needs who runs nothing.
    pub fn steps_of(value: &Value) -> Result<Vec<ModuleStep>> {
        let listed = value["steps"]
            .as_array()
            .context("the description has no `steps`")?;
        let text = |step: &Value, key: &str| -> Result<String> {
            step[key]
                .as_str()
                .map(str::to_string)
                .with_context(|| format!("a step of the description has no `{key}`"))
        };
        let mut steps = Vec::with_capacity(listed.len());
        for step in listed {
            // Each entry of a step's path names the step that counts it by
            // its place in this list.
            let path = step["path"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|counted_in| {
                    counted_in
                        .as_u64()
                        .and_then(|at| listed.get(at as usize))
                        .and_then(|step| step["stepId"].as_str())
                        .map(str::to_string)
                })
                .collect();
            steps.push(ModuleStep {
                step_id: text(step, "stepId")?,
                kind: text(step, "kind")?,
                name: step["name"].as_str().map(str::to_string),
                path,
                parent: step["parent"].as_u64().map(|parent| parent as u32),
                // A description written before `idFrom` says it as `named`.
                id_from_name: match step["idFrom"].as_str() {
                    Some(from) => from == "name",
                    None => step["named"].as_bool().unwrap_or(false),
                },
                effect: step["effect"].as_str().map(str::to_string),
                // Fail closed for a description written before these were:
                // used, and caught.
                result_used: step["resultUsed"].as_bool().unwrap_or(true),
                caught: step["caught"].as_bool().unwrap_or(true),
            });
        }
        Ok(steps)
    }

    /// Read the steps and effect sites of a description from the JSON the
    /// compiler gives: what a reader that keys records or names scopes needs.
    pub fn keyed(value: &Value) -> Result<Self> {
        let text = |value: &Value, key: &str| -> Result<String> {
            value[key]
                .as_str()
                .map(str::to_string)
                .with_context(|| format!("the description has no `{key}`"))
        };
        let list = |key: &str| -> Result<&Vec<Value>> {
            value[key]
                .as_array()
                .with_context(|| format!("the description has no `{key}`"))
        };
        let steps = Self::steps_of(value)?;
        let mut sites = Vec::new();
        for (index, site) in list("sites")?.iter().enumerate() {
            sites.push(ModuleSite {
                effect: text(site, "effect")?,
                step: site["group"].as_u64().map(|g| g as u32),
                // A description written before sites were numbered within
                // their step numbers each by its place, as the compiler's
                // tables read one (`tables::Tables::parse`).
                ordinal: site["ordinal"]
                    .as_u64()
                    .map_or(index as u32, |ordinal| ordinal as u32),
                path: entries(site),
            });
        }
        let fails = value["fails"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|fail| {
                Some(ModuleFail {
                    id: fail["id"].as_str()?.to_string(),
                    group: fail["group"].as_u64().map(|g| g as u32),
                    caught: fail["caught"].as_bool().unwrap_or(false),
                })
            })
            .collect();
        let counted_in = value["steps"]
            .as_array()
            .into_iter()
            .flatten()
            .map(entries)
            .collect();
        let mut description = Self {
            steps,
            sites,
            fails,
            counted_in,
            has_plug: value["hasPlug"].as_bool().unwrap_or(false),
            fingerprint: value["fingerprint"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            keys: KeyCache::default(),
        };
        let keys = runtara_durable_keys::KeyTables::new(&description);
        // Tables that could give two places one key are refused: their records could be
        // replayed for, or deleted with, another place's.
        runtara_durable_keys::check_tables(&keys)
            .map_err(|e| anyhow::anyhow!("the description's tables: {e}"))?;
        description.keys = KeyCache(std::sync::Arc::new(keys));
        Ok(description)
    }
}

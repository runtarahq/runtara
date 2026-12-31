// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Spike S1 property and edge-case tests: program-derived partial order (`OrderTables` +
//! `runtara_durable_keys::compare`) verified against all recorded durable keys across the
//! 7 recovery workflows, explicit edge-case workflows, and 200 fuzzed programs (both
//! sequential and in waves).

mod common;

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::OnceLock;

use common::durable_runtime_bytes;
use proptest::prelude::*;
use runtara_compiler::link::Runtime;
use runtara_compiler::workflow::{Compiled, compile_with_runtime};
use runtara_durable_keys::{
    Entry, Frame, Key, KeyOrd, KeyTables, Kind, OrderGroup, OrderPass, OrderSite, OrderTables,
    PassMode, Tables as KeysTables, compare, inside, own_records, pair_key, parse as parse_key,
    pass as pass_prefix,
};
use runtara_lisp::{EffectDeclarations, parse_workflow};
use runtara_lisp_forms::{GExpr, GPattern, lower_workflow_with};
use runtara_lisp_rt::tables::{Group, Site};
use runtara_test_host::forms::TestForms;
use runtara_test_host::{Answer, Ended, Host, declarations_that_start, run};
use serde_json::{Value, json};
use wasmtime::{Engine, Module};

struct SharedEnv {
    engine: Engine,
    runtime: Runtime<'static>,
}

fn shared_env() -> &'static SharedEnv {
    static ENV: OnceLock<SharedEnv> = OnceLock::new();
    ENV.get_or_init(|| SharedEnv {
        engine: Engine::default(),
        runtime: Runtime::parse(durable_runtime_bytes()).expect("parse durable runtime"),
    })
}

fn decls_for(waves: bool) -> EffectDeclarations {
    declarations_that_start(&["store/get-order", "mail/send", "echo/e"], &[], waves)
}

/// Wrapper implementing `runtara_durable_keys::Tables` over `Compiled::description` so we can
/// construct `KeyTables` for `pair_key` checks.
struct DescTables<'a> {
    steps: &'a [Group],
    sites: &'a [Site],
}

impl KeysTables for DescTables<'_> {
    fn group(&self, id: u32) -> Option<runtara_durable_keys::Group<'_>> {
        self.steps
            .get(id as usize)
            .map(|g| runtara_durable_keys::Group {
                step_id: &g.step_id,
                parent: g.parent,
                path: &g.path,
            })
    }

    fn site(&self, id: u32) -> Option<runtara_durable_keys::Site<'_>> {
        self.sites
            .get(id as usize)
            .map(|s| runtara_durable_keys::Site {
                group: s.group,
                ordinal: s.ordinal,
                path: &s.path,
            })
    }
}

/// Build `OrderTables` (with unified `seq_rank` and `PassMode::{Sequential, Concurrent, Chunked}`)
/// from the lowered `GExpr` and compiled `Description` tables.
fn build_order_tables(lowered: &GExpr, compiled: &Compiled) -> OrderTables {
    struct Builder<'a> {
        steps: &'a [Group],
        sites: &'a [Site],
        order_groups: Vec<OrderGroup>,
        order_sites: Vec<OrderSite>,
        group_cursor: usize,
        site_cursor: usize,
        next_ranks: HashMap<Option<u32>, u32>,
    }

    impl Builder<'_> {
        fn alloc_rank(&mut self, parent: Option<u32>, par_rank: Option<u32>) -> u32 {
            if let Some(r) = par_rank {
                return r;
            }
            let entry = self.next_ranks.entry(parent).or_insert(0);
            let r = *entry;
            *entry += 1;
            r
        }

        fn visit_pattern(
            &mut self,
            pattern: &GPattern,
            parent: Option<u32>,
            par_rank: Option<u32>,
        ) {
            match pattern {
                GPattern::Wildcard | GPattern::Ident { .. } => {}
                GPattern::Keys { keys, defaults, .. } => {
                    for key in keys {
                        if let Some(default) = defaults.get(key) {
                            self.visit(default, parent, par_rank);
                        }
                    }
                }
                GPattern::Vector { items, rest, .. } => {
                    for item in items {
                        self.visit_pattern(item, parent, par_rank);
                    }
                    if let Some(rest) = rest {
                        self.visit_pattern(rest, parent, par_rank);
                    }
                }
            }
        }

        fn visit(&mut self, expr: &GExpr, parent: Option<u32>, par_rank: Option<u32>) {
            match expr {
                GExpr::Lit { .. }
                | GExpr::Kw { .. }
                | GExpr::Big { .. }
                | GExpr::Ref { .. }
                | GExpr::Local { .. } => {}
                GExpr::Vector { items }
                | GExpr::Set { items }
                | GExpr::Call { args: items, .. }
                | GExpr::Fail { args: items, .. }
                | GExpr::Recur { args: items } => {
                    for item in items {
                        self.visit(item, parent, par_rank);
                    }
                }
                GExpr::Entries { entries } => {
                    for (k, v) in entries {
                        self.visit(k, parent, par_rank);
                        self.visit(v, parent, par_rank);
                    }
                }
                GExpr::Coll {
                    collection,
                    init,
                    body,
                    ..
                } => {
                    self.visit(collection, parent, par_rank);
                    if let Some(init) = init {
                        self.visit(init, parent, par_rank);
                    }
                    self.visit(body, parent, par_rank);
                }
                GExpr::Let { bindings, body } => {
                    for b in bindings {
                        self.visit(&b.value, parent, par_rank);
                        self.visit_pattern(&b.pattern, parent, par_rank);
                    }
                    self.visit(body, parent, par_rank);
                }
                GExpr::If {
                    cond,
                    then_branch,
                    else_branch,
                } => {
                    self.visit(cond, parent, par_rank);
                    self.visit(then_branch, parent, par_rank);
                    if let Some(else_branch) = else_branch {
                        self.visit(else_branch, parent, par_rank);
                    }
                }
                GExpr::Effect(call) => {
                    self.visit(&call.input, parent, par_rank);
                    if let Some(options) = &call.options {
                        self.visit(options, parent, par_rank);
                    }
                    let sid = self.site_cursor;
                    self.site_cursor += 1;
                    assert_eq!(
                        self.sites[sid].group, parent,
                        "site {sid} ({}) parent mismatch",
                        self.sites[sid].effect
                    );
                    assert_eq!(
                        self.sites[sid].effect,
                        call.effect.to_string(),
                        "site {sid} effect mismatch"
                    );
                    self.order_sites[sid].seq_rank = self.alloc_rank(parent, par_rank);
                }
                GExpr::Deadline { millis, body } => {
                    self.visit(millis, parent, par_rank);
                    let sid = self.site_cursor;
                    self.site_cursor += 1;
                    assert_eq!(
                        self.sites[sid].group, parent,
                        "deadline clock site {sid} parent mismatch"
                    );
                    self.order_sites[sid].seq_rank = self.alloc_rank(parent, par_rank);
                    self.visit(body, parent, par_rank);
                }
                GExpr::Group {
                    step,
                    handler,
                    body,
                } => {
                    if let Some(step) = step {
                        let gid = self.group_cursor;
                        self.group_cursor += 1;
                        assert_eq!(
                            self.steps[gid].step_id, step.id,
                            "group {gid} step_id mismatch"
                        );
                        assert_eq!(
                            self.steps[gid].parent, parent,
                            "group {gid} ({}) parent mismatch",
                            step.id
                        );
                        self.order_groups[gid].seq_rank = self.alloc_rank(parent, par_rank);
                        let child_parent = Some(gid as u32);
                        self.visit(body, child_parent, None);
                        if let Some(h) = handler {
                            self.visit(&h.body, child_parent, None);
                        }
                    } else {
                        self.visit(body, parent, par_rank);
                        if let Some(h) = handler {
                            self.visit(&h.body, parent, par_rank);
                        }
                    }
                }
                GExpr::Loop {
                    bindings,
                    body,
                    track_path,
                } => {
                    for b in bindings {
                        self.visit(&b.value, parent, par_rank);
                        self.visit_pattern(&b.pattern, parent, par_rank);
                    }
                    if *track_path {
                        let g = parent.expect("track_path loop must sit in a Group");
                        let rank = self.alloc_rank(parent, par_rank);
                        self.order_groups[g as usize].passes.push(OrderPass {
                            mode: PassMode::Sequential,
                            seq_rank: rank,
                        });
                    }
                    self.visit(body, parent, par_rank);
                }
                GExpr::Each {
                    collection,
                    overlap,
                    limit,
                    body,
                    ..
                } => {
                    self.visit(collection, parent, par_rank);
                    let g = parent.expect("Each must sit in a Group");
                    let mode = if !*overlap {
                        PassMode::Sequential
                    } else if let Some(l) = *limit {
                        PassMode::Chunked(l)
                    } else {
                        PassMode::Concurrent
                    };
                    let rank = self.alloc_rank(parent, par_rank);
                    self.order_groups[g as usize].passes.push(OrderPass {
                        mode,
                        seq_rank: rank,
                    });
                    self.visit(body, parent, par_rank);
                }
                GExpr::Parallel { bodies } => {
                    let r = self.alloc_rank(parent, par_rank);
                    for b in bodies {
                        self.visit(&b.body, parent, Some(r));
                    }
                }
            }
        }
    }

    let order_groups = compiled
        .description
        .steps
        .iter()
        .map(|g| OrderGroup {
            step_id: g.step_id.clone(),
            parent: g.parent,
            seq_rank: 0,
            passes: Vec::new(),
        })
        .collect();
    let order_sites = compiled
        .description
        .sites
        .iter()
        .map(|s| OrderSite {
            group: s.group,
            ordinal: s.ordinal,
            seq_rank: 0,
        })
        .collect();

    let mut builder = Builder {
        steps: &compiled.description.steps,
        sites: &compiled.description.sites,
        order_groups,
        order_sites,
        group_cursor: 0,
        site_cursor: 0,
        next_ranks: HashMap::new(),
    };
    builder.visit(lowered, None, None);
    assert_eq!(builder.group_cursor, compiled.description.steps.len());
    assert_eq!(builder.site_cursor, compiled.description.sites.len());

    OrderTables {
        groups: builder.order_groups,
        sites: builder.order_sites,
    }
}

/// Resolve a prefix of key frames `[0..=depth]` to its `group_id` in `OrderTables`.
fn resolve_group_id(frames: &[Frame], tables: &OrderTables) -> Option<u32> {
    let mut parent: Option<u32> = None;
    for frame in frames {
        let gid = tables
            .groups
            .iter()
            .position(|g| g.parent == parent && g.step_id == frame.step_id())?
            as u32;
        parent = Some(gid);
    }
    parent
}

/// Run `source` to completion over the durable plug (resuming on every suspension), collect
/// every recorded durable key (and synthetic pair keys for observed group/item paths), and
/// verify all S1 `compare` laws with 0 violations.
fn verify_workflow_keys(
    label: &str,
    source: &str,
    data: &Value,
    script: &[(&str, Answer)],
    waves: bool,
) -> (Ended, Vec<Key>) {
    let env = shared_env();
    let decls = decls_for(waves);
    let forms = TestForms::new(&decls);
    let workflow = parse_workflow(source).unwrap_or_else(|e| panic!("{label}: parse error: {e}"));
    let lowered = lower_workflow_with(&workflow, &decls, &forms)
        .unwrap_or_else(|e| panic!("{label}: lower error: {e}"));
    let compiled = compile_with_runtime(source, &decls, &forms, &env.runtime, &[])
        .unwrap_or_else(|e| panic!("{label}: compile error: {e}\n{source}"));

    let order_tables = build_order_tables(&lowered, &compiled);
    let desc_tables = DescTables {
        steps: &compiled.description.steps,
        sites: &compiled.description.sites,
    };
    let key_tables = KeyTables::new(&desc_tables);

    let module = Module::new(&env.engine, &compiled.module).unwrap();
    let mut host = Host::default();
    for (effect, ans) in script {
        host.script(effect, ans.clone());
    }
    let input = json!({"data": data, "variables": {}, "run": {}});
    let mut runs = 0;
    let ended = loop {
        runs += 1;
        assert!(runs < 5_000, "{label}: workflow did not finish");
        let (ended, next_host) = run(&env.engine, &module, &compiled.description, host, &input);
        host = next_host;
        match ended {
            Ended::Suspended(_) => continue,
            Ended::Aborted(err) => panic!("{label}: workflow aborted: {err}"),
            other => break other,
        }
    };

    // Chronological recorded keys from `host.put_keys`.
    let mut op_put_keys: Vec<Key> = Vec::new();
    let mut all_key_strs: BTreeSet<String> = BTreeSet::new();
    for raw in &host.put_keys {
        let text = std::str::from_utf8(raw).expect("durable key is utf8");
        let parsed = parse_key(text).unwrap_or_else(|e| panic!("{label}: bad key `{text}`: {e}"));
        all_key_strs.insert(text.to_string());
        if parsed.record().is_none_or(|r| r.kind() != Kind::Capture) {
            op_put_keys.push(parsed);
        }
    }

    // Add synthetic pair keys (`_c`, `step_c`, `each~i_c`) for observed groups/items so S1
    // laws also cover Event Horizon branch pair keys.
    if let Ok(root_c) = pair_key(None, &[], None, &key_tables) {
        all_key_strs.insert(root_c.to_string());
    }
    let existing: Vec<Key> = all_key_strs.iter().map(|s| parse_key(s).unwrap()).collect();
    for k in &existing {
        if !k.frames().is_empty()
            && let Some(gid) = resolve_group_id(k.frames(), &order_tables)
        {
            let group_meta = &compiled.description.steps[gid as usize];
            let mut path_nums = Vec::with_capacity(group_meta.path.len());
            let mut ok = true;
            for entry in &group_meta.path {
                match entry {
                    Entry::Branch => path_nums.push(0),
                    Entry::Pass(owner) => {
                        let mut found = None;
                        let mut level_by_owner: HashMap<u32, usize> = HashMap::new();
                        for (d, f) in k.frames().iter().enumerate() {
                            if let Some(fgid) = resolve_group_id(&k.frames()[..=d], &order_tables) {
                                let lvl = *level_by_owner.get(&fgid).unwrap_or(&0);
                                if fgid == *owner {
                                    found = f.passes().get(lvl).copied();
                                    break;
                                }
                                level_by_owner.insert(fgid, lvl + 1);
                            }
                        }
                        if let Some(p) = found {
                            path_nums.push(p);
                        } else {
                            ok = false;
                            break;
                        }
                    }
                }
            }
            if ok {
                if let Ok(step_c) = pair_key(Some(gid), &path_nums, None, &key_tables) {
                    all_key_strs.insert(step_c.to_string());
                }
                let last_passes = k.frames().last().unwrap().passes();
                if !last_passes.is_empty()
                    && group_meta.kind == "Each"
                    && let Ok(each_item_c) =
                        pair_key(Some(gid), &path_nums, Some(last_passes[0]), &key_tables)
                {
                    all_key_strs.insert(each_item_c.to_string());
                }
            }
        }
    }

    let all_keys: Vec<Key> = all_key_strs.iter().map(|s| parse_key(s).unwrap()).collect();
    let n = all_keys.len();

    // 1. Precompute comparison matrix and assert reflexivity, flip duality, and symmetry.
    let mut matrix = vec![vec![KeyOrd::Equal; n]; n];
    for i in 0..n {
        assert_eq!(
            compare(&all_keys[i], &all_keys[i], &order_tables),
            KeyOrd::Equal,
            "{label}: reflexivity failed on `{}`",
            all_keys[i]
        );
        for j in (i + 1)..n {
            let ab = compare(&all_keys[i], &all_keys[j], &order_tables);
            let ba = compare(&all_keys[j], &all_keys[i], &order_tables);
            assert_eq!(
                ab,
                ba.flip(),
                "{label}: flip duality failed on (`{}`, `{}`): {ab:?} vs {ba:?}",
                all_keys[i],
                all_keys[j]
            );
            assert_ne!(
                ab,
                KeyOrd::Equal,
                "{label}: distinct keys `{}` and `{}` compared Equal",
                all_keys[i],
                all_keys[j]
            );
            matrix[i][j] = ab;
            matrix[j][i] = ba;
        }
    }

    // 2. Transitivity of `Before` across operational records.
    let is_operational = |k: &Key| k.record().is_none_or(|r| r.kind() != Kind::Capture);
    for i in 0..n {
        if !is_operational(&all_keys[i]) {
            continue;
        }
        for j in 0..n {
            if matrix[i][j] != KeyOrd::Before || !is_operational(&all_keys[j]) {
                continue;
            }
            for k in 0..n {
                if matrix[j][k] != KeyOrd::Before || !is_operational(&all_keys[k]) {
                    continue;
                }
                let ik = matrix[i][k];
                let k_is_ancestor_of_i = all_keys[k].record().is_none()
                    && inside(&all_keys[k].frame_path())
                        .iter()
                        .any(|p| p.contains(&all_keys[i].to_string()));
                if k_is_ancestor_of_i {
                    assert_eq!(
                        ik,
                        KeyOrd::Descendant,
                        "{label}: expected Descendant for (`{}`, `{}`), got {ik:?}",
                        all_keys[i],
                        all_keys[k]
                    );
                } else {
                    assert_eq!(
                        ik,
                        KeyOrd::Before,
                        "{label}: Before transitivity failed for (`{}`, `{}`, `{}`): got {ik:?}",
                        all_keys[i],
                        all_keys[j],
                        all_keys[k]
                    );
                }
            }
        }
    }

    // 3. `inside` / `own_records` / `pass` containment consistency.
    let mut group_keys_seen: BTreeSet<String> = BTreeSet::new();
    for k in &all_keys {
        for depth in 0..k.frames().len() {
            let mut prefix = k.frames()[..depth].to_vec();
            prefix.push(Frame::new(k.frames()[depth].step_id(), vec![]).unwrap());
            let gkey = Key::new(prefix, None).unwrap();
            group_keys_seen.insert(gkey.to_string());
        }
    }
    for gs in &group_keys_seen {
        let gkey = parse_key(gs).unwrap();
        let x = gkey.frame_path();
        let inside_prefixes = inside(&x);
        let own_prefix = own_records(&x);
        for other in &all_keys {
            let other_s = other.to_string();
            let in_inside = inside_prefixes.iter().any(|p| p.contains(&other_s));
            let ord = compare(&gkey, other, &order_tables);
            assert_eq!(
                in_inside,
                ord == KeyOrd::Ancestor,
                "{label}: inside(`{x}`) mismatch for `{other_s}`: in_inside={in_inside}, ord={ord:?}"
            );
            if own_prefix.contains(&other_s) {
                assert_eq!(
                    ord,
                    KeyOrd::After,
                    "{label}: own_records(`{x}`) expected After for `{other_s}`, got {ord:?}"
                );
            }
        }
    }

    // `pass` prefix containment and PassMode consistency.
    for i in 0..n {
        let ki = &all_keys[i];
        let ki_str = ki.to_string();
        for d in 0..ki.frames().len() {
            let fi = &ki.frames()[d];
            if fi.passes().is_empty() {
                continue;
            }
            let Some(gid) = resolve_group_id(&ki.frames()[..=d], &order_tables) else {
                continue;
            };
            let group_ord = &order_tables.groups[gid as usize];
            for lvl in 0..fi.passes().len() {
                let mut base_frames = ki.frames()[..d].to_vec();
                base_frames.push(Frame::new(fi.step_id(), fi.passes()[..lvl].to_vec()).unwrap());
                let base_path = Key::new(base_frames, None).unwrap().frame_path();
                let p1 = fi.passes()[lvl];
                assert!(
                    pass_prefix(&base_path, p1)
                        .iter()
                        .any(|p| p.contains(&ki_str)),
                    "{label}: `{ki_str}` not contained in pass(`{base_path}`, {p1})"
                );
                let Some(pass_spec) = group_ord.passes.get(lvl) else {
                    continue;
                };
                for j in (i + 1)..n {
                    let kj = &all_keys[j];
                    if kj.frames().len() <= d {
                        continue;
                    }
                    let fj = &kj.frames()[d];
                    if ki.frames()[..d] != kj.frames()[..d]
                        || fi.step_id() != fj.step_id()
                        || fj.passes().len() <= lvl
                        || fi.passes()[..lvl] != fj.passes()[..lvl]
                    {
                        continue;
                    }
                    let p2 = fj.passes()[lvl];
                    if p1 == p2 {
                        continue;
                    }
                    let expected = match pass_spec.mode {
                        PassMode::Sequential => {
                            if p1 < p2 {
                                KeyOrd::Before
                            } else {
                                KeyOrd::After
                            }
                        }
                        PassMode::Concurrent => KeyOrd::Concurrent,
                        PassMode::Chunked(limit) => {
                            let l = limit.max(1);
                            let c1 = p1 / l;
                            let c2 = p2 / l;
                            if c1 == c2 {
                                KeyOrd::Concurrent
                            } else if c1 < c2 {
                                KeyOrd::Before
                            } else {
                                KeyOrd::After
                            }
                        }
                    };
                    assert_eq!(
                        matrix[i][j], expected,
                        "{label}: pass ordering mismatch on (`{ki}`, `{kj}`) under {:?}",
                        pass_spec.mode
                    );
                }
            }
        }
    }

    // 4. Zero `After`/`Ancestor` execution inversions between recorded operational put order and `compare`.
    for i in 0..op_put_keys.len() {
        for j in (i + 1)..op_put_keys.len() {
            let ord = compare(&op_put_keys[i], &op_put_keys[j], &order_tables);
            assert!(
                ord != KeyOrd::After && ord != KeyOrd::Ancestor && ord != KeyOrd::Equal,
                "{label}: put-order inversion at ({i}, {j}): `{}` put before `{}` => {ord:?}",
                op_put_keys[i],
                op_put_keys[j]
            );
        }
    }

    (ended, all_keys)
}

fn answer(line: &str) -> (String, Answer) {
    for (arrow, make) in [
        ("=>", Answer::Value as fn(Value) -> Answer),
        ("!>", Answer::Error),
        ("~>", Answer::NotYet),
    ] {
        if let Some((effect, value)) = line.split_once(arrow) {
            let value =
                serde_json::from_str(value.trim()).unwrap_or_else(|e| panic!("{line}: {e}"));
            return (effect.trim().to_string(), make(value));
        }
    }
    panic!("not an answer: {line}");
}

#[test]
fn recovery_workflows_satisfy_s1_order_invariants() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/recovery");
    let mut paths: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "rt"))
        .collect();
    paths.sort();
    assert!(
        paths.len() >= 9,
        "expected all recovery workflows, got {}",
        paths.len()
    );

    for path in paths {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let source = std::fs::read_to_string(&path).unwrap();
        let header = source
            .lines()
            .take_while(|line| line.starts_with(';'))
            .map(|line| line.trim_start_matches(';').trim());
        let (mut data, mut script, mut in_script) = (json!({}), Vec::new(), false);
        for line in header {
            if let Some(value) = line.strip_prefix("data:") {
                data = serde_json::from_str(value.trim()).unwrap();
            } else if line.starts_with("result:") {
                in_script = false;
            } else if line == "script:" {
                in_script = true;
            } else if in_script && line.is_empty() {
                in_script = false;
            } else if in_script {
                match line.strip_prefix("repeat ") {
                    Some(repeated) => {
                        let (times, lines) = repeated.split_once(':').unwrap();
                        for _ in 0..times.parse::<usize>().unwrap() {
                            script.extend(lines.split(" | ").map(answer));
                        }
                    }
                    None => script.push(answer(line)),
                }
            }
        }
        let borrowed: Vec<(&str, Answer)> = script
            .iter()
            .map(|(e, a)| (e.as_str(), a.clone()))
            .collect();
        for waves in [false, true] {
            let label = format!("{name} (waves={waves})");
            verify_workflow_keys(&label, &source, &data, &borrowed, waves);
        }
    }
}

#[test]
fn explicit_edge_case_workflows_satisfy_s1_order_invariants() {
    let header = "(ns edge (:require [runtara.core :as wf] [store :as store] [mail :as mail] [echo :as echo]))\n";

    // 1. try/handler + nested try inside future
    let try_src = format!(
        "{header}(defn run [data]
           (let [pre (store/get-order {{:id 0}})
                 res (try
                       (fn []
                         (let [a (future (try (fn [] (store/get-order {{:id 1}}))
                                              (fn [e] (mail/send {{:err (:code e)}}))))
                               b (future (store/get-order {{:id 2}}))]
                           [@a @b]))
                       (fn [e] (echo/e {{:caught (:code e)}})))
                 post (mail/send {{:done true}})]
             [pre res post]))"
    );
    let try_script = [
        ("store/get-order", Answer::Value(json!({"v": 0}))),
        ("store/get-order", Answer::NotYet(json!("later"))),
        ("store/get-order", Answer::Error(json!({"code": "MISS"}))),
        ("store/get-order", Answer::Value(json!({"v": 2}))),
        ("mail/send", Answer::Value(json!({"id": "m1"}))),
        ("mail/send", Answer::Value(json!({"id": "m2"}))),
    ];
    for waves in [false, true] {
        verify_workflow_keys(
            &format!("edge_try_handler (waves={waves})"),
            &try_src,
            &json!({}),
            &try_script,
            waves,
        );
    }

    // 2. `:max-retries 2` + `:on-error` (exhausting retries and invoking on-error handler)
    let retry_src = format!(
        "{header}(defn run [data]
           (let [fetch ^{{:id \"fetch\" :max-retries 2 :retry-delay-ms 10 :on-error (fn [e] (mail/send {{:fallback (:code e)}}))}}
                       (store/get-order {{:id 1}})
                 after (echo/e {{:res fetch}})]
             [fetch after]))"
    );
    let retry_script = [
        ("store/get-order", Answer::Error(json!({"code": "E1"}))),
        ("runtara.core/delay", Answer::NotYet(json!("t1"))),
        ("runtara.core/delay", Answer::Value(Value::Null)),
        ("store/get-order", Answer::Error(json!({"code": "E2"}))),
        ("runtara.core/delay", Answer::Value(Value::Null)),
        ("store/get-order", Answer::Error(json!({"code": "E3"}))),
        ("mail/send", Answer::Value(json!({"id": "fallback"}))),
    ];
    for waves in [false, true] {
        let (_, keys) = verify_workflow_keys(
            &format!("edge_max_retries_on_error (waves={waves})"),
            &retry_src,
            &json!({}),
            &retry_script,
            waves,
        );
        assert!(
            keys.iter()
                .any(|k| k.to_string() == "fetch~2.fetch-attempt")
        );
        assert!(keys.iter().any(|k| k.to_string() == "fetch.send"));
    }

    // 3. `Deadline` around `loop` (synthesizes `now` before loop pass level)
    let deadline_src = format!(
        "{header}(defn run [data]
           ^{{:id \"poll\" :timeout-ms 5000}}
           (loop [i 0 acc 0]
             (if (< i 3)
               (recur (inc i) (+ acc (:v (store/get-order {{:id i}}))))
               acc)))"
    );
    let deadline_script = [
        ("runtara.core/now", Answer::Value(json!(1000))),
        ("store/get-order", Answer::NotYet(json!("w0"))),
        ("store/get-order", Answer::Value(json!({"v": 10}))),
        ("store/get-order", Answer::Value(json!({"v": 20}))),
        ("store/get-order", Answer::Value(json!({"v": 30}))),
    ];
    for waves in [false, true] {
        let (_, keys) = verify_workflow_keys(
            &format!("edge_deadline_loop (waves={waves})"),
            &deadline_src,
            &json!({}),
            &deadline_script,
            waves,
        );
        assert!(keys.iter().any(|k| k.to_string() == "poll_e0"));
        assert!(keys.iter().any(|k| k.to_string() == "poll~2.get-order"));
    }

    // 4. Chunked `pmap :parallelism 2`
    let chunked_src = format!(
        "{header}(defn run [data]
           ^{{:id \"chunked\" :parallelism 2}}
           (pmap (fn [x] (:total (store/get-order {{:id x}}))) [0 1 2 3 4]))"
    );
    let chunked_script = [
        ("store/get-order", Answer::NotYet(json!("w0"))),
        ("store/get-order", Answer::Value(json!({"total": 1}))),
        ("store/get-order", Answer::Value(json!({"total": 2}))),
        ("store/get-order", Answer::NotYet(json!("w2"))),
        ("store/get-order", Answer::Value(json!({"total": 3}))),
        ("store/get-order", Answer::Value(json!({"total": 4}))),
        ("store/get-order", Answer::Value(json!({"total": 5}))),
    ];
    for waves in [false, true] {
        verify_workflow_keys(
            &format!("edge_chunked_pmap (waves={waves})"),
            &chunked_src,
            &json!({}),
            &chunked_script,
            waves,
        );
    }

    // 5. Sequential `Parallel` forms `{a,b} < {c,d}` + `MAIN_BRANCH`
    let seq_par_src = format!(
        "{header}(defn run [data]
           (let [a (future (store/get-order {{:id 1}}))
                 b (future (store/get-order {{:id 2}}))
                 m (echo/e {{:n 10}})
                 ab (+ (:v @a) (:v @b) (:n (:echo m)))
                 c (future (mail/send {{:id 3}}))
                 d (future (mail/send {{:id 4}}))]
             [ab (:v @c) (:v @d)]))"
    );
    let seq_par_script = [
        ("store/get-order", Answer::NotYet(json!("w1"))),
        ("store/get-order", Answer::Value(json!({"v": 1}))),
        ("store/get-order", Answer::Value(json!({"v": 2}))),
        ("mail/send", Answer::NotYet(json!("w3"))),
        ("mail/send", Answer::Value(json!({"v": 3}))),
        ("mail/send", Answer::Value(json!({"v": 4}))),
    ];
    for waves in [false, true] {
        let (_, keys) = verify_workflow_keys(
            &format!("edge_seq_parallel_forms (waves={waves})"),
            &seq_par_src,
            &json!({}),
            &seq_par_script,
            waves,
        );
        assert!(keys.iter().any(|k| k.to_string() == "a"));
        assert!(keys.iter().any(|k| k.to_string() == "b"));
        assert!(keys.iter().any(|k| k.to_string() == "c"));
        assert!(keys.iter().any(|k| k.to_string() == "d"));
    }

    // 6. Nested `Parallel` inside `Loop` inside `Parallel`
    let nested_src = format!(
        "{header}(defn run [data]
           (let [left (future
                        ^{{:id \"left-loop\"}}
                        (loop [i 0 acc 0]
                          (if (< i 2)
                            (let [p1 (future (store/get-order {{:i i :b 1}}))
                                  p2 (future (store/get-order {{:i i :b 2}}))]
                              (recur (inc i) (+ acc (:v @p1) (:v @p2))))
                            acc)))
                 right (future (mail/send {{:side \"r\"}}))]
             [@left (:v @right)]))"
    );
    let nested_script = [
        ("store/get-order", Answer::NotYet(json!("w0"))),
        ("store/get-order", Answer::Value(json!({"v": 1}))),
        ("store/get-order", Answer::Value(json!({"v": 2}))),
        ("store/get-order", Answer::Value(json!({"v": 3}))),
        ("store/get-order", Answer::Value(json!({"v": 4}))),
        ("mail/send", Answer::NotYet(json!("wr"))),
        ("mail/send", Answer::Value(json!({"v": 9}))),
    ];
    for waves in [false, true] {
        let (_, keys) = verify_workflow_keys(
            &format!("edge_nested_par_loop_par (waves={waves})"),
            &nested_src,
            &json!({}),
            &nested_script,
            waves,
        );
        assert!(keys.iter().any(|k| k.to_string() == "left-loop~1.p1"));
        assert!(keys.iter().any(|k| k.to_string() == "right"));
    }
}

/// Fuzz grammar matching `tests/restore.rs`.
fn step(body: &str) -> &'static str {
    if body.contains("ID") { "^{:id ID}" } else { "" }
}

fn program() -> impl Strategy<Value = String> {
    let leaf = prop_oneof![
        (0i64..9).prop_map(|n| n.to_string()),
        Just("(:k ^{:id ID} (wf/wait-for-signal))".to_string()),
        (0i64..9).prop_map(|n| format!("(:n (:echo ^{{:id ID}} (echo/e {{:n {n}}})))")),
        (0i64..9).prop_map(|n| format!("(:total ^{{:id ID}} (store/get-order {{:id {n}}}))")),
    ];
    leaf.prop_recursive(4, 24, 3, |inner| {
        prop_oneof![
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("(+ {a} {b})")),
            (inner.clone(), inner.clone(), inner.clone())
                .prop_map(|(a, b, c)| format!("(let [a {a} b {b}] (+ a b {c}))")),
            (0i64..3, inner.clone()).prop_map(|(m, e)| format!(
                "{} (loop [i 0 acc 0] (if (< i {m}) (recur (inc i) (+ acc i {e})) acc))",
                step(&e)
            )),
            inner
                .clone()
                .prop_map(|e| format!("(reduce + 0 {} (mapv (fn [x] (+ x {e})) [1 2]))", step(&e))),
            (inner.clone(), inner.clone())
                .prop_map(|(a, b)| format!("(try (fn [] {a}) (fn [e] {b}))")),
            (inner.clone(), inner.clone(), inner.clone())
                .prop_map(|(c, a, b)| format!("(if (odd? {c}) {a} {b})")),
            inner
                .clone()
                .prop_map(|e| format!("(let [v {e}] (if (> v 12) (fail {{:code \"BIG\"}}) v))")),
            (branch(), branch()).prop_map(|(a, b)| format!(
                "(let [FUT (future {a}) FUT (future {b})] (+ @FUT @FUT))"
            )),
            branch()
                .prop_map(|b| format!("(reduce + 0 {} (pmap (fn [x] (+ x {b})) [1 2]))", step(&b))),
        ]
    })
    .prop_map(|body| {
        let mut named = String::new();
        for (n, part) in body.split("ID").enumerate() {
            if n > 0 {
                named.push_str(&format!("\"s{n}\""));
            }
            named.push_str(part);
        }
        let mut futures = String::new();
        for (n, part) in named.split("FUT").enumerate() {
            if n > 0 {
                let pair = (n - 1) / 4;
                let which = (n - 1) % 2;
                futures.push_str(&format!("f{pair}x{which}"));
            }
            futures.push_str(part);
        }
        futures
    })
}

fn branch() -> impl Strategy<Value = String> {
    let leaf = prop_oneof![
        (0i64..9).prop_map(|n| n.to_string()),
        (0i64..9).prop_map(|n| format!("(:id ^{{:id ID}} (mail/send {{:n {n}}}))")),
    ];
    leaf.prop_recursive(2, 8, 2, |inner| {
        prop_oneof![
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("(let [a {a}] (+ a {b}))")),
            (0i64..3, inner.clone()).prop_map(|(m, e)| format!(
                "{} (loop [i 0 acc 0] (if (< i {m}) (recur (inc i) (+ acc i {e})) acc))",
                step(&e)
            )),
            (inner.clone(), inner.clone())
                .prop_map(|(a, b)| format!("(try (fn [] {a}) (fn [e] {b}))")),
            inner
                .prop_map(|e| format!("(reduce + 0 {} (pmap (fn [y] (+ y {e})) [1 2]))", step(&e))),
        ]
    })
}

fn script() -> impl Strategy<Value = Vec<(&'static str, Answer)>> {
    let signal = (any::<bool>(), 0i64..5).prop_map(|(wait, k)| {
        let mut answers = Vec::new();
        if wait {
            answers.push((
                "runtara.core/wait-for-signal",
                Answer::NotYet(json!("later")),
            ));
        }
        answers.push((
            "runtara.core/wait-for-signal",
            Answer::Value(json!({"k": k})),
        ));
        answers
    });
    let order = (0u8..4, 0i64..5).prop_map(|(how, total)| {
        let mut answers = Vec::new();
        if how == 0 {
            answers.push(("store/get-order", Answer::NotYet(json!("later"))));
        }
        answers.push((
            "store/get-order",
            if how == 3 {
                Answer::Error(json!({"code": "GONE"}))
            } else {
                Answer::Value(json!({"total": total}))
            },
        ));
        answers
    });
    let mail = any::<bool>().prop_map(|wait| {
        let mut answers = Vec::new();
        if wait {
            answers.push(("mail/send", Answer::NotYet(json!("later"))));
        }
        answers.push(("mail/send", Answer::Value(json!({"id": 3}))));
        answers
    });
    (
        prop::collection::vec(signal, 40),
        prop::collection::vec(order, 40),
        prop::collection::vec(mail, 60),
    )
        .prop_map(|(signals, orders, mails)| {
            signals
                .into_iter()
                .chain(orders)
                .chain(mails)
                .flatten()
                .collect()
        })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 200, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn fuzzed_programs_satisfy_s1_order_invariants(
        body in program(),
        script in script(),
        waves in any::<bool>(),
    ) {
        let source = format!(
            "(ns fuzz (:require [runtara.core :as wf] [store :as store] [echo :as echo] [mail :as mail]))\n\
             (defn run [data] {body})"
        );
        verify_workflow_keys(
            &format!("fuzz (waves={waves})"),
            &source,
            &json!({}),
            &script,
            waves,
        );
    }
}

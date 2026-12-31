// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Integration tests for Event Horizon branch pairs and periodic checkpoints in `runtara-plug-durable`.

use std::collections::BTreeMap;

use runtara_lisp_rt::abi::{rt_branch_enter, rt_build, rt_tables};
use runtara_lisp_rt::hook::{Hook, Place};
use runtara_lisp_rt::tables::{
    self, BranchMeta, Entry, Group, IdFrom, OrderPassSpec, PassMode, StateMeta, Tables,
};
use runtara_plug_durable::{Durable, Store, encode_capture, encode_value, group_key};

#[derive(Default)]
struct MemStore {
    records: BTreeMap<Vec<u8>, Vec<u8>>,
}

impl Store for MemStore {
    fn get(&mut self, key: &[u8]) -> Option<Vec<u8>> {
        self.records.get(key).cloned()
    }

    fn put(&mut self, key: &[u8], value: &[u8]) {
        self.records.insert(key.to_vec(), value.to_vec());
    }
}

fn group(step_id: &str, parent: Option<u32>, path: Vec<Entry>, seq_rank: u32) -> Group {
    Group {
        step_id: step_id.to_string(),
        kind: "Call".to_string(),
        effect: None,
        name: None,
        path,
        parent,
        id_from: IdFrom::Name,
        result_used: true,
        caught: false,
        seq_rank,
        pass_modes: Vec::new(),
    }
}

/// Tables layout:
/// - Group 0: `outer` (root loop, `path: []`, `parent: None`)
/// - Group 1: `inner` (parallel future inside `outer`, `path: [Pass(0), Branch]`, `parent: Some(0)`)
/// - Group 2: `charge` (step inside `inner`, `path: [Pass(0), Branch, Pass(1)]`, `parent: Some(1)`)
/// - Group 3: `each` (overlapping pmap inside `outer`, `path: [Pass(0)]`, `parent: Some(0)`)
/// - Group 4: `try-fut` (parallel future at root representing `(future (try (fn [] (step)) (fn [e] (wait))))`, `path: [Branch]`, `parent: None`)
///
/// Branches:
/// - Branch 0: root (`group: None`, `is_each_item: false`)
/// - Branch 1: `inner` (`group: Some(1)`, `is_each_item: false`) — pc 3 has `open_groups: [2]` (inside `charge` inside `inner`'s loop)
/// - Branch 2: `each` item (`group: Some(3)`, `is_each_item: true`) — pc 1 has `open_groups: []`
/// - Branch 3: `try-fut` (`group: Some(4)`, `is_each_item: false`) — pc 9 is inside `try` handler (`open_groups: []`)
fn fixture_tables() -> Tables {
    let mut b1_states = BTreeMap::new();
    b1_states.insert(
        3,
        StateMeta {
            open_groups: vec![2],
            deadline_depth: 0,
        },
    );

    let mut b2_states = BTreeMap::new();
    b2_states.insert(
        1,
        StateMeta {
            open_groups: Vec::new(),
            deadline_depth: 0,
        },
    );

    let mut b3_states = BTreeMap::new();
    b3_states.insert(
        9,
        StateMeta {
            open_groups: Vec::new(),
            deadline_depth: 0,
        },
    );

    let mut g0 = group("outer", None, vec![], 0);
    g0.pass_modes.push(OrderPassSpec {
        mode: PassMode::Sequential,
        seq_rank: 0,
    });
    let mut g1 = group("inner", Some(0), vec![Entry::Pass(0), Entry::Branch], 0);
    g1.pass_modes.push(OrderPassSpec {
        mode: PassMode::Sequential,
        seq_rank: 0,
    });
    let g2 = group(
        "charge",
        Some(1),
        vec![Entry::Pass(0), Entry::Branch, Entry::Pass(1)],
        0,
    );
    let g3 = group("each", Some(0), vec![Entry::Pass(0)], 1);
    let g4 = group("try-fut", None, vec![Entry::Branch], 1);

    Tables {
        sites: Vec::new(),
        groups: vec![g0, g1, g2, g3, g4],
        fails: Vec::new(),
        branches: vec![
            BranchMeta {
                group: None,
                is_each_item: false,
                num_states: 10,
                states: BTreeMap::new(),
            },
            BranchMeta {
                group: Some(1),
                is_each_item: false,
                num_states: 10,
                states: b1_states,
            },
            BranchMeta {
                group: Some(3),
                is_each_item: true,
                num_states: 10,
                states: b2_states,
            },
            BranchMeta {
                group: Some(4),
                is_each_item: false,
                num_states: 12,
                states: b3_states,
            },
        ],
        carried: None,
    }
}

fn install_runtime_tables(tables: &Tables) {
    let runtime_json = tables.to_runtime_json().to_string();
    assert_eq!(
        unsafe { rt_tables(runtime_json.as_ptr(), runtime_json.len() as u32) },
        1
    );
}

#[test]
fn paused_and_ended_pairs_round_trip_through_runtime_json_tables() {
    let tables = fixture_tables();
    let parsed = Tables::parse(tables.to_runtime_json().to_string().as_bytes()).unwrap();
    assert_eq!(parsed, tables);
    tables::set(parsed);

    let mut plug = Durable::new(MemStore::default());

    let paused = serde_json::json!({
        "build": "b1",
        "branch": 1,
        "pc": 3,
        "path": [7],
        "deadlines": [],
        "values": {"values": [], "deferred": []},
    });
    plug.put_pair(b"outer~4.inner_c", paused.to_string().as_bytes());
    let got = plug
        .get_pair(b"outer~4.inner_c", &[4, 0])
        .expect("non-stale paused pair");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&got).unwrap(),
        paused
    );

    let ended = serde_json::json!({
        "build": "b1",
        "ended": {"values": [42], "deferred": []},
        "raised": ["f_c"],
    });
    plug.put_pair(b"outer~4.each~2_c", ended.to_string().as_bytes());
    let got_ended = plug
        .get_pair(b"outer~4.each~2_c", &[4, 2])
        .expect("ended pair");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&got_ended).unwrap(),
        ended
    );
}

#[test]
fn open_groups_and_branch_path_with_entry_branch_detect_staleness() {
    let tables = fixture_tables();
    tables::set(tables);
    let mut plug = Durable::new(MemStore::default());

    // Branch 1 enters at `[4, 1]` (outer pass 4, Entry::Branch 1) with local loop pass `[7]`.
    // At pc=3, static `open_groups` has `[2]` (`charge` at `[4, 1, 7]`).
    let pair = serde_json::json!({
        "build": "b1",
        "branch": 1,
        "pc": 3,
        "path": [7],
        "deadlines": [],
        "values": {"values": [], "deferred": []},
    });
    plug.put_pair(b"outer~4.inner_c", pair.to_string().as_bytes());
    assert!(plug.get_pair(b"outer~4.inner_c", &[4, 1]).is_some());

    // Recording a sibling pass of `charge` (pass 6 instead of 7) leaves pass 7 valid.
    let other_charge = group_key(Place {
        id: 2,
        path: &[4, 1, 6],
    });
    plug.store().put(&other_charge, &encode_value("Call", b"1"));
    assert!(plug.get_pair(b"outer~4.inner_c", &[4, 1]).is_some());

    // Recording `charge` at `[4, 1, 7]` makes the paused pair stale!
    let same_charge = group_key(Place {
        id: 2,
        path: &[4, 1, 7],
    });
    assert_eq!(same_charge, b"outer~4.inner~7.charge");
    plug.store().put(&same_charge, &encode_value("Call", b"1"));
    assert!(plug.get_pair(b"outer~4.inner_c", &[4, 1]).is_none());

    // Each-item branch (`is_each_item = true`, `branch_path = [4, 2]`) checks `each` (`group 3`)
    // at `[4]` AND `outer` (`group 0`) at `[]`.
    let each_pair = serde_json::json!({
        "build": "b1",
        "branch": 2,
        "pc": 1,
        "path": [],
        "deadlines": [],
        "values": {"values": [], "deferred": []},
    });
    plug.put_pair(b"outer~4.each~2_c", each_pair.to_string().as_bytes());
    assert!(plug.get_pair(b"outer~4.each~2_c", &[4, 2]).is_some());

    let each_key = group_key(Place { id: 3, path: &[4] });
    assert_eq!(each_key, b"outer~4.each");
    plug.store().put(&each_key, &encode_value("Call", b"[]"));
    assert!(plug.get_pair(b"outer~4.each~2_c", &[4, 2]).is_none());
}

#[test]
fn future_try_handler_is_not_marked_stale_by_its_own_failed_step_record() {
    let tables = fixture_tables();
    tables::set(tables);
    let mut plug = Durable::new(MemStore::default());

    // `try-fut` (branch 3, group 4, `!is_each_item`) failed its step (group 4) and caught
    // the error, pausing inside its `try` handler at pc=9 (`open_groups == []`).
    let try_fut_key = group_key(Place { id: 4, path: &[0] });
    assert_eq!(try_fut_key, b"try-fut");
    plug.store().put(
        &try_fut_key,
        &runtara_plug_durable::encode_error("Call", b"\"err\""),
    );

    let handler_pair = serde_json::json!({
        "build": "b1",
        "branch": 3,
        "pc": 9,
        "path": [],
        "deadlines": [],
        "values": {"values": [], "deferred": []},
    });
    plug.put_pair(b"try-fut_c", handler_pair.to_string().as_bytes());
    assert!(
        plug.get_pair(b"try-fut_c", &[0]).is_some(),
        "paused try handler must not be invalidated by its own body's recorded Error outcome"
    );

    // By contrast, when `inner` (branch 1, group 1, parent = `outer` group 0) pauses, if
    // its enclosing proper ancestor `outer` (group 0) ends, `inner` IS stale!
    let inner_pair = serde_json::json!({
        "build": "b1",
        "branch": 1,
        "pc": 3,
        "path": [0],
        "deadlines": [],
        "values": {"values": [], "deferred": []},
    });
    plug.put_pair(b"outer~4.inner_c", inner_pair.to_string().as_bytes());
    assert!(plug.get_pair(b"outer~4.inner_c", &[4, 0]).is_some());
    plug.store().put(b"outer", &encode_value("Call", b"0"));
    assert!(plug.get_pair(b"outer~4.inner_c", &[4, 0]).is_none());
}

#[test]
fn corrupt_bytes_and_wrong_build_are_rejected() {
    let tables = fixture_tables();
    install_runtime_tables(&tables);
    let mut plug = Durable::new(MemStore::default());

    // 1. Corrupt / wrong-kind / malformed records return `None` from `get_pair`.
    for bad in [
        &b""[..],
        &b"not-a-record"[..],
        &encode_value("Call", b"123")[..],
        &encode_capture(b"not-json")[..],
        &encode_capture(b"{}")[..],
        &encode_capture(
            br#"{"build":"b1","branch":1,"pc":999,"path":[],"deadlines":[],"values":{"values":[],"deferred":[]}}"#,
        )[..],
    ] {
        plug.store().put(b"outer~4.inner_c", bad);
        assert!(
            plug.get_pair(b"outer~4.inner_c", &[4, 0]).is_none(),
            "bad capture record must be rejected: {bad:?}"
        );
    }

    // 2. Wrong build is rejected by `rt_branch_enter` (returns -1).
    let valid_for_b1 = serde_json::json!({
        "build": "b1",
        "branch": 1,
        "pc": 3,
        "path": [0],
        "deadlines": [],
        "values": {"values": [], "deferred": []},
    });
    plug.put_pair(b"outer~4.inner_c", valid_for_b1.to_string().as_bytes());
    runtara_lisp_rt::plug::install(Box::new(plug));
    let build = "b2";
    unsafe { rt_build(build.as_ptr(), build.len() as u32) };
    let path = [4_u32, 0];
    assert_eq!(unsafe { rt_branch_enter(1, path.as_ptr(), 2, 0) }, -1);

    // Matching build succeeds and restores to pc=3.
    let build1 = "b1";
    unsafe { rt_build(build1.as_ptr(), build1.len() as u32) };
    assert_eq!(unsafe { rt_branch_enter(1, path.as_ptr(), 2, 0) }, 3);
    runtara_lisp_rt::plug::uninstall();
}

#[test]
fn with_checkpoint_every_triggers_every_n_calls_and_resets() {
    let mut default_plug = Durable::new(MemStore::default());
    for _ in 0..10 {
        assert!(!default_plug.checkpoint());
    }

    let mut zero_plug = Durable::with_checkpoint_every(MemStore::default(), 0);
    for _ in 0..5 {
        assert!(!zero_plug.checkpoint());
    }

    let mut plug = Durable::with_checkpoint_every(MemStore::default(), 3);
    assert!(!plug.checkpoint());
    assert!(!plug.checkpoint());
    assert!(plug.checkpoint());
    assert!(!plug.checkpoint());
    assert!(!plug.checkpoint());
    assert!(plug.checkpoint());
}

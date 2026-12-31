// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Property tests for `Tables` JSON round-trip, strict malformed-JSON rejection, and
//! `check_keys` / `rt_tables` enforcement.

use proptest::prelude::*;
use runtara_lisp_rt::abi::rt_tables;
use runtara_lisp_rt::tables::{Entry, Group, IdFrom, RequiredInput, Site, Tables};

fn arb_step_id(idx: usize) -> impl Strategy<Value = String> {
    prop::string::string_regex("[a-z][a-z0-9-]{0,12}")
        .expect("valid regex")
        .prop_map(move |base| format!("{base}-{idx}"))
}

/// Generate a well-formed `Tables` tree whose groups have unique step IDs, valid parent
/// chains, well-typed paths (`Pass(ancestor)` / `Branch`), and per-group site ordinals.
fn arb_valid_tables() -> impl Strategy<Value = Tables> {
    (
        1usize..=6,
        prop::collection::vec(0usize..=2, 1..=6),
        prop::option::of("[a-z0-9_-]{0,16}"),
    )
        .prop_flat_map(|(n_groups, sites_per_group, carried)| {
            let ids: Vec<_> = (0..n_groups).map(arb_step_id).collect();
            let flags =
                prop::collection::vec((any::<bool>(), any::<bool>(), any::<bool>()), n_groups);
            let nesting = prop::collection::vec((any::<bool>(), any::<bool>()), n_groups);
            (ids, flags, nesting, Just(sites_per_group), Just(carried))
        })
        .prop_map(|(ids, flags, nesting, sites_per_group, carried)| {
            let mut groups: Vec<Group> = Vec::with_capacity(ids.len());
            for (i, step_id) in ids.into_iter().enumerate() {
                let (named, result_used, caught) = flags[i];
                let (nest_under_prev, has_pass) = nesting[i];
                let (parent, path) = if i > 0 && nest_under_prev {
                    let parent_id = (i - 1) as u32;
                    let mut p = groups[parent_id as usize].path.clone();
                    if has_pass {
                        p.push(Entry::Pass(parent_id));
                    } else {
                        p.push(Entry::Branch);
                    }
                    (Some(parent_id), p)
                } else {
                    (None, Vec::new())
                };
                groups.push(Group {
                    step_id,
                    kind: "Call".to_string(),
                    effect: Some("store/get".to_string()),
                    name: named.then(|| format!("Step {i}")),
                    path,
                    parent,
                    id_from: if named { IdFrom::Name } else { IdFrom::Derived },
                    result_used,
                    caught,
                    seq_rank: 0,
                    pass_modes: Vec::new(),
                });
            }

            let mut sites = Vec::new();
            for (gid, g) in groups.iter().enumerate() {
                let count = sites_per_group[gid % sites_per_group.len()];
                for ordinal in 0..count {
                    sites.push(Site {
                        effect: "store/get".to_string(),
                        group: Some(gid as u32),
                        ordinal: ordinal as u32,
                        path: g.path.clone(),
                        required: if ordinal == 0 {
                            vec![RequiredInput {
                                name: "id".to_string(),
                                data_type: "string".to_string(),
                            }]
                        } else {
                            Vec::new()
                        },
                        seq_rank: 0,
                    });
                }
            }

            Tables {
                sites,
                groups,
                fails: Vec::new(),
                branches: Vec::new(),
                carried,
            }
        })
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 128,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// Every valid `Tables` round-trips identically through `to_json` / `parse`, passes
    /// `check_keys`, and loads cleanly via `rt_tables`.
    #[test]
    fn valid_tables_roundtrip_and_pass_rt_tables(tables in arb_valid_tables()) {
        prop_assert_eq!(tables.check_keys(), Ok(()));
        let json_bytes = tables.to_json().to_string().into_bytes();
        let parsed = Tables::parse(&json_bytes).expect("valid tables parse");
        prop_assert_eq!(&parsed, &tables);

        // SAFETY: `json_bytes` is valid for its length.
        let ok = unsafe { rt_tables(json_bytes.as_ptr(), json_bytes.len() as u32) };
        prop_assert_eq!(ok, 1, "rt_tables refused valid tables");
    }

    /// Duplicate sibling step IDs, uncounted loop passes, or duplicate site ordinals are
    /// always rejected by both `check_keys` and `rt_tables`.
    #[test]
    fn colliding_tables_are_rejected_by_check_keys_and_rt_tables(
        step_id in "[a-z][a-z0-9-]{0,12}",
        kind in 0u8..3,
    ) {
        let make_group = |id: &str, path: Vec<Entry>| Group {
            step_id: id.to_string(),
            kind: "Call".to_string(),
            effect: Some("store/get".to_string()),
            name: None,
            path,
            parent: None,
            id_from: IdFrom::Name,
            result_used: true,
            caught: false,
            seq_rank: 0,
            pass_modes: Vec::new(),
        };
        let bad = match kind {
            // Two root groups with identical step_id.
            0 => Tables {
                groups: vec![make_group(&step_id, vec![]), make_group(&step_id, vec![])],
                ..Tables::default()
            },
            // A group referencing itself as a pass in its own path (uncounted loop).
            1 => Tables {
                groups: vec![make_group(&step_id, vec![Entry::Pass(0)])],
                ..Tables::default()
            },
            // Two sites in one group sharing ordinal 0.
            _ => Tables {
                groups: vec![make_group(&step_id, vec![])],
                sites: vec![
                    Site {
                        effect: "store/get".to_string(),
                        group: Some(0),
                        ordinal: 0,
                        path: vec![],
                        required: vec![],
                        seq_rank: 0,
                    },
                    Site {
                        effect: "store/get".to_string(),
                        group: Some(0),
                        ordinal: 0,
                        path: vec![],
                        required: vec![],
                        seq_rank: 0,
                    },
                ],
                fails: Vec::new(),
                branches: Vec::new(),
                carried: None,
            },
        };
        prop_assert!(bad.check_keys().is_err(), "expected check_keys error for {bad:?}");
        let bytes = bad.to_json().to_string().into_bytes();
        // SAFETY: `bytes` is valid for its length.
        let ok = unsafe { rt_tables(bytes.as_ptr(), bytes.len() as u32) };
        prop_assert_eq!(ok, 0, "rt_tables unexpectedly accepted colliding tables");
    }

    /// Arbitrary malformed bytes or invalid JSON path entries never panic in `Tables::parse`
    /// or `rt_tables`, and bad path entries are rejected rather than coerced to `Branch`.
    #[test]
    fn malformed_tables_json_fails_cleanly_without_panicking(
        raw in prop::collection::vec(any::<u8>(), 0..128),
        bad_entry in prop_oneof![
            Just("\"str\"".to_string()),
            Just("true".to_string()),
            Just("-1".to_string()),
            Just("4294967296".to_string()),
            Just("{}".to_string()),
        ],
    ) {
        let _ = Tables::parse(&raw);
        // SAFETY: `raw` is readable for its length.
        let _ = unsafe { rt_tables(raw.as_ptr(), raw.len() as u32) };

        let bad_path_json = format!(
            r#"{{"sites":[],"groups":[{{"stepId":"a","kind":"Call","path":[{bad_entry}]}}]}}"#
        );
        prop_assert!(
            Tables::parse(bad_path_json.as_bytes()).is_err(),
            "bad path entry `{bad_entry}` was silently accepted"
        );
    }
}

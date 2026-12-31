// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The values a snapshot holds (`runtara_lisp_rt::snapshot`): every value with an exact form
//! comes back as it was, through the bytes a store keeps; a deferred error comes back one
//! value wherever it was held, with whether it was raised; and what the exact form would
//! change is refused.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use num_bigint::BigInt;
use proptest::prelude::*;
use runtara_lisp_rt::snapshot::{
    Unencodable, apply_raised, decode, decode_with_ancestors, encode, encode_with_ancestors,
};
use runtara_lisp_rt::value::{Deferred, RMap, RSet, RValue, RVector};

/// Whether `a` and `b` are the same value, with every deferred error the same one.
fn same(a: &RValue, b: &RValue) -> bool {
    match (a, b) {
        (RValue::Nil, RValue::Nil) => true,
        (RValue::Bool(x), RValue::Bool(y)) => x == y,
        (RValue::Long(x), RValue::Long(y)) => x == y,
        (RValue::BigInt(x), RValue::BigInt(y)) => x == y,
        (RValue::Double(x), RValue::Double(y)) => x.to_bits() == y.to_bits(),
        (RValue::Str(x), RValue::Str(y)) => x == y,
        (RValue::Vector(x), RValue::Vector(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(l, r)| same(l, r))
        }
        (RValue::Set(x), RValue::Set(y)) => {
            let (xs, ys) = (x.iter(), y.iter());
            xs.len() == ys.len() && xs.into_iter().zip(ys).all(|(l, r)| same(l, r))
        }
        (RValue::Map(x), RValue::Map(y)) => {
            let (xs, ys) = (x.iter(), y.iter());
            xs.len() == ys.len()
                && xs
                    .into_iter()
                    .zip(ys)
                    .all(|((lk, lv), (rk, rv))| same(lk, rk) && same(lv, rv))
        }
        (RValue::DeferredError(x), RValue::DeferredError(y)) => {
            x.id() == y.id() && x.was_raised() == y.was_raised() && same(x.error(), y.error())
        }
        _ => false,
    }
}

/// Through the bytes a store would keep.
fn round_trip(values: &[RValue]) -> Vec<RValue> {
    let bytes = serde_json::to_vec(&encode(values).expect("encodable")).unwrap();
    decode(&serde_json::from_slice(&bytes).unwrap()).expect("decodes")
}

fn arb_rvalue() -> impl Strategy<Value = RValue> {
    let leaf = prop_oneof![
        Just(RValue::Nil),
        any::<bool>().prop_map(RValue::Bool),
        any::<i64>().prop_map(RValue::Long),
        (any::<i128>(), any::<i64>()).prop_map(|(a, b)| {
            RValue::BigInt(BigInt::from(a) * BigInt::from(1_000_000_000_000_000_000i64) + b)
        }),
        (-1000i64..=1000).prop_map(|n| RValue::BigInt(BigInt::from(n))),
        prop_oneof![
            Just(RValue::Double(-0.0)),
            Just(RValue::Double(3.0)),
            Just(RValue::Double(1e20)),
            (-1e12f64..1e12f64).prop_map(RValue::Double),
        ],
        "[a-zA-Z0-9_ :~-]{0,16}".prop_map(|s| RValue::Str(s.into())),
    ];
    leaf.prop_recursive(3, 32, 6, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..6)
                .prop_map(|v| RValue::Vector(RVector::from(v))),
            prop::collection::vec(inner.clone(), 0..6).prop_map(|items| {
                let mut set = RSet::new();
                for item in items {
                    set.conj(item);
                }
                RValue::Set(set)
            }),
            prop::collection::vec((inner.clone(), inner.clone()), 0..6).prop_map(|pairs| {
                let mut map = RMap::new();
                for (k, v) in pairs {
                    map.assoc(k, v);
                }
                RValue::Map(map)
            }),
            inner.prop_map(RValue::deferred),
        ]
    })
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn every_encodable_value_comes_back_as_it_was(values in prop::collection::vec(arb_rvalue(), 0..5)) {
        let back = round_trip(&values);
        prop_assert_eq!(back.len(), values.len());
        for (before, after) in values.iter().zip(&back) {
            prop_assert!(same(before, after), "{before:?}\n  came back as\n{after:?}");
        }
    }
}

#[test]
fn a_deferred_error_held_twice_comes_back_one_value() {
    let error = RValue::deferred(RValue::Str("GONE".into()));
    let in_vector = RValue::Vector(RVector::from(vec![error.clone(), RValue::Long(1)]));
    let back = round_trip(&[error.clone(), in_vector, error]);
    let RValue::DeferredError(first) = &back[0] else {
        panic!("{back:?}")
    };
    let RValue::Vector(items) = &back[1] else {
        panic!("{back:?}")
    };
    let RValue::DeferredError(inside) = items.iter().next().unwrap() else {
        panic!("{back:?}")
    };
    let RValue::DeferredError(third) = &back[2] else {
        panic!("{back:?}")
    };
    assert!(Rc::ptr_eq(first, inside) && Rc::ptr_eq(first, third));
    // Raising one copy raises them all, as before the snapshot.
    assert!(!third.was_raised());
    first.raise();
    assert!(inside.was_raised() && third.was_raised());
}

#[test]
fn two_deferred_errors_alike_stay_two() {
    let a = RValue::deferred(RValue::Long(1));
    let b = RValue::deferred(RValue::Long(1));
    let back = round_trip(&[a, b]);
    let (RValue::DeferredError(a), RValue::DeferredError(b)) = (&back[0], &back[1]) else {
        panic!("{back:?}")
    };
    assert!(!Rc::ptr_eq(a, b));
}

#[test]
fn whether_a_deferred_error_was_raised_is_kept() {
    let error = RValue::deferred(RValue::Nil);
    let RValue::DeferredError(d) = &error else {
        unreachable!()
    };
    d.raise();
    let back = round_trip(&[error]);
    let RValue::DeferredError(d) = &back[0] else {
        panic!("{back:?}")
    };
    assert!(d.was_raised());
}

#[test]
fn a_deferred_error_inside_another_is_written_first() {
    let inner = RValue::deferred(RValue::Long(7));
    let outer = RValue::deferred(RValue::Vector(RVector::from(vec![inner.clone()])));
    let encoded = encode(&[outer.clone(), inner.clone()]).unwrap();
    assert_eq!(encoded["deferred"][0][0], serde_json::json!(7));
    let back = round_trip(&[outer, inner]);
    let RValue::DeferredError(outer) = &back[0] else {
        panic!("{back:?}")
    };
    let RValue::Vector(items) = outer.error() else {
        panic!("{back:?}")
    };
    let (RValue::DeferredError(held), RValue::DeferredError(inner)) =
        (items.iter().next().unwrap(), &back[1])
    else {
        panic!("{back:?}")
    };
    assert!(Rc::ptr_eq(held, inner));
}

#[test]
fn nan_and_the_infinities_have_no_snapshot() {
    for f in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let nested = RValue::Vector(RVector::from(vec![RValue::Long(1), RValue::Double(f)]));
        assert_eq!(encode(&[nested]), Err(Unencodable::NonFinite));
        assert_eq!(
            encode(&[RValue::deferred(RValue::Double(f))]),
            Err(Unencodable::NonFinite)
        );
    }
}

#[test]
fn a_damaged_snapshot_is_refused() {
    for bad in [
        serde_json::json!({}),
        serde_json::json!({"values": [], "deferred": [[1]]}),
        serde_json::json!({"values": [{"~d": 0}], "deferred": []}),
        serde_json::json!({"values": [{"~m": [[1]]}], "deferred": []}),
    ] {
        assert!(decode(&bad).is_err(), "{bad}");
    }
}

/// Round-trip `values` through JSON bytes using `encode_with_ancestors` / `decode_with_ancestors`.
fn round_trip_with_ancestors(
    values: &[RValue],
    ancestors: &HashSet<Rc<str>>,
    deferred_by_id: &mut HashMap<Rc<str>, Rc<Deferred>>,
) -> (serde_json::Value, Vec<RValue>) {
    let encoded = encode_with_ancestors(values, ancestors).expect("encodable");
    let bytes = serde_json::to_vec(&encoded).unwrap();
    let reparsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let decoded = decode_with_ancestors(&reparsed, deferred_by_id).expect("decodes");
    (reparsed, decoded)
}

/// Collect every `Rc<Deferred>` reachable in `value`.
fn collect_deferred(value: &RValue, out: &mut Vec<Rc<Deferred>>) {
    match value {
        RValue::Vector(items) => {
            for item in items {
                collect_deferred(item, out);
            }
        }
        RValue::Set(set) => {
            for item in set.iter() {
                collect_deferred(item, out);
            }
        }
        RValue::Map(map) => {
            for (k, v) in map.iter() {
                collect_deferred(k, out);
                collect_deferred(v, out);
            }
        }
        RValue::DeferredError(d) => {
            collect_deferred(d.error(), out);
            out.push(Rc::clone(d));
        }
        _ => {}
    }
}

#[test]
fn identified_deferred_round_trips_with_deterministic_id_and_json_shape() {
    let inner = RValue::deferred_with_id("f-inner", RValue::Str("INNER".into()));
    let outer = RValue::deferred_with_id(
        "f-outer",
        RValue::Vector(RVector::from(vec![inner.clone()])),
    );
    let raised = RValue::deferred_with_id("f-raised", RValue::Long(42));
    if let RValue::DeferredError(d) = &raised {
        let _ = d.raise();
    }

    let values = [outer.clone(), inner.clone(), raised.clone(), outer.clone()];
    let mut by_id = HashMap::new();
    let (encoded, back) = round_trip_with_ancestors(&values, &HashSet::new(), &mut by_id);

    // Inner must precede outer in `"deferred"`, and each identified entry carries `{id, error, raised}`.
    let deferred = encoded["deferred"].as_array().unwrap();
    assert_eq!(deferred.len(), 3);
    assert_eq!(
        deferred[0],
        serde_json::json!({"id": "f-inner", "error": "INNER", "raised": false})
    );
    assert_eq!(
        deferred[1],
        serde_json::json!({"id": "f-outer", "error": [{"~d": 0}], "raised": false})
    );
    assert_eq!(
        deferred[2],
        serde_json::json!({"id": "f-raised", "error": 42, "raised": true})
    );
    assert_eq!(
        encoded["values"],
        serde_json::json!([{"~d": 1}, {"~d": 0}, {"~d": 2}, {"~d": 1}])
    );

    assert_eq!(back.len(), 4);
    for (before, after) in values.iter().zip(&back) {
        assert!(same(before, after));
    }
    let RValue::DeferredError(d_outer_0) = &back[0] else {
        panic!()
    };
    let RValue::DeferredError(d_inner) = &back[1] else {
        panic!()
    };
    let RValue::DeferredError(d_raised) = &back[2] else {
        panic!()
    };
    let RValue::DeferredError(d_outer_3) = &back[3] else {
        panic!()
    };
    assert!(Rc::ptr_eq(d_outer_0, d_outer_3));
    assert!(Rc::ptr_eq(d_outer_0, &by_id["f-outer"]));
    assert!(Rc::ptr_eq(d_inner, &by_id["f-inner"]));
    assert!(Rc::ptr_eq(d_raised, &by_id["f-raised"]));
    assert!(d_raised.was_raised());
    assert!(!d_inner.was_raised());
}

#[test]
fn child_snapshot_references_ancestor_deferred_without_duplication() {
    let mut payload = RMap::new();
    payload.assoc(RValue::Str("code".into()), RValue::Str("TIMEOUT".into()));
    let p1 = RValue::deferred_with_id("p1", RValue::Map(payload));
    let p2 = RValue::deferred_with_id("p2", RValue::Str("BOOM".into()));

    let mut by_id = HashMap::new();
    let (_, parent_vals) =
        round_trip_with_ancestors(&[p1.clone(), p2.clone()], &HashSet::new(), &mut by_id);

    // Child holds p1, p2 inside a vector, and a new deferred error whose payload holds p2.
    let child_own = RValue::deferred_with_id("c1", RValue::Vector(RVector::from(vec![p2.clone()])));
    let mut ancestors = HashSet::new();
    ancestors.insert(Rc::from("p1"));
    ancestors.insert(Rc::from("p2"));

    let (child_snap, child_vals) = round_trip_with_ancestors(
        &[p1, RValue::Vector(RVector::from(vec![p2])), child_own],
        &ancestors,
        &mut by_id,
    );

    // Zero payload duplication for p1 and p2: only c1 appears in child's `"deferred"` table.
    let child_deferred = child_snap["deferred"].as_array().unwrap();
    assert_eq!(child_deferred.len(), 1);
    assert_eq!(child_deferred[0]["id"], "c1");
    assert_eq!(
        child_deferred[0]["error"],
        serde_json::json!([{"~d": "p2"}])
    );
    assert_eq!(
        child_snap["values"],
        serde_json::json!([{"~d": "p1"}, [{"~d": "p2"}], {"~d": 0}])
    );

    let RValue::DeferredError(parent_p1) = &parent_vals[0] else {
        panic!()
    };
    let RValue::DeferredError(parent_p2) = &parent_vals[1] else {
        panic!()
    };
    let RValue::DeferredError(child_p1) = &child_vals[0] else {
        panic!()
    };
    let RValue::Vector(child_vec) = &child_vals[1] else {
        panic!()
    };
    let RValue::DeferredError(child_p2) = child_vec.iter().next().unwrap() else {
        panic!()
    };
    let RValue::DeferredError(child_c1) = &child_vals[2] else {
        panic!()
    };
    let RValue::Vector(c1_err_vec) = child_c1.error() else {
        panic!()
    };
    let RValue::DeferredError(c1_inner_p2) = c1_err_vec.iter().next().unwrap() else {
        panic!()
    };

    assert!(Rc::ptr_eq(parent_p1, child_p1));
    assert!(Rc::ptr_eq(parent_p2, child_p2));
    assert!(Rc::ptr_eq(parent_p2, c1_inner_p2));

    // Re-decoding an identified entry with `raised: true` merges monotonically into the existing Rc.
    let raised_reencode = serde_json::json!({
        "values": [{"~d": 0}],
        "deferred": [{"id": "p1", "error": {"~m": [["code", "TIMEOUT"]]}, "raised": true}],
    });
    let redecoded = decode_with_ancestors(&raised_reencode, &mut by_id).unwrap();
    let RValue::DeferredError(re_p1) = &redecoded[0] else {
        panic!()
    };
    assert!(Rc::ptr_eq(parent_p1, re_p1));
    assert!(parent_p1.was_raised());
}

#[test]
fn apply_raised_updates_shared_deferred_monotonically_idempotently_across_nested_branches() {
    let root_d = RValue::deferred_with_id("root-f", RValue::Str("R".into()));
    let child_d = RValue::deferred_with_id("child-f", RValue::Str("C".into()));
    let grand_d = RValue::deferred_with_id("grand-f", RValue::Str("G".into()));

    let mut by_id = HashMap::new();
    let (_, root_vals) =
        round_trip_with_ancestors(std::slice::from_ref(&root_d), &HashSet::new(), &mut by_id);

    let mut child_anc = HashSet::new();
    child_anc.insert(Rc::from("root-f"));
    let (_, child_vals) =
        round_trip_with_ancestors(&[root_d.clone(), child_d.clone()], &child_anc, &mut by_id);

    let mut grand_anc = child_anc.clone();
    grand_anc.insert(Rc::from("child-f"));
    let (_, grand_vals) =
        round_trip_with_ancestors(&[root_d.clone(), child_d, grand_d], &grand_anc, &mut by_id);
    let (_, sibling_vals) = round_trip_with_ancestors(&[root_d], &grand_anc, &mut by_id);

    let unwrap_d = |v: &RValue| match v {
        RValue::DeferredError(d) => Rc::clone(d),
        _ => panic!("expected DeferredError"),
    };
    let r_root = unwrap_d(&root_vals[0]);
    let r_child = unwrap_d(&child_vals[0]);
    let c_child = unwrap_d(&child_vals[1]);
    let r_grand = unwrap_d(&grand_vals[0]);
    let c_grand = unwrap_d(&grand_vals[1]);
    let g_grand = unwrap_d(&grand_vals[2]);
    let r_sibling = unwrap_d(&sibling_vals[0]);

    assert!(Rc::ptr_eq(&r_root, &r_child));
    assert!(Rc::ptr_eq(&r_root, &r_grand));
    assert!(Rc::ptr_eq(&r_root, &r_sibling));
    assert!(Rc::ptr_eq(&c_child, &c_grand));
    assert!(!r_root.was_raised() && !c_child.was_raised() && !g_grand.was_raised());

    // Empty raised list leaves all unraised.
    apply_raised(&[], &by_id);
    assert!(!r_root.was_raised() && !c_child.was_raised() && !g_grand.was_raised());

    // Raising in grandchild updates child & sibling monotonically; unknown IDs are ignored.
    apply_raised(&["child-f".to_string(), "unknown-id".to_string()], &by_id);
    assert!(!r_root.was_raised());
    assert!(c_child.was_raised());
    assert!(c_grand.was_raised());
    assert!(!g_grand.was_raised());

    // Idempotent on repeat and monotone against subsequent empty `apply_raised`.
    apply_raised(&["child-f".to_string()], &by_id);
    apply_raised(&[], &by_id);
    assert!(c_child.was_raised());
    assert!(c_grand.was_raised());

    // Raising root in a sibling branch propagates to root, child, and grandchild.
    apply_raised(&["root-f".to_string()], &by_id);
    assert!(r_root.was_raised());
    assert!(r_child.was_raised());
    assert!(r_grand.was_raised());
    assert!(r_sibling.was_raised());
}

#[test]
fn missing_ancestor_id_and_malformed_identified_entries_are_rejected() {
    let mut by_id = HashMap::new();
    let (_, _) = round_trip_with_ancestors(
        &[RValue::deferred_with_id("known", RValue::Long(1))],
        &HashSet::new(),
        &mut by_id,
    );

    for bad in [
        serde_json::json!({"values": [{"~d": "missing"}], "deferred": []}),
        serde_json::json!({"values": [[{"~d": "missing"}]], "deferred": []}),
        serde_json::json!({"values": [{"~s": [{"~d": "missing"}]}], "deferred": []}),
        serde_json::json!({"values": [{"~m": [["k", {"~d": "missing"}]]}], "deferred": []}),
        serde_json::json!({
            "values": [{"~d": 0}],
            "deferred": [{"id": "c", "error": {"~d": "missing"}, "raised": false}]
        }),
        serde_json::json!({
            "values": [],
            "deferred": [{"error": 1, "raised": false}]
        }),
        serde_json::json!({
            "values": [],
            "deferred": [{"id": 123, "error": 1, "raised": false}]
        }),
        serde_json::json!({
            "values": [],
            "deferred": [{"id": "x", "raised": false}]
        }),
        serde_json::json!({
            "values": [],
            "deferred": [{"id": "x", "error": 1}]
        }),
        serde_json::json!({
            "values": [],
            "deferred": [{"id": "x", "error": 1, "raised": "yes"}]
        }),
    ] {
        assert!(decode_with_ancestors(&bad, &mut by_id).is_err(), "{bad}");
    }
}

fn arb_ancestor_pool() -> impl Strategy<Value = Vec<(String, RValue, bool)>> {
    let ids = ["a0", "a1", "a2", "a3"];
    prop::collection::vec((any::<bool>(), arb_rvalue()), ids.len()).prop_map(move |entries| {
        ids.iter()
            .zip(entries)
            .map(|(id, (raised, err))| ((*id).to_string(), err, raised))
            .collect()
    })
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn identified_and_ancestor_snapshots_round_trip_with_sharing_and_monotone_raised(
        pool in arb_ancestor_pool(),
        in_ancestors in prop::collection::vec(any::<bool>(), 4),
        extra_child in prop::collection::vec(arb_rvalue(), 0..3),
        raised_seq in prop::collection::vec(prop::collection::vec(0usize..6, 0..4), 1..4),
    ) {
        let mut parent_values = Vec::with_capacity(pool.len());
        let mut parent_deferred = Vec::with_capacity(pool.len());
        for (id, err, raised) in &pool {
            let rv = RValue::deferred_with_id(id.as_str(), err.clone());
            if let RValue::DeferredError(d) = &rv {
                if *raised {
                    let _ = d.raise();
                }
                parent_deferred.push(Rc::clone(d));
            }
            parent_values.push(rv);
        }

        let mut ancestors = HashSet::new();
        for ((id, _, _), include) in pool.iter().zip(&in_ancestors) {
            if *include {
                ancestors.insert(Rc::from(id.as_str()));
            }
        }

        // Child holds all parent deferred errors (some wrapped in a vector/map) plus fresh values.
        let mut child_values = vec![
            parent_values[0].clone(),
            RValue::Vector(RVector::from(parent_values[1..].to_vec())),
        ];
        child_values.extend(extra_child);

        let mut by_id = HashMap::new();
        let (_, decoded_parent) =
            round_trip_with_ancestors(&parent_values, &HashSet::new(), &mut by_id);
        let (child_snap, decoded_child) =
            round_trip_with_ancestors(&child_values, &ancestors, &mut by_id);

        for (before, after) in parent_values.iter().zip(&decoded_parent) {
            prop_assert!(same(before, after));
        }
        for (before, after) in child_values.iter().zip(&decoded_child) {
            prop_assert!(same(before, after));
        }

        // Zero duplication: no ancestor ID appears in child's `"deferred"` table.
        for entry in child_snap["deferred"].as_array().unwrap() {
            if let Some(id) = entry.get("id").and_then(|v| v.as_str()) {
                prop_assert!(!ancestors.contains(id), "ancestor {id} duplicated in child");
            }
        }

        // Shared `Rc<Deferred>` instances between parent, child, and `by_id`.
        let mut child_all = Vec::new();
        for v in &decoded_child {
            collect_deferred(v, &mut child_all);
        }
        for p in &decoded_parent {
            let RValue::DeferredError(pd) = p else {
                unreachable!()
            };
            let id = pd.id().unwrap();
            prop_assert!(Rc::ptr_eq(pd, &by_id[id]));
            for cd in &child_all {
                if cd.id() == Some(id) {
                    prop_assert!(Rc::ptr_eq(pd, cd));
                }
            }
        }

        // `apply_raised` is monotone (`false -> true`) and idempotent across waves of IDs.
        let mut expected: HashMap<String, bool> = pool
            .iter()
            .map(|(id, _, r)| (id.clone(), *r))
            .collect();
        for wave in raised_seq {
            let ids: Vec<String> = wave
                .into_iter()
                .map(|idx| match idx {
                    i if i < pool.len() => pool[i].0.clone(),
                    _ => format!("missing-{idx}"),
                })
                .collect();
            for id in &ids {
                if let Some(flag) = expected.get_mut(id) {
                    *flag = true;
                }
            }
            apply_raised(&ids, &by_id);
            apply_raised(&ids, &by_id);
            for (id, want) in &expected {
                prop_assert_eq!(by_id[id.as_str()].was_raised(), *want);
            }
            for p in &decoded_parent {
                let RValue::DeferredError(pd) = p else {
                    unreachable!()
                };
                prop_assert_eq!(pd.was_raised(), expected[pd.id().unwrap()]);
            }
        }
    }

    #[test]
    fn unknown_ancestor_id_always_fails_to_decode(
        id in "[a-z][a-z0-9-]{0,12}",
        wrap in 0u8..4,
    ) {
        let mut by_id = HashMap::new();
        let (_, _) = round_trip_with_ancestors(
            &[RValue::deferred_with_id("known-only", RValue::Nil)],
            &HashSet::new(),
            &mut by_id,
        );
        prop_assume!(id != "known-only");
        let ref_val = serde_json::json!({"~d": id});
        let val = match wrap {
            0 => ref_val,
            1 => serde_json::json!([ref_val]),
            2 => serde_json::json!({"~s": [ref_val]}),
            _ => serde_json::json!({"~m": [["k", ref_val]]}),
        };
        let snap = serde_json::json!({"values": [val], "deferred": []});
        prop_assert!(decode_with_ancestors(&snap, &mut by_id).is_err());
    }
}

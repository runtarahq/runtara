// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Property tests for `RValue` exact encoding (`encode_exact`/`decode_exact`) and persistent
//! copy-on-write sharing invariants on `RVector`, `RMap`, and `RSet`.

use num_bigint::BigInt;
use proptest::prelude::*;
use runtara_lisp_rt::value::{RMap, RSet, RValue, RVector, decode_exact, encode_exact};

fn rvalue_identical(a: &RValue, b: &RValue) -> bool {
    match (a, b) {
        (RValue::Nil, RValue::Nil) => true,
        (RValue::Bool(x), RValue::Bool(y)) => x == y,
        (RValue::Long(x), RValue::Long(y)) => x == y,
        (RValue::BigInt(x), RValue::BigInt(y)) => x == y,
        (RValue::Double(x), RValue::Double(y)) => x.to_bits() == y.to_bits(),
        (RValue::Str(x), RValue::Str(y)) => x == y,
        (RValue::Vector(x), RValue::Vector(y)) => {
            x.len() == y.len() && x.iter().zip(y.iter()).all(|(l, r)| rvalue_identical(l, r))
        }
        (RValue::Set(x), RValue::Set(y)) => {
            let (xs, ys) = (x.iter(), y.iter());
            xs.len() == ys.len() && xs.into_iter().zip(ys).all(|(l, r)| rvalue_identical(l, r))
        }
        (RValue::Map(x), RValue::Map(y)) => {
            let (xs, ys) = (x.iter(), y.iter());
            xs.len() == ys.len()
                && xs.into_iter().zip(ys).all(|((lk, lv), (rk, rv))| {
                    rvalue_identical(lk, rk) && rvalue_identical(lv, rv)
                })
        }
        _ => false,
    }
}

fn arb_rvalue() -> impl Strategy<Value = RValue> {
    let leaf = prop_oneof![
        Just(RValue::Nil),
        any::<bool>().prop_map(RValue::Bool),
        any::<i64>().prop_map(RValue::Long),
        // Small BigInts (must stay BigInt, not downgrade to Long) AND huge BigInts (> u64::MAX).
        prop_oneof![
            (-1000i64..=1000i64).prop_map(|n| RValue::BigInt(BigInt::from(n))),
            (any::<i128>(), any::<i64>()).prop_map(|(a, b)| {
                let big =
                    BigInt::from(a) * BigInt::from(1_000_000_000_000_000_000i64) + BigInt::from(b);
                RValue::BigInt(big)
            }),
        ],
        // Finite doubles including -0.0, fractional, and large whole doubles >= 2^63.
        prop_oneof![
            Just(RValue::Double(-0.0)),
            Just(RValue::Double(0.0)),
            Just(RValue::Double(1e20)),
            Just(RValue::Double(-1e25)),
            (-1e12f64..1e12f64)
                .prop_filter("finite", |f| f.is_finite())
                .prop_map(RValue::Double),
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
            prop::collection::vec((inner.clone(), inner), 0..6).prop_map(|pairs| {
                let mut map = RMap::new();
                for (k, v) in pairs {
                    map.assoc(k, v);
                }
                RValue::Map(map)
            }),
        ]
    })
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 128,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// `decode_exact(encode_exact(v))` must be `identical` to `v` for every finite `RValue`,
    /// preserving `BigInt` vs `Long`, large whole `Double` (`1e20`), `Set`, and arbitrary `Map`
    /// keys and insertion order.
    #[test]
    fn encode_exact_decode_exact_roundtrip(v in arb_rvalue()) {
        let encoded = encode_exact(&v).expect("a value with an exact form");
        let decoded = decode_exact(&encoded)
            .unwrap_or_else(|e| panic!("decode_exact failed for {v:?} -> {encoded}: {e}"));
        prop_assert!(
            rvalue_identical(&v, &decoded),
            "round-trip mismatch:\n  orig:    {:?}\n  encoded: {}\n  decoded: {:?}",
            v,
            encoded,
            decoded
        );
    }

    /// Persistent `RVector` clones must never observe mutations made through other clones.
    #[test]
    fn rvector_sharing_matches_reference_model(
        ops in prop::collection::vec((0u8..4, 0usize..8, -50i64..50i64), 1..40)
    ) {
        let mut rv = RVector::new();
        let mut model: Vec<i64> = Vec::new();
        let mut snapshots: Vec<(RVector, Vec<i64>)> = Vec::new();

        for (op, idx, val) in ops {
            match op {
                0 => {
                    rv.push(RValue::Long(val));
                    model.push(val);
                }
                1 if !model.is_empty() => {
                    let i = idx % model.len();
                    rv.set(i, RValue::Long(val));
                    model[i] = val;
                }
                2 => {
                    snapshots.push((rv.clone(), model.clone()));
                }
                _ if !model.is_empty() => {
                    let start = idx % model.len();
                    let end = (start + 2).min(model.len());
                    let sliced_rv = rv.slice(start, end);
                    let sliced_model = model[start..end].to_vec();
                    snapshots.push((sliced_rv, sliced_model));
                }
                _ => {}
            }
        }
        snapshots.push((rv, model));

        for (actual, expected) in snapshots {
            let actual_vals: Vec<i64> = actual
                .iter()
                .map(|v| match v {
                    RValue::Long(n) => *n,
                    other => panic!("expected Long, got {other:?}"),
                })
                .collect();
            prop_assert_eq!(actual_vals, expected);
        }
    }

    /// Persistent `RMap` clones must never observe mutations made through other clones, and must
    /// preserve insertion order across `assoc`/`dissoc`.
    #[test]
    fn rmap_sharing_matches_reference_model(
        ops in prop::collection::vec((0u8..3, 0i64..8, -100i64..100i64), 1..40)
    ) {
        let mut rm = RMap::new();
        let mut model: Vec<(i64, i64)> = Vec::new();
        let mut snapshots: Vec<(RMap, Vec<(i64, i64)>)> = Vec::new();

        for (op, k, v) in ops {
            match op {
                0 => {
                    rm.assoc(RValue::Long(k), RValue::Long(v));
                    if let Some(entry) = model.iter_mut().find(|(ek, _)| *ek == k) {
                        entry.1 = v;
                    } else {
                        model.push((k, v));
                    }
                }
                1 => {
                    rm.dissoc(&RValue::Long(k));
                    model.retain(|(ek, _)| *ek != k);
                }
                _ => {
                    snapshots.push((rm.clone(), model.clone()));
                }
            }
        }
        snapshots.push((rm, model));

        for (actual, expected) in snapshots {
            let actual_pairs: Vec<(i64, i64)> = actual
                .iter()
                .into_iter()
                .map(|(k, v)| match (k, v) {
                    (RValue::Long(kn), RValue::Long(vn)) => (*kn, *vn),
                    other => panic!("expected (Long, Long), got {other:?}"),
                })
                .collect();
            prop_assert_eq!(actual_pairs, expected);
        }
    }

    /// Persistent `RSet` clones must never observe mutations made through other clones, and must
    /// preserve insertion order across `conj`.
    #[test]
    fn rset_sharing_matches_reference_model(
        ops in prop::collection::vec((0u8..2, 0i64..10), 1..40)
    ) {
        let mut rs = RSet::new();
        let mut model: Vec<i64> = Vec::new();
        let mut snapshots: Vec<(RSet, Vec<i64>)> = Vec::new();

        for (op, v) in ops {
            match op {
                0 => {
                    rs.conj(RValue::Long(v));
                    if !model.contains(&v) {
                        model.push(v);
                    }
                }
                _ => {
                    snapshots.push((rs.clone(), model.clone()));
                }
            }
        }
        snapshots.push((rs, model));

        for (actual, expected) in snapshots {
            let actual_vals: Vec<i64> = actual
                .iter()
                .into_iter()
                .map(|v| match v {
                    RValue::Long(n) => *n,
                    other => panic!("expected Long, got {other:?}"),
                })
                .collect();
            prop_assert_eq!(actual_vals, expected);
        }
    }
}

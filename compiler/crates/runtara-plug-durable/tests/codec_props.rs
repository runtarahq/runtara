// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Property tests for the durable record envelope codec and fail-closed `Durable` hooks.

use std::collections::BTreeMap;

use proptest::prelude::*;
use runtara_lisp_rt::hook::{Before, GroupEnter, Hook, Place};
use runtara_lisp_rt::tables::{self, Group, Site, Tables};
use runtara_plug_durable::{
    Durable, RECORD_VERSION, RecordError, RecordKind, Store, decode_record, encode_capture,
    encode_error, encode_skipped, encode_value, group_meta,
};

#[derive(Default)]
struct MemStore(BTreeMap<Vec<u8>, Vec<u8>>);

impl Store for MemStore {
    fn get(&mut self, key: &[u8]) -> Option<Vec<u8>> {
        self.0.get(key).cloned()
    }

    fn put(&mut self, key: &[u8], value: &[u8]) {
        self.0.insert(key.to_vec(), value.to_vec());
    }
}

fn setup_tables(effect: &str, kind: &str) {
    tables::set(Tables {
        sites: vec![Site {
            effect: effect.to_string(),
            group: Some(0),
            ordinal: 0,
            path: Vec::new(),
            required: Vec::new(),
            seq_rank: 0,
        }],
        groups: vec![Group {
            step_id: "step".to_string(),
            kind: kind.to_string(),
            effect: Some(effect.to_string()),
            name: None,
            path: Vec::new(),
            parent: None,
            id_from: tables::IdFrom::Name,
            result_used: true,
            caught: false,
            seq_rank: 0,
            pass_modes: Vec::new(),
        }],
        fails: Vec::new(),
        branches: Vec::new(),
        carried: None,
    });
}

fn arb_meta() -> impl Strategy<Value = String> {
    prop::string::string_regex("[a-zA-Z0-9_./:-]{0,64}").expect("valid regex")
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// Encoding any `(kind, meta, payload)` and decoding it back recovers the exact fields,
    /// and distinct inputs never encode to identical bytes.
    #[test]
    fn envelope_roundtrips_and_is_injective(
        kind_a in 0u8..4,
        meta_a in arb_meta(),
        payload_a in prop::collection::vec(any::<u8>(), 0..128),
        kind_b in 0u8..4,
        meta_b in arb_meta(),
        payload_b in prop::collection::vec(any::<u8>(), 0..128),
    ) {
        // A capture's provenance is always `capture`.
        fn encode<'a>(k: u8, m: &'a str, p: &'a [u8]) -> (RecordKind, Vec<u8>, &'a str, &'a [u8]) {
            match k {
                0 => (RecordKind::Value, encode_value(m, p), m, p),
                1 => (RecordKind::Error, encode_error(m, p), m, p),
                2 => (RecordKind::Skipped, encode_skipped(m), m, &[][..]),
                _ => (RecordKind::Capture, encode_capture(p), "capture", p),
            }
        }

        let (rk_a, enc_a, exp_meta_a, exp_payload_a) = encode(kind_a, &meta_a, &payload_a);
        let view_a = decode_record(&enc_a).expect("freshly encoded record decodes");
        prop_assert_eq!(view_a.version, RECORD_VERSION);
        prop_assert_eq!(view_a.kind, rk_a);
        prop_assert_eq!(view_a.meta, exp_meta_a);
        prop_assert_eq!(view_a.payload, exp_payload_a);

        let (rk_b, enc_b, exp_meta_b, exp_payload_b) = encode(kind_b, &meta_b, &payload_b);
        if (rk_a, exp_meta_a, exp_payload_a) != (rk_b, exp_meta_b, exp_payload_b) {
            prop_assert_ne!(enc_a, enc_b, "distinct records collided in encoding");
        }
    }

    /// Truncating any valid record inside its header or metadata, or appending bytes to a
    /// `Skipped` record, or changing its version/kind byte, always fails closed without panicking.
    #[test]
    fn mutated_or_arbitrary_bytes_fail_closed_without_panicking(
        meta in arb_meta(),
        payload in prop::collection::vec(any::<u8>(), 0..64),
        raw in prop::collection::vec(any::<u8>(), 0..128),
        bad_version in any::<u8>().prop_filter("not the current version", |v| *v != RECORD_VERSION),
        bad_kind in any::<u8>().prop_filter("not v/e/s/c", |k| !matches!(*k, b'v' | b'e' | b's' | b'c')),
        extra in prop::collection::vec(any::<u8>(), 1..16),
    ) {
        // 1. Arbitrary byte slices never panic.
        let _ = decode_record(&raw);

        // 2. Truncated header / metadata always fails.
        let valid = encode_value(&meta, &payload);
        let header_end = 4 + meta.len();
        for cut in 0..header_end {
            prop_assert!(
                decode_record(&valid[..cut]).is_err(),
                "truncated record at {cut}/{header_end} unexpectedly decoded"
            );
        }

        // 3. Bad version byte always returns UnsupportedVersion.
        let mut wrong_ver = valid.clone();
        wrong_ver[0] = bad_version;
        prop_assert_eq!(
            decode_record(&wrong_ver),
            Err(RecordError::UnsupportedVersion(bad_version))
        );

        // 4. Bad kind byte always returns UnknownKind.
        let mut wrong_kind = valid;
        wrong_kind[1] = bad_kind;
        prop_assert_eq!(
            decode_record(&wrong_kind),
            Err(RecordError::UnknownKind(bad_kind))
        );

        // 5. Trailing payload on Skipped always returns UnexpectedSkippedPayload.
        let mut bad_skipped = encode_skipped(&meta);
        bad_skipped.extend_from_slice(&extra);
        prop_assert_eq!(
            decode_record(&bad_skipped),
            Err(RecordError::UnexpectedSkippedPayload)
        );
    }

    /// Any invalid envelope or provenance mismatch on a site or group forces `Durable` to
    /// abort fail-closed with the expected structured JSON code.
    #[test]
    fn durable_plug_aborts_on_any_provenance_mismatch_or_bad_bytes(
        expected_effect in "[a-z]{2,8}/[a-z]{2,8}",
        found_effect in "[a-z]{2,8}/[a-z]{2,8}",
        payload in prop::collection::vec(any::<u8>(), 0..32),
        corrupt in prop::collection::vec(any::<u8>(), 0..64),
    ) {
        setup_tables(&expected_effect, "Call");
        let mut plug = Durable::new(MemStore::default());
        let site = Place { id: 0, path: &[] };
        let group = Place { id: 0, path: &[] };

        if decode_record(&corrupt).is_err() {
            plug.store().put(b"step_e0", &corrupt);
            match plug.before_effect(site, None, b"{}") {
                Before::Abort(msg) => {
                    let text = String::from_utf8(msg).expect("valid utf8");
                    prop_assert!(text.contains("RECORD_FORMAT_INCOMPATIBLE"), "{text}");
                }
                other => prop_assert!(false, "expected format abort, got {other:?}"),
            }
            plug.store().put(b"step", &corrupt);
            match plug.group_enter(group) {
                GroupEnter::Abort(msg) => {
                    let text = String::from_utf8(msg).expect("valid utf8");
                    prop_assert!(text.contains("RECORD_FORMAT_INCOMPATIBLE"), "{text}");
                }
                other => prop_assert!(false, "expected group format abort, got {other:?}"),
            }
        }

        if expected_effect != found_effect {
            plug.store()
                .put(b"step_e0", &encode_value(&found_effect, &payload));
            match plug.before_effect(site, None, b"{}") {
                Before::Abort(msg) => {
                    let text = String::from_utf8(msg).expect("valid utf8");
                    prop_assert!(text.contains("RECORD_PROVENANCE_MISMATCH"), "{text}");
                }
                other => prop_assert!(false, "expected site provenance abort, got {other:?}"),
            }

            let wrong_group_meta = group_meta("Call", Some(&found_effect));
            plug.store()
                .put(b"step", &encode_value(&wrong_group_meta, &payload));
            match plug.group_enter(group) {
                GroupEnter::Abort(msg) => {
                    let text = String::from_utf8(msg).expect("valid utf8");
                    prop_assert!(text.contains("RECORD_PROVENANCE_MISMATCH"), "{text}");
                }
                other => prop_assert!(false, "expected group provenance abort, got {other:?}"),
            }
        }
    }
}

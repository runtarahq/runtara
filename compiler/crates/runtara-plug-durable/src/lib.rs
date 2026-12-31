// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The durable plug: every effect's outcome is recorded in a store the first time, and taken
//! from the store after.
//!
//! A program that suspends, or stops for any reason, is run again from its start over the
//! same store. Each effect that already has an outcome is not called again; the program
//! reaches the point it stopped at with the same values and carries on.
//!
//! - An error is recorded as a value is, so a call that failed is not made again.
//! - A group's outcome is recorded when its body ends, and its body is skipped after.
//! - "Not yet" records nothing and suspends the program.
//! - What the program held where it suspended, its capture, is kept under the run's key
//!   `_c`, replacing the one before. A run resumes from it where it can: it goes straight to
//!   where the capture was taken, and replays only what was recorded after. It cannot where
//!   a step around that place has ended since, whose records the store may have dropped;
//!   the run then replays from its start.
//! - Every record's payload is the runtime's exact encoding of the value or the error, an
//!   effect's as a group's.
//! - Every record is wrapped in a versioned v2 envelope carrying its provenance (`meta`),
//!   and `Durable` fails closed (`Abort`) on corrupt, unversioned, unknown-version, or
//!   provenance-mismatched records.
//!
//! The plug needs two things of its host, [`Store::get`] and [`Store::put`]. An embedder's
//! own plug may wrap this one: it is an ordinary [`Hook`].
//!
//! Records are kept under durability keys (`runtara_durable_keys`), built from the place
//! and the program's tables: a group's under its step's frame path, `each-order~3.charge`,
//! and an effect site's under the frame path where it is, with its per-group ordinal,
//! `each-order~3.charge_e0`.

use std::collections::HashSet;
use std::fmt;

use runtara_durable_keys as keys;
use runtara_lisp_rt::hook::{
    After, Before, GroupEnter, GroupOutcome, Hook, Outcome, Place, Settled,
};
use runtara_lisp_rt::tables;

/// Current binary envelope version for durable records. Version 2 holds every payload in the
/// runtime's exact encoding; version 1 held an effect's as its import's JSON, and is refused.
///
/// Layout:
/// `[version: u8 = 0x02] [kind: u8 = b'v'|b'e'|b's'|b'c'] [meta_len: u16 LE] [meta: UTF-8]
/// [payload]`
pub const RECORD_VERSION: u8 = 2;

const KIND_VALUE: u8 = b'v';
const KIND_ERROR: u8 = b'e';
const KIND_SKIPPED: u8 = b's';
const KIND_CAPTURE: u8 = b'c';

/// The provenance of a capture record.
const CAPTURE_META: &str = "capture";

/// The kind of outcome stored in a durable record envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordKind {
    Value,
    Error,
    Skipped,
    /// What the program held where it suspended: kept under the run's key, `_c`.
    Capture,
}

/// Decoded view over a durable record envelope of the current `RECORD_VERSION`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordView<'a> {
    pub version: u8,
    pub kind: RecordKind,
    pub meta: &'a str,
    pub payload: &'a [u8],
}

/// Why a stored record could not be decoded as a valid durable record of the current `RECORD_VERSION`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordError {
    Empty,
    UnsupportedVersion(u8),
    UnknownKind(u8),
    Truncated,
    InvalidMetaUtf8,
    UnexpectedSkippedPayload,
}

impl fmt::Display for RecordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "durable record is empty"),
            Self::UnsupportedVersion(v) => {
                write!(
                    f,
                    "unsupported durable record version {v} (expected {RECORD_VERSION})"
                )
            }
            Self::UnknownKind(k) => write!(f, "unknown durable record kind byte 0x{k:02x}"),
            Self::Truncated => write!(f, "durable record header is truncated"),
            Self::InvalidMetaUtf8 => write!(f, "durable record provenance metadata is not UTF-8"),
            Self::UnexpectedSkippedPayload => {
                write!(f, "durable skipped record carries an unexpected payload")
            }
        }
    }
}

impl std::error::Error for RecordError {}

/// Canonical provenance string for a group record.
///
/// Uses `"{kind}:{effect}"` when `effect` is present and differs from `kind`, or `"{kind}"`
/// otherwise (composite steps like `"Loop"`/`"Each"`, or steps whose `kind` already equals
/// their effect name).
pub fn group_meta(kind: &str, effect: Option<&str>) -> String {
    match effect {
        Some(effect) if effect != kind => format!("{kind}:{effect}"),
        _ => kind.to_string(),
    }
}

fn encode_record(kind: u8, meta: &str, payload: &[u8]) -> Vec<u8> {
    let meta_bytes = meta.as_bytes();
    let meta_len = u16::try_from(meta_bytes.len()).expect("provenance metadata fits in u16");
    let mut record = Vec::with_capacity(4 + meta_bytes.len() + payload.len());
    record.push(RECORD_VERSION);
    record.push(kind);
    record.extend_from_slice(&meta_len.to_le_bytes());
    record.extend_from_slice(meta_bytes);
    record.extend_from_slice(payload);
    record
}

/// Encode a value record carrying `meta` provenance.
pub fn encode_value(meta: &str, payload: &[u8]) -> Vec<u8> {
    encode_record(KIND_VALUE, meta, payload)
}

/// Encode an error record carrying `meta` provenance.
pub fn encode_error(meta: &str, payload: &[u8]) -> Vec<u8> {
    encode_record(KIND_ERROR, meta, payload)
}

/// Encode a skipped sentinel record carrying `meta` provenance.
pub fn encode_skipped(meta: &str) -> Vec<u8> {
    encode_record(KIND_SKIPPED, meta, &[])
}

/// Encode a capture record: what the runtime took where the program suspended.
pub fn encode_capture(payload: &[u8]) -> Vec<u8> {
    encode_record(KIND_CAPTURE, CAPTURE_META, payload)
}

/// Decode a durable record envelope of the current version. Fails closed on empty, legacy/unversioned,
/// unknown-version, truncated, or invalid records.
pub fn decode_record(bytes: &[u8]) -> Result<RecordView<'_>, RecordError> {
    let Some((&version, rest)) = bytes.split_first() else {
        return Err(RecordError::Empty);
    };
    if version != RECORD_VERSION {
        return Err(RecordError::UnsupportedVersion(version));
    }
    if rest.len() < 3 {
        return Err(RecordError::Truncated);
    }
    let kind = match rest[0] {
        KIND_VALUE => RecordKind::Value,
        KIND_ERROR => RecordKind::Error,
        KIND_SKIPPED => RecordKind::Skipped,
        KIND_CAPTURE => RecordKind::Capture,
        other => return Err(RecordError::UnknownKind(other)),
    };
    let meta_len = u16::from_le_bytes([rest[1], rest[2]]) as usize;
    let body = &rest[3..];
    if body.len() < meta_len {
        return Err(RecordError::Truncated);
    }
    let meta = std::str::from_utf8(&body[..meta_len]).map_err(|_| RecordError::InvalidMetaUtf8)?;
    let payload = &body[meta_len..];
    if kind == RecordKind::Skipped && !payload.is_empty() {
        return Err(RecordError::UnexpectedSkippedPayload);
    }
    Ok(RecordView {
        version,
        kind,
        meta,
        payload,
    })
}

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn format_abort(key: &[u8], err: &RecordError) -> Vec<u8> {
    let key_text = String::from_utf8_lossy(key);
    let message = format!("incompatible durable record at `{key_text}`: {err}");
    let mut json = String::from("{\"code\":\"RECORD_FORMAT_INCOMPATIBLE\",\"message\":");
    push_json_str(&mut json, &message);
    json.push_str(",\"key\":");
    push_json_str(&mut json, &key_text);
    json.push('}');
    json.into_bytes()
}

fn provenance_abort(key: &[u8], expected: &str, found: &str) -> Vec<u8> {
    let key_text = String::from_utf8_lossy(key);
    let message = format!(
        "durable record provenance mismatch at `{key_text}`: expected `{expected}`, found `{found}`"
    );
    let mut json = String::from("{\"code\":\"RECORD_PROVENANCE_MISMATCH\",\"message\":");
    push_json_str(&mut json, &message);
    json.push_str(",\"key\":");
    push_json_str(&mut json, &key_text);
    json.push_str(",\"expected\":");
    push_json_str(&mut json, expected);
    json.push_str(",\"found\":");
    push_json_str(&mut json, found);
    json.push('}');
    json.into_bytes()
}

/// Where outcomes are kept: a map from a key to bytes that outlives a run.
pub trait Store {
    fn get(&mut self, key: &[u8]) -> Option<Vec<u8>>;
    fn put(&mut self, key: &[u8], value: &[u8]);

    /// Optional prefix scan for stores supporting range reads. Returning `None` falls back
    /// to key-by-key `get` calls.
    fn get_prefix(&mut self, _prefix: &[u8]) -> Option<Vec<(Vec<u8>, Vec<u8>)>> {
        None
    }

    /// Optional batch write. Defaults to sequential single-key `put` calls.
    fn put_batch(&mut self, entries: &[(&[u8], &[u8])]) {
        for (k, v) in entries {
            self.put(k, v);
        }
    }
}

/// The durable plug over a store.
pub struct Durable<S> {
    store: S,
    /// Effect sites whose outcomes "before effect" took from the store: "after effect" does not
    /// record them again. Tracked as a set so overlapping `waves_ahead` calls do not overwrite
    /// earlier entries.
    replayed: HashSet<(u32, Vec<u32>)>,
    /// Optional periodic checkpoint interval (every `N` completed ordered effect calls).
    checkpoint_every: Option<u64>,
    /// Completed ordered effect calls since the last checkpoint signal.
    calls_since_checkpoint: u64,
}

/// The key a group's outcome is recorded under, in the running program: its step's frame
/// path, such as `each-order~3.charge`.
///
/// # Panics
///
/// Where the program's tables do not describe the place. The compiler writes tables that
/// describe every place it calls the hook with.
pub fn group_key(group: Place<'_>) -> Vec<u8> {
    tables::with_keys(|tables| keys::group_key(group.id, group.path, tables, None))
        .unwrap_or_else(|e| panic!("group {}: {e}", group.id))
        .to_string()
        .into_bytes()
}

/// The key an effect site's outcome is recorded under, in the running program: the frame
/// path where it is and its per-group ordinal, such as `each-order~3.charge_e0`.
///
/// # Panics
///
/// As [`group_key`].
pub fn site_key(site: Place<'_>) -> Vec<u8> {
    tables::with_keys(|tables| keys::site_key(site.id, site.path, tables))
        .unwrap_or_else(|e| panic!("site {}: {e}", site.id))
        .to_string()
        .into_bytes()
}

/// A record of the wrong kind where an outcome is kept: the store is not this plug's.
fn misplaced(key: &[u8]) -> Vec<u8> {
    format_abort(key, &RecordError::UnknownKind(KIND_CAPTURE))
}

fn site_meta(site_id: u32) -> String {
    tables::with(|t| {
        t.sites
            .get(site_id as usize)
            .map(|s| s.effect.clone())
            .unwrap_or_default()
    })
}

fn site_meta_matches(site_id: u32, found: &str) -> Result<(), String> {
    tables::with(|t| {
        let expected = t
            .sites
            .get(site_id as usize)
            .map_or("", |s| s.effect.as_str());
        if expected == found {
            Ok(())
        } else {
            Err(expected.to_string())
        }
    })
}

fn group_expected_meta(group_id: u32) -> String {
    tables::with(|t| {
        t.groups
            .get(group_id as usize)
            .map(|g| group_meta(&g.kind, g.effect.as_deref()))
            .unwrap_or_default()
    })
}

impl<S: Store> Durable<S> {
    pub fn new(store: S) -> Self {
        Self {
            store,
            replayed: HashSet::new(),
            checkpoint_every: None,
            calls_since_checkpoint: 0,
        }
    }

    /// Construct a durable plug that signals [`Hook::checkpoint`] after every `every`
    /// completed ordered effect calls (`every == 0` disables periodic checkpoints).
    pub fn with_checkpoint_every(store: S, every: u64) -> Self {
        Self {
            store,
            replayed: HashSet::new(),
            checkpoint_every: (every > 0).then_some(every),
            calls_since_checkpoint: 0,
        }
    }

    /// The store, for a plug that wraps this one.
    pub fn store(&mut self) -> &mut S {
        &mut self.store
    }
}

impl<S: Store> Hook for Durable<S> {
    fn before_effect(&mut self, site: Place<'_>, _expiry: Option<i64>, _: &[u8]) -> Before {
        if !self.replayed.is_empty() {
            self.replayed.remove(&(site.id, site.path.to_vec()));
        }
        let key = site_key(site);
        let Some(stored) = self.store.get(&key) else {
            return Before::Run;
        };
        let view = match decode_record(&stored) {
            Ok(view) => view,
            Err(err) => return Before::Abort(format_abort(&key, &err)),
        };
        if let Err(expected) = site_meta_matches(site.id, view.meta) {
            return Before::Abort(provenance_abort(&key, &expected, view.meta));
        }
        match view.kind {
            RecordKind::Value => {
                self.replayed.insert((site.id, site.path.to_vec()));
                Before::Use(Outcome::Value(view.payload.to_vec()))
            }
            RecordKind::Error => {
                self.replayed.insert((site.id, site.path.to_vec()));
                Before::Use(Outcome::Error(view.payload.to_vec()))
            }
            RecordKind::Skipped => Before::Skipped,
            RecordKind::Capture => Before::Abort(misplaced(&key)),
        }
    }

    fn after_effect(&mut self, site: Place<'_>, settled: Settled<'_>) -> After {
        let replayed =
            !self.replayed.is_empty() && self.replayed.remove(&(site.id, site.path.to_vec()));
        match settled {
            Settled::Outcome(outcome) => {
                if !replayed {
                    let meta = site_meta(site.id);
                    let record = match outcome {
                        Outcome::Value(bytes) => encode_value(&meta, bytes),
                        Outcome::Error(bytes) => encode_error(&meta, bytes),
                    };
                    self.store.put(&site_key(site), &record);
                }
                After::Continue(outcome.clone())
            }
            Settled::NotYet { .. } => After::Suspend,
        }
    }

    fn group_enter(&mut self, group: Place<'_>) -> GroupEnter {
        let key = group_key(group);
        let Some(stored) = self.store.get(&key) else {
            return GroupEnter::Run;
        };
        let view = match decode_record(&stored) {
            Ok(view) => view,
            Err(err) => return GroupEnter::Abort(format_abort(&key, &err)),
        };
        let expected = group_expected_meta(group.id);
        if view.meta != expected {
            return GroupEnter::Abort(provenance_abort(&key, &expected, view.meta));
        }
        match view.kind {
            RecordKind::Value => GroupEnter::Skip(GroupOutcome::Value(view.payload.to_vec())),
            RecordKind::Error => GroupEnter::Skip(GroupOutcome::Error(view.payload.to_vec())),
            RecordKind::Skipped => GroupEnter::Skipped,
            RecordKind::Capture => GroupEnter::Abort(misplaced(&key)),
        }
    }

    fn group_exit(&mut self, group: Place<'_>, outcome: &GroupOutcome) {
        let meta = group_expected_meta(group.id);
        let record = match outcome {
            GroupOutcome::Value(bytes) => encode_value(&meta, bytes),
            GroupOutcome::Error(bytes) => encode_error(&meta, bytes),
        };
        self.store.put(&group_key(group), &record);
    }

    fn checkpoint(&mut self) -> bool {
        let Some(every) = self.checkpoint_every else {
            return false;
        };
        self.calls_since_checkpoint += 1;
        if self.calls_since_checkpoint >= every {
            self.calls_since_checkpoint = 0;
            true
        } else {
            false
        }
    }

    fn put_pair(&mut self, key: &[u8], pair: &[u8]) {
        self.store.put(key, &encode_capture(pair));
    }

    fn get_pair(&mut self, key: &[u8], branch_path: &[u32]) -> Option<Vec<u8>> {
        let stored = self.store.get(key)?;
        let view = decode_record(&stored).ok()?;
        if view.kind != RecordKind::Capture {
            return None;
        }
        let taken: serde_json::Value = serde_json::from_slice(view.payload).ok()?;
        if taken.get("ended").is_some() {
            return Some(view.payload.to_vec());
        }
        let branch = u32::try_from(taken.get("branch")?.as_u64()?).ok()?;
        let pc = u32::try_from(taken.get("pc")?.as_u64()?).ok()?;
        let local_path: Vec<u32> = taken
            .get("path")?
            .as_array()?
            .iter()
            .map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()))
            .collect::<Option<Vec<_>>>()?;

        let smeta_check = tables::with(|t| {
            let bmeta = t.branch(branch)?;
            let smeta = bmeta.states.get(&pc)?;
            let mut groups_to_check: Vec<u32> = smeta.open_groups.clone();
            let mut next_ancestor = match (bmeta.is_each_item, bmeta.group) {
                (true, Some(g)) => Some(g),
                (false, Some(g)) => t.groups.get(g as usize).and_then(|gr| gr.parent),
                (_, None) => None,
            };
            while let Some(gid) = next_ancestor {
                if !groups_to_check.contains(&gid) {
                    groups_to_check.push(gid);
                }
                next_ancestor = t.groups.get(gid as usize).and_then(|gr| gr.parent);
            }
            Some(groups_to_check)
        })?;

        let mut full_path = Vec::with_capacity(branch_path.len() + local_path.len());
        full_path.extend_from_slice(branch_path);
        full_path.extend_from_slice(&local_path);

        for gid in smeta_check {
            let gkey = tables::with(|t| {
                let gmeta = t.groups.get(gid as usize)?;
                let prefix = full_path.get(..gmeta.path.len())?;
                tables::with_keys(|kt| keys::group_key(gid, prefix, kt, None)).ok()
            })?;
            if self.store.get(gkey.to_string().as_bytes()).is_some() {
                return None;
            }
        }
        Some(view.payload.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    use runtara_lisp_rt::tables::{Entry, Tables};

    #[derive(Default)]
    struct Memory {
        records: BTreeMap<Vec<u8>, Vec<u8>>,
        puts: usize,
    }

    impl Store for Memory {
        fn get(&mut self, key: &[u8]) -> Option<Vec<u8>> {
            self.records.get(key).cloned()
        }

        fn put(&mut self, key: &[u8], value: &[u8]) {
            self.puts += 1;
            self.records.insert(key.to_vec(), value.to_vec());
        }
    }

    /// A site in step `charge`, inside a loop step whose passes each run parallel bodies.
    const SITE: Place<'static> = Place {
        id: 3,
        path: &[0, 2],
    };

    /// The plug with the tables of a program: step `each-order` around step `charge`, and
    /// steps `save` and `notify` at the root. Sites 0 to 2 are outside every step, and site
    /// 3 is `charge`'s.
    fn plug() -> Durable<Memory> {
        let group = |step_id: &str, parent, path: Vec<Entry>| tables::Group {
            step_id: step_id.to_string(),
            kind: "Call".to_string(),
            effect: Some("store/get-order".to_string()),
            name: None,
            path,
            parent,
            id_from: tables::IdFrom::Name,
            result_used: true,
            caught: false,
            seq_rank: 0,
            pass_modes: Vec::new(),
        };
        let site = |group, ordinal, path: Vec<Entry>| tables::Site {
            effect: "store/get-order".to_string(),
            group,
            ordinal,
            path,
            required: Vec::new(),
            seq_rank: 0,
        };
        // `charge` is the step of a parallel body inside a pass of `each-order`.
        tables::set(Tables {
            sites: vec![
                site(None, 0, vec![]),
                site(None, 1, vec![]),
                site(None, 2, vec![]),
                site(Some(1), 0, vec![Entry::Pass(0), Entry::Branch]),
            ],
            groups: vec![
                group("each-order", None, vec![]),
                group("charge", Some(0), vec![Entry::Pass(0), Entry::Branch]),
                group("save", None, vec![]),
                group("notify", None, vec![]),
            ],
            fails: Vec::new(),
            branches: Vec::new(),
            carried: None,
        });
        Durable::new(Memory::default())
    }

    #[test]
    fn a_key_names_the_steps_around_the_place_and_their_passes() {
        let _ = plug();
        assert_eq!(site_key(SITE), b"each-order~0.charge_e0");
        assert_eq!(
            group_key(Place {
                id: 1,
                path: &[4, 1]
            }),
            b"each-order~4.charge"
        );
        assert_eq!(group_key(Place { id: 0, path: &[] }), b"each-order");
        assert_eq!(site_key(Place { id: 2, path: &[] }), b"_e2");
    }

    #[test]
    fn an_outcome_is_recorded_once_and_replayed_after() {
        let mut plug = plug();
        assert_eq!(plug.before_effect(SITE, None, b"{}"), Before::Run);
        let value = Outcome::Value(b"1".to_vec());
        assert_eq!(
            plug.after_effect(SITE, Settled::Outcome(&value)),
            After::Continue(value.clone())
        );
        // On the next run the store answers, and nothing is written again.
        assert_eq!(
            plug.before_effect(SITE, None, b"{}"),
            Before::Use(value.clone())
        );
        assert_eq!(
            plug.after_effect(SITE, Settled::Outcome(&value)),
            After::Continue(value)
        );
        assert_eq!(plug.store().puts, 1);
        // Another pass through the same site is another record.
        let other = Place {
            id: 3,
            path: &[1, 0],
        };
        assert_eq!(plug.before_effect(other, None, b"{}"), Before::Run);
    }

    #[test]
    fn an_error_is_recorded_like_a_value() {
        let mut plug = plug();
        let error = Outcome::Error(b"{\"code\":\"GONE\"}".to_vec());
        plug.before_effect(SITE, None, b"{}");
        plug.after_effect(SITE, Settled::Outcome(&error));
        assert_eq!(plug.before_effect(SITE, None, b"{}"), Before::Use(error));
    }

    #[test]
    fn not_yet_suspends_and_records_nothing() {
        let mut plug = plug();
        plug.before_effect(SITE, None, b"{}");
        assert_eq!(
            plug.after_effect(SITE, Settled::NotYet { wake: b"timer" }),
            After::Suspend
        );
        assert_eq!(plug.store().puts, 0);
        assert_eq!(plug.before_effect(SITE, None, b"{}"), Before::Run);
    }

    #[test]
    fn a_group_that_ended_is_skipped_with_its_outcome() {
        let mut plug = plug();
        let group = Place { id: 2, path: &[] };
        assert_eq!(plug.group_enter(group), GroupEnter::Run);
        plug.group_exit(group, &GroupOutcome::Value(b"[1,2]".to_vec()));
        assert_eq!(
            plug.group_enter(group),
            GroupEnter::Skip(GroupOutcome::Value(b"[1,2]".to_vec()))
        );
        // A group and an effect site with the same id do not share a record.
        assert_eq!(plug.before_effect(group, None, b"{}"), Before::Run);
        let failed = Place { id: 3, path: &[] };
        plug.group_exit(failed, &GroupOutcome::Error(b"boom".to_vec()));
        assert_eq!(
            plug.group_enter(failed),
            GroupEnter::Skip(GroupOutcome::Error(b"boom".to_vec()))
        );
    }

    #[test]
    fn skipped_records_and_codec_round_trip() {
        let mut plug = plug();
        let group = Place { id: 2, path: &[] };
        let meta = group_meta("Call", Some("store/get-order"));
        let bytes = encode_skipped(&meta);
        let view = decode_record(&bytes).unwrap();
        assert_eq!(view.version, RECORD_VERSION);
        assert_eq!(view.kind, RecordKind::Skipped);
        assert_eq!(view.meta, meta);
        assert!(view.payload.is_empty());

        // A skipped record carrying trailing bytes is rejected fail-closed.
        let mut bad_skipped = bytes.clone();
        bad_skipped.push(b'!');
        assert_eq!(
            decode_record(&bad_skipped),
            Err(RecordError::UnexpectedSkippedPayload)
        );
        plug.store().put(b"save", &bad_skipped);
        assert!(matches!(plug.group_enter(group), GroupEnter::Abort(_)));

        plug.store().put(b"save", &bytes);
        assert_eq!(plug.group_enter(group), GroupEnter::Skipped);

        plug.store().put(
            b"each-order~0.charge_e0",
            &encode_skipped("store/get-order"),
        );
        assert_eq!(plug.before_effect(SITE, None, b"{}"), Before::Skipped);
    }

    #[test]
    fn incompatible_or_mismatched_records_abort_fail_closed() {
        let mut plug = plug();
        // Empty, legacy v0, corrupt, version 1 (an effect's payload as its import's JSON)
        // and unknown-version records all fail closed.
        let v1 = [&[1, b'v', 15, 0][..], b"store/get-order", b"{\"total\":1}"].concat();
        for bad in [
            &b""[..],
            &b"v1"[..],
            &b"?x"[..],
            &v1[..],
            &[3, b'v', 0, 0][..],
        ] {
            plug.store().put(b"each-order~0.charge_e0", bad);
            let Before::Abort(payload) = plug.before_effect(SITE, None, b"{}") else {
                panic!("expected abort for {bad:?}");
            };
            let text = String::from_utf8(payload).unwrap();
            assert!(text.contains("RECORD_FORMAT_INCOMPATIBLE"), "{text}");
        }
        // Provenance mismatch on a site or group also fails closed.
        plug.store().put(
            b"each-order~0.charge_e0",
            &encode_value("billing/charge-full", b"1"),
        );
        let Before::Abort(payload) = plug.before_effect(SITE, None, b"{}") else {
            panic!("expected provenance mismatch abort");
        };
        let text = String::from_utf8(payload).unwrap();
        assert!(text.contains("RECORD_PROVENANCE_MISMATCH"), "{text}");

        let group = Place { id: 2, path: &[] };
        plug.store().put(
            b"save",
            &encode_value(&group_meta("Call", Some("billing/charge-full")), b"1"),
        );
        let GroupEnter::Abort(payload) = plug.group_enter(group) else {
            panic!("expected group provenance mismatch abort");
        };
        let text = String::from_utf8(payload).unwrap();
        assert!(text.contains("RECORD_PROVENANCE_MISMATCH"), "{text}");
    }

    #[test]
    fn store_optional_prefix_and_batch_defaults_work() {
        let mut mem = Memory::default();
        assert!(mem.get_prefix(b"a").is_none());
        mem.put_batch(&[(b"k1", b"v1"), (b"k2", b"v2")]);
        assert_eq!(mem.puts, 2);
        assert_eq!(mem.get(b"k1"), Some(b"v1".to_vec()));
        assert_eq!(mem.get(b"k2"), Some(b"v2".to_vec()));
    }
}

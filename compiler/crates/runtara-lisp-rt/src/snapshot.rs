// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The values a snapshot holds: the encoding of the values live where a program suspended.
//!
//! A value is in its exact encoding ([`crate::value::encode_exact`]), with two differences:
//!
//! - **A deferred error is carried, with its identity.** Its copies share whether an `@` has
//!   raised it, and a failure no `@` raised fails the `let` that holds it: two copies must
//!   be one after decoding, as they were before. Each deferred error is written once, in a
//!   table, and every place that holds it is `{"~d": index}`.
//! - **What the exact encoding would change is refused.** It writes NaN and the infinities
//!   as `null`, which a record may accept and a snapshot may not: a program restored from
//!   one must hold what it held. Such a value has no snapshot, and the program is replayed.
//!
//! ```json
//! {"values": [1, {"~d": 0}, [{"~d": 0}]], "deferred": [[{"~m": [["code", "GONE"]]}, false]]}
//! ```
//!
//! A deferred error's own error may hold another; the one inside is written first, so an
//! entry refers only to entries before it.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use serde_json::{Map, Number, Value};

use crate::value::{Deferred, RMap, RSet, RValue, ValueError};

/// Why values have no snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unencodable {
    /// NaN or an infinity: the exact encoding has no form for it.
    NonFinite,
}

impl std::fmt::Display for Unencodable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NonFinite => f.write_str("NaN and infinity have no exact form"),
        }
    }
}

/// `values`, in order, as a snapshot holds them.
pub fn encode(values: &[RValue]) -> Result<Value, Unencodable> {
    encode_with_ancestors(values, &HashSet::new())
}

/// `values`, in order, as a snapshot holds them, referencing any deferred error whose id is in
/// `ancestors` directly by `{"~d": "<id>"}` without duplicating it in `"deferred"`.
pub fn encode_with_ancestors(
    values: &[RValue],
    ancestors: &HashSet<Rc<str>>,
) -> Result<Value, Unencodable> {
    let mut encoder = Encoder::new(ancestors);
    let mut encoded = Vec::with_capacity(values.len());
    for v in values {
        encoded.push(encoder.value(v)?);
    }
    let mut out = Map::new();
    out.insert("values".into(), Value::Array(encoded));
    out.insert("deferred".into(), Value::Array(encoder.deferred));
    Ok(Value::Object(out))
}

#[inline(never)]
fn refuse(why: &str) -> ValueError {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = why;
        ValueError("invalid snapshot values".to_string())
    }
    #[cfg(not(target_arch = "wasm32"))]
    ValueError(format!("a snapshot's values: {why}"))
}

/// The values [`encode`] wrote, with each deferred error shared where it was.
pub fn decode(snapshot: &Value) -> Result<Vec<RValue>, ValueError> {
    let mut deferred_by_id = HashMap::new();
    decode_with_ancestors(snapshot, &mut deferred_by_id)
}

/// The values [`encode_with_ancestors`] wrote, resolving `{"~d": "<id>"}` references against
/// `deferred_by_id` and registering newly encountered identified deferred errors in it.
pub fn decode_with_ancestors(
    snapshot: &Value,
    deferred_by_id: &mut HashMap<Rc<str>, Rc<Deferred>>,
) -> Result<Vec<RValue>, ValueError> {
    let entries = snapshot
        .get("deferred")
        .and_then(Value::as_array)
        .ok_or_else(|| refuse("no `deferred` table"))?;
    let mut deferred: Vec<Rc<Deferred>> = Vec::with_capacity(entries.len());
    for entry in entries {
        if let Some(arr) = entry.as_array() {
            let [error, raised] = arr.as_slice() else {
                return Err(refuse("a deferred error is [error, raised]"));
            };
            let raised = raised
                .as_bool()
                .ok_or_else(|| refuse("a deferred error's `raised` is a boolean"))?;
            let error = decode_value(error, &deferred, deferred_by_id)?;
            deferred.push(Deferred::shared(error, raised));
        } else if let Some(obj) = entry.as_object() {
            let id_str = obj
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| refuse("a deferred error's `id` is a string"))?;
            let raised = obj
                .get("raised")
                .and_then(Value::as_bool)
                .ok_or_else(|| refuse("a deferred error's `raised` is a boolean"))?;
            let error_val = obj
                .get("error")
                .ok_or_else(|| refuse("a deferred error has no `error`"))?;
            let error = decode_value(error_val, &deferred, deferred_by_id)?;
            let id: Rc<str> = Rc::from(id_str);
            if let Some(existing) = deferred_by_id.get(&id) {
                if raised {
                    let _ = existing.raise();
                }
                deferred.push(Rc::clone(existing));
            } else {
                let d = Deferred::shared_with_id(Some(Rc::clone(&id)), error, raised);
                deferred_by_id.insert(id, Rc::clone(&d));
                deferred.push(d);
            }
        } else {
            return Err(refuse(
                "a deferred error is [error, raised] or {\"id\", \"error\", \"raised\"}",
            ));
        }
    }
    let raw_values = snapshot
        .get("values")
        .and_then(Value::as_array)
        .ok_or_else(|| refuse("no `values`"))?;
    let mut out = Vec::with_capacity(raw_values.len());
    for v in raw_values {
        out.push(decode_value(v, &deferred, deferred_by_id)?);
    }
    Ok(out)
}

/// Apply a branch's `"raised"` set onto `deferred_by_id` (monotone `false -> true`).
pub fn apply_raised(raised_ids: &[String], deferred_by_id: &HashMap<Rc<str>, Rc<Deferred>>) {
    for id in raised_ids {
        if let Some(d) = deferred_by_id.get(id.as_str()) {
            let _ = d.raise();
        }
    }
}

struct Encoder<'a> {
    ancestors: &'a HashSet<Rc<str>>,
    /// Each deferred error written, in lockstep with `deferred` (index == position in `deferred`).
    seen: Vec<*const Deferred>,
    deferred: Vec<Value>,
}

impl<'a> Encoder<'a> {
    fn new(ancestors: &'a HashSet<Rc<str>>) -> Self {
        Self {
            ancestors,
            seen: Vec::new(),
            deferred: Vec::new(),
        }
    }
}

#[inline(never)]
fn tagged(tag: &str, x: Value) -> Value {
    let mut obj = Map::new();
    obj.insert(tag.to_string(), x);
    Value::Object(obj)
}

impl Encoder<'_> {
    fn value(&mut self, v: &RValue) -> Result<Value, Unencodable> {
        Ok(match v {
            RValue::Nil => Value::Null,
            RValue::Bool(b) => Value::Bool(*b),
            RValue::Long(n) => Value::from(*n),
            RValue::BigInt(n) => tagged("~n", Value::String(n.to_string())),
            RValue::Double(f) => {
                let n = Number::from_f64(*f).ok_or(Unencodable::NonFinite)?;
                if f.fract() == 0.0 && f.abs() >= (1i64 << 53) as f64 {
                    tagged("~f", Value::Number(n))
                } else {
                    Value::Number(n)
                }
            }
            RValue::Str(s) => Value::String(s.to_string()),
            RValue::Vector(items) => {
                let mut out = Vec::with_capacity(items.len());
                for x in items {
                    out.push(self.value(x)?);
                }
                Value::Array(out)
            }
            RValue::Set(set) => {
                let mut out = Vec::with_capacity(set.len());
                for x in set.iter() {
                    out.push(self.value(x)?);
                }
                tagged("~s", Value::Array(out))
            }
            RValue::Map(map) => {
                let mut out = Vec::with_capacity(map.len());
                for (k, x) in map.iter() {
                    out.push(Value::Array(vec![self.value(k)?, self.value(x)?]));
                }
                tagged("~m", Value::Array(out))
            }
            RValue::DeferredError(d) => {
                if let Some(id) = d.id_rc()
                    && self.ancestors.contains(id)
                {
                    return Ok(tagged("~d", Value::String(id.to_string())));
                }
                let key = Rc::as_ptr(d);
                let index = match self.seen.iter().position(|p| *p == key) {
                    Some(index) => index,
                    None => {
                        // Its error first: an entry refers only to entries before it.
                        let error = self.value(d.error())?;
                        let index = self.deferred.len();
                        let entry = match d.id_rc() {
                            Some(id) => {
                                let mut obj = Map::new();
                                obj.insert("id".into(), Value::String(id.to_string()));
                                obj.insert("error".into(), error);
                                obj.insert("raised".into(), Value::Bool(d.was_raised()));
                                Value::Object(obj)
                            }
                            None => Value::Array(vec![error, Value::Bool(d.was_raised())]),
                        };
                        self.deferred.push(entry);
                        self.seen.push(key);
                        index
                    }
                };
                tagged("~d", Value::from(index))
            }
        })
    }
}

fn decode_list(
    x: &Value,
    deferred: &[Rc<Deferred>],
    deferred_by_id: &HashMap<Rc<str>, Rc<Deferred>>,
) -> Result<Vec<RValue>, ValueError> {
    let arr = x
        .as_array()
        .ok_or_else(|| refuse("a sequence is an array"))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(decode_value(item, deferred, deferred_by_id)?);
    }
    Ok(out)
}

fn decode_value(
    v: &Value,
    deferred: &[Rc<Deferred>],
    deferred_by_id: &HashMap<Rc<str>, Rc<Deferred>>,
) -> Result<RValue, ValueError> {
    Ok(match v {
        Value::Array(_) => RValue::Vector(decode_list(v, deferred, deferred_by_id)?.into()),
        Value::Object(obj) if obj.len() == 1 => {
            let (tag, x) = obj.iter().next().expect("one entry");
            match tag.as_str() {
                "~d" => {
                    if let Some(id) = x.as_str() {
                        let d = deferred_by_id
                            .get(id)
                            .ok_or_else(|| refuse("unknown ancestor deferred error"))?;
                        RValue::DeferredError(Rc::clone(d))
                    } else {
                        let index = x
                            .as_u64()
                            .and_then(|i| usize::try_from(i).ok())
                            .ok_or_else(|| refuse("a deferred error's index is a number"))?;
                        let d = deferred
                            .get(index)
                            .ok_or_else(|| refuse("a deferred error's index is past the table"))?;
                        RValue::DeferredError(Rc::clone(d))
                    }
                }
                "~s" => {
                    let items = decode_list(x, deferred, deferred_by_id)?;
                    let len = items.len();
                    RValue::Set(RSet::from_items(items, len))
                }
                "~m" => {
                    let entries = x.as_array().ok_or_else(|| refuse("a map is an array"))?;
                    let mut pairs = Vec::with_capacity(entries.len());
                    for entry in entries {
                        let [key, value] = entry.as_array().map(Vec::as_slice).unwrap_or_default()
                        else {
                            return Err(refuse("a map entry is [key, value]"));
                        };
                        pairs.push((
                            decode_value(key, deferred, deferred_by_id)?,
                            decode_value(value, deferred, deferred_by_id)?,
                        ));
                    }
                    let len = pairs.len();
                    RValue::Map(RMap::from_pairs(pairs, len))
                }
                // `~n`, `~f`, and every scalar: as the exact encoding has them.
                _ => crate::value::decode_exact(v)?,
            }
        }
        other => crate::value::decode_exact(other)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::equiv;

    #[test]
    fn encode_and_decode_preserve_unidentified_and_identified_deferred_sharing() {
        let anon = RValue::deferred(RValue::Str("anon".into()));
        let ident = RValue::deferred_with_id("f1", RValue::Str("boom".into()));
        let encoded = encode(&[anon.clone(), anon.clone(), ident.clone(), ident.clone()]).unwrap();
        let decoded = decode(&encoded).unwrap();
        assert_eq!(decoded.len(), 4);
        assert!(equiv(&decoded[0], &anon));
        assert!(equiv(&decoded[0], &decoded[1]));
        assert!(equiv(&decoded[2], &ident));
        assert!(equiv(&decoded[2], &decoded[3]));
        // Raising one copy raises its shared partner.
        let RValue::DeferredError(d0) = &decoded[0] else {
            panic!()
        };
        let RValue::DeferredError(d1) = &decoded[1] else {
            panic!()
        };
        let RValue::DeferredError(d2) = &decoded[2] else {
            panic!()
        };
        let RValue::DeferredError(d3) = &decoded[3] else {
            panic!()
        };
        assert_eq!(d2.id(), Some("f1"));
        assert!(!d1.was_raised());
        let _ = d0.raise();
        assert!(d1.was_raised());
        assert!(!d3.was_raised());
        let _ = d2.raise();
        assert!(d3.was_raised());
    }

    #[test]
    fn ancestor_references_and_apply_raised_share_one_deferred_across_pairs() {
        let parent_d = RValue::deferred_with_id("f", RValue::Str("parent-err".into()));
        let parent_snap =
            encode_with_ancestors(std::slice::from_ref(&parent_d), &HashSet::new()).unwrap();

        let mut ancestors = HashSet::new();
        ancestors.insert(Rc::from("f"));
        let child_snap = encode_with_ancestors(&[parent_d], &ancestors).unwrap();
        assert_eq!(child_snap["deferred"], serde_json::json!([]));
        assert_eq!(child_snap["values"], serde_json::json!([{"~d": "f"}]));

        let mut by_id = HashMap::new();
        let parent_vals = decode_with_ancestors(&parent_snap, &mut by_id).unwrap();
        let child_vals = decode_with_ancestors(&child_snap, &mut by_id).unwrap();

        let RValue::DeferredError(pd) = &parent_vals[0] else {
            panic!()
        };
        let RValue::DeferredError(cd) = &child_vals[0] else {
            panic!()
        };
        assert!(Rc::ptr_eq(pd, cd));
        assert!(!pd.was_raised());

        apply_raised(&["f".to_string(), "nonexistent".to_string()], &by_id);
        assert!(pd.was_raised());
        assert!(cd.was_raised());
    }

    #[test]
    fn missing_ancestor_id_fails_to_decode() {
        let snap = serde_json::json!({
            "values": [{"~d": "missing"}],
            "deferred": [],
        });
        let mut by_id = HashMap::new();
        assert!(decode_with_ancestors(&snap, &mut by_id).is_err());
    }
}

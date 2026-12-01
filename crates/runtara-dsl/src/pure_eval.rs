// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The pure evaluator: [`PureExprIr`] computed on language values ([`RValue`]).
//!
//! Every operation gives its value or refuses with an error (the cases are in
//! `tests/language_cases/cases.tsv`). References read JSON and decode it by the
//! boundary rule; the caller encodes the result ([`crate::pure_expr::eval_pure_ir`]).

use std::cmp::Ordering;
use std::collections::BTreeMap;

use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{Signed, ToPrimitive, Zero};
use serde_json::Value;

use crate::pure_expr::{CollOp, PureExprError, PureExprIr, PureExprOp, PureLetPattern};
use crate::pure_value::{
    RMap, RSet, RValue, as_i64, bigint_of, compare, compare_numbers, decode, decode_literal,
    encode, equiv, is_integer, pr_str, str_of, to_f64,
};

type Locals = BTreeMap<String, RValue>;
type Res = Result<RValue, PureExprError>;

fn invalid(op: &'static str, message: impl Into<String>) -> PureExprError {
    PureExprError::Invalid {
        op,
        message: message.into(),
    }
}

fn type_err(op: &'static str, expected: &'static str, got: &RValue) -> PureExprError {
    PureExprError::TypeError {
        op,
        expected,
        got: got.type_name(),
    }
}

/// Evaluate `expr`. `resolve_ref` answers a scope path with its JSON, which is decoded here.
pub fn eval(expr: &PureExprIr, resolve_ref: &dyn Fn(&str) -> Value, locals: &Locals) -> Res {
    let ev = |e: &PureExprIr, l: &Locals| eval(e, resolve_ref, l);
    match expr {
        PureExprIr::Lit { value } => decode_literal(value).map_err(|e| invalid("literal", e.0)),
        PureExprIr::Kw { name } => Ok(RValue::Str(name.clone())),
        PureExprIr::Big { digits } => digits
            .parse::<BigInt>()
            .map(RValue::BigInt)
            .map_err(|_| invalid("literal", format!("invalid integer `{digits}`"))),
        PureExprIr::Ref { path } => decode(&resolve_ref(path)).map_err(|e| invalid("input", e.0)),
        PureExprIr::Local { name } => Ok(locals.get(name).cloned().unwrap_or(RValue::Nil)),
        PureExprIr::Vector { items } => Ok(RValue::Vector(
            items
                .iter()
                .map(|i| ev(i, locals))
                .collect::<Result<_, _>>()?,
        )),
        PureExprIr::Set { items } => {
            let mut set = RSet::new();
            for item in items {
                set.conj(ev(item, locals)?);
            }
            Ok(RValue::Set(set))
        }
        PureExprIr::Map { entries } => {
            let mut map = RMap::new();
            for (k, v) in entries {
                map.assoc(RValue::Str(k.clone()), ev(v, locals)?);
            }
            Ok(RValue::Map(map))
        }
        PureExprIr::Entries { entries } => {
            let mut map = RMap::new();
            for (k, v) in entries {
                map.assoc(ev(k, locals)?, ev(v, locals)?);
            }
            Ok(RValue::Map(map))
        }
        PureExprIr::GetKey {
            key,
            target,
            default,
        } => {
            let target = ev(target, locals)?;
            let key = RValue::Str(key.clone());
            match get(&target, &key)? {
                Some(v) => Ok(v),
                None => match default {
                    Some(d) => ev(d, locals),
                    None => Ok(RValue::Nil),
                },
            }
        }
        PureExprIr::Call { op, args } => call(*op, args, resolve_ref, locals),
        PureExprIr::Coll {
            op,
            params,
            body,
            collection,
            init,
        } => {
            let param = |i: usize| params.get(i).map(String::as_str).unwrap_or("_");
            let items = seq_items(&ev(collection, locals)?, op.symbol())?;
            match op {
                CollOp::Filter => {
                    let mut kept = Vec::new();
                    for item in items {
                        if ev(body, &with(locals, param(0), item.clone()))?.truthy() {
                            kept.push(item);
                        }
                    }
                    Ok(RValue::Vector(kept))
                }
                CollOp::GroupBy => {
                    let mut groups = RMap::new();
                    for item in items {
                        let key = ev(body, &with(locals, param(0), item.clone()))?;
                        let mut members = match groups.get(&key) {
                            Some(RValue::Vector(v)) => v.clone(),
                            _ => Vec::new(),
                        };
                        members.push(item);
                        groups.assoc(key, RValue::Vector(members));
                    }
                    Ok(RValue::Map(groups))
                }
                CollOp::Mapv { .. } => {
                    let mut out = Vec::new();
                    for item in items {
                        out.push(ev(body, &with(locals, param(0), item))?);
                    }
                    Ok(RValue::Vector(out))
                }
                CollOp::MapIndexed { .. } => {
                    let mut out = Vec::new();
                    for (idx, item) in items.into_iter().enumerate() {
                        let mut child = with(locals, param(0), RValue::Long(idx as i64));
                        if param(1) != "_" {
                            child.insert(param(1).to_string(), item);
                        }
                        out.push(ev(body, &child)?);
                    }
                    Ok(RValue::Vector(out))
                }
                CollOp::Mapcat => {
                    let mut out = Vec::new();
                    for item in items {
                        let chunk = ev(body, &with(locals, param(0), item))?;
                        out.extend(seq_items(&chunk, "mapcat")?);
                    }
                    Ok(RValue::Vector(out))
                }
                CollOp::Some => {
                    for item in items {
                        let v = ev(body, &with(locals, param(0), item))?;
                        if v.truthy() {
                            return Ok(v);
                        }
                    }
                    Ok(RValue::Nil)
                }
                CollOp::Every => {
                    for item in items {
                        if !ev(body, &with(locals, param(0), item))?.truthy() {
                            return Ok(RValue::Bool(false));
                        }
                    }
                    Ok(RValue::Bool(true))
                }
                CollOp::SortBy => {
                    let mut keyed = Vec::new();
                    for item in items {
                        let key = ev(body, &with(locals, param(0), item.clone()))?;
                        keyed.push((key, item));
                    }
                    sort_keyed(&mut keyed)?;
                    Ok(RValue::Vector(keyed.into_iter().map(|(_, v)| v).collect()))
                }
                CollOp::Reduce { empty_identity } => {
                    let mut iter = items.into_iter();
                    let mut acc = match init {
                        Some(init) => ev(init, locals)?,
                        None => match iter.next() {
                            Some(first) => first,
                            None => {
                                return match empty_identity {
                                    Some(identity) => {
                                        decode_literal(identity).map_err(|e| invalid("reduce", e.0))
                                    }
                                    None => Err(invalid(
                                        "reduce",
                                        "an empty collection with no initial value and a \
                                         function that has no identity",
                                    )),
                                };
                            }
                        },
                    };
                    for item in iter {
                        let mut child = with(locals, param(0), acc);
                        if param(1) != "_" {
                            child.insert(param(1).to_string(), item);
                        }
                        acc = ev(body, &child)?;
                    }
                    Ok(acc)
                }
            }
        }
        PureExprIr::Let { bindings, body } => {
            let mut child = locals.clone();
            for b in bindings {
                let v = ev(&b.value, &child)?;
                bind(&b.pattern, v, resolve_ref, &mut child)?;
            }
            ev(body, &child)
        }
        PureExprIr::If {
            cond,
            then_branch,
            else_branch,
        } => {
            if ev(cond, locals)?.truthy() {
                ev(then_branch, locals)
            } else {
                match else_branch {
                    Some(e) => ev(e, locals),
                    None => Ok(RValue::Nil),
                }
            }
        }
    }
}

fn with(locals: &Locals, name: &str, value: RValue) -> Locals {
    let mut child = locals.clone();
    if name != "_" {
        child.insert(name.to_string(), value);
    }
    child
}

fn bind(
    pattern: &PureLetPattern,
    value: RValue,
    resolve_ref: &dyn Fn(&str) -> Value,
    locals: &mut Locals,
) -> Result<(), PureExprError> {
    match pattern {
        PureLetPattern::Wildcard => Ok(()),
        PureLetPattern::Ident { name } => {
            locals.insert(name.clone(), value);
            Ok(())
        }
        PureLetPattern::Keys { keys, defaults } => {
            for k in keys {
                let key = RValue::Str(k.clone());
                let found = match &value {
                    RValue::Map(m) => m.get(&key).cloned(),
                    _ => None,
                };
                let bound = match found {
                    Some(v) => v,
                    None => match defaults.get(k) {
                        Some(def) => eval(def, resolve_ref, locals)?,
                        None => RValue::Nil,
                    },
                };
                locals.insert(k.clone(), bound);
            }
            Ok(())
        }
        PureLetPattern::Vector { items, rest } => {
            let elems = match &value {
                RValue::Nil => Vec::new(),
                RValue::Vector(v) => v.clone(),
                other => return Err(type_err("let", "a vector, a sequence or nil", other)),
            };
            for (i, item) in items.iter().enumerate() {
                bind(
                    item,
                    elems.get(i).cloned().unwrap_or(RValue::Nil),
                    resolve_ref,
                    locals,
                )?;
            }
            if let Some(rest) = rest {
                let tail = if elems.len() > items.len() {
                    RValue::Vector(elems[items.len()..].to_vec())
                } else {
                    RValue::Nil
                };
                bind(rest, tail, resolve_ref, locals)?;
            }
            Ok(())
        }
    }
}

/// The elements of something `seq` walks: a vector, a set (in insertion order), a map
/// (its `[k v]` entries) or `nil`. A string would be a sequence of characters, which have no JSON
/// form, so it is refused, like anything else.
pub fn seq_items(v: &RValue, op: &'static str) -> Result<Vec<RValue>, PureExprError> {
    Ok(match v {
        RValue::Nil => Vec::new(),
        RValue::Vector(items) => items.clone(),
        RValue::Set(set) => set.iter().into_iter().cloned().collect(),
        RValue::Map(map) => map
            .iter()
            .into_iter()
            .map(|(k, v)| RValue::Vector(vec![k.clone(), v.clone()]))
            .collect(),
        RValue::Str(_) => {
            return Err(invalid(
                op,
                "a string is not a sequence here; use subs, \
                 str/split or count",
            ));
        }
        other => return Err(type_err(op, "a collection or nil", other)),
    })
}

fn sort_keyed(keyed: &mut [(RValue, RValue)]) -> Result<(), PureExprError> {
    let mut failure = None;
    keyed.sort_by(|(a, _), (b, _)| match compare(a, b) {
        Ok(o) => o,
        Err(e) => {
            failure.get_or_insert(e);
            Ordering::Equal
        }
    });
    match failure {
        Some(e) => Err(invalid("sort", e.0)),
        None => Ok(()),
    }
}

/// `get`: a map's value, a vector's element at an integer index, a set's member; `None` when
/// there is none (and for anything `get` does not look into). A string with an
/// integer index would give a character, so that is refused.
fn get(coll: &RValue, key: &RValue) -> Result<Option<RValue>, PureExprError> {
    Ok(match coll {
        RValue::Map(m) => m.get(key).cloned(),
        RValue::Set(s) => s.contains(key).then(|| key.clone()),
        RValue::Vector(v) => match as_i64(key) {
            Some(i) if i >= 0 => v.get(i as usize).cloned(),
            _ => None,
        },
        // A number key on a string would give a character.
        RValue::Str(_) if key.is_number() => {
            return Err(invalid("get", "a string's characters are not values here"));
        }
        _ => None,
    })
}

// ============================================================================
// Operator calls
// ============================================================================

fn call(
    op: PureExprOp,
    args: &[PureExprIr],
    resolve_ref: &dyn Fn(&str) -> Value,
    locals: &Locals,
) -> Res {
    let vals = args
        .iter()
        .map(|a| eval(a, resolve_ref, locals))
        .collect::<Result<Vec<_>, _>>()?;
    apply(op, vals)
}

fn arg(vals: &[RValue], i: usize) -> RValue {
    vals.get(i).cloned().unwrap_or(RValue::Nil)
}

fn bool_v(b: bool) -> Res {
    Ok(RValue::Bool(b))
}

fn string<'a>(v: &'a RValue, op: &'static str) -> Result<&'a str, PureExprError> {
    match v {
        RValue::Str(s) => Ok(s),
        other => Err(type_err(op, "a string", other)),
    }
}

fn number(v: &RValue, op: &'static str) -> Result<(), PureExprError> {
    if v.is_number() {
        Ok(())
    } else {
        Err(type_err(op, "a number", v))
    }
}

fn integer_arg(v: &RValue, op: &'static str) -> Result<i64, PureExprError> {
    match v {
        RValue::Long(n) => Ok(*n),
        RValue::BigInt(n) => n
            .to_i64()
            .ok_or_else(|| invalid(op, "integer out of range")),
        other => Err(type_err(op, "an integer", other)),
    }
}

/// Apply an eager operator to evaluated arguments.
pub fn apply(op: PureExprOp, vals: Vec<RValue>) -> Res {
    use PureExprOp as O;
    match op {
        O::Not => bool_v(!arg(&vals, 0).truthy()),
        O::Eq => bool_v(vals.windows(2).all(|w| equiv(&w[0], &w[1]))),
        O::Ne => bool_v(!vals.windows(2).all(|w| equiv(&w[0], &w[1]))),
        O::NumEq => {
            for v in &vals {
                number(v, "==")?;
            }
            let mut all = true;
            for w in vals.windows(2) {
                all &= compare_numbers(&w[0], &w[1]).map_err(|e| invalid("==", e.0))?
                    == Ordering::Equal;
            }
            bool_v(all)
        }
        O::Lt | O::Lte | O::Gt | O::Gte => {
            let name = match op {
                O::Lt => "<",
                O::Lte => "<=",
                O::Gt => ">",
                _ => ">=",
            };
            for v in &vals {
                number(v, name)?;
            }
            let mut all = true;
            for w in vals.windows(2) {
                let o = compare_numbers(&w[0], &w[1]).map_err(|e| invalid(name, e.0))?;
                all &= match op {
                    O::Lt => o == Ordering::Less,
                    O::Lte => o != Ordering::Greater,
                    O::Gt => o == Ordering::Greater,
                    _ => o != Ordering::Less,
                };
            }
            bool_v(all)
        }
        O::Str => {
            let mut out = String::new();
            for v in &vals {
                out.push_str(&str_of(v).map_err(|e| invalid("str", e.0))?);
            }
            Ok(RValue::Str(out))
        }
        O::Deref => Ok(arg(&vals, 0)),
        O::NoMatchingClause => Err(invalid(
            "case",
            format!("no clause matches {}", pr_str(&arg(&vals, 0))),
        )),
        O::PrStr => {
            let parts: Vec<String> = vals.iter().map(pr_str).collect();
            Ok(RValue::Str(parts.join(" ")))
        }
        O::StartsWith | O::EndsWith | O::Includes => {
            let name = match op {
                O::StartsWith => "str/starts-with?",
                O::EndsWith => "str/ends-with?",
                _ => "str/includes?",
            };
            let s = string(&vals[0], name)?;
            let t = string(&vals[1], name)?;
            bool_v(match op {
                O::StartsWith => s.starts_with(t),
                O::EndsWith => s.ends_with(t),
                _ => s.contains(t),
            })
        }
        O::StrTrim => Ok(RValue::Str(
            java_trim(string(&vals[0], "str/trim")?).to_string(),
        )),
        O::StrLowerCase => Ok(RValue::Str(
            string(&vals[0], "str/lower-case")?.to_lowercase(),
        )),
        O::StrUpperCase => Ok(RValue::Str(
            string(&vals[0], "str/upper-case")?.to_uppercase(),
        )),
        O::StrBlank => match &vals[0] {
            RValue::Nil => bool_v(true),
            RValue::Str(s) => bool_v(s.chars().all(java_whitespace)),
            other => Err(type_err("str/blank?", "a string or nil", other)),
        },
        O::StrJoin => {
            let (sep, coll) = match vals.len() {
                1 => (String::new(), &vals[0]),
                _ => (
                    str_of(&vals[0]).map_err(|e| invalid("str/join", e.0))?,
                    &vals[1],
                ),
            };
            let mut parts = Vec::new();
            for item in seq_items(coll, "str/join")? {
                parts.push(str_of(&item).map_err(|e| invalid("str/join", e.0))?);
            }
            Ok(RValue::Str(parts.join(&sep)))
        }
        O::StrSplit | O::StrReplace => {
            for v in vals.iter().take(2) {
                string(
                    v,
                    if op == O::StrSplit {
                        "str/split"
                    } else {
                        "str/replace"
                    },
                )?;
            }
            legacy(op, &vals)
        }
        O::Contains => {
            let coll = &vals[0];
            let key = &vals[1];
            bool_v(match coll {
                RValue::Nil => false,
                RValue::Map(m) => m.contains(key),
                RValue::Set(s) => s.contains(key),
                RValue::Vector(v) => match as_i64(key) {
                    Some(i) => i >= 0 && (i as usize) < v.len(),
                    None => false,
                },
                other => {
                    return Err(invalid(
                        "contains?",
                        format!(
                            "contains? looks up keys in maps and sets and indexes in vectors, not in a {}",
                            other.type_name()
                        ),
                    ));
                }
            })
        }
        O::Empty => match &vals[0] {
            RValue::Nil => bool_v(true),
            RValue::Str(s) => bool_v(s.is_empty()),
            RValue::Vector(v) => bool_v(v.is_empty()),
            RValue::Set(s) => bool_v(s.is_empty()),
            RValue::Map(m) => bool_v(m.is_empty()),
            other => Err(type_err("empty?", "a collection, a string or nil", other)),
        },
        O::Count => Ok(RValue::Long(match &vals[0] {
            RValue::Nil => 0,
            RValue::Str(s) => s.encode_utf16().count() as i64,
            RValue::Vector(v) => v.len() as i64,
            RValue::Set(s) => s.len() as i64,
            RValue::Map(m) => m.len() as i64,
            other => return Err(type_err("count", "a collection, a string or nil", other)),
        })),
        O::Some => bool_v(!matches!(vals[0], RValue::Nil)),
        O::NilPred => bool_v(matches!(vals[0], RValue::Nil)),
        O::Get => Ok(get(&vals[0], &vals[1])?.unwrap_or_else(|| arg(&vals, 2))),
        O::GetIn => {
            let path = seq_items(&vals[1], "get-in")?;
            let mut cursor = vals[0].clone();
            for key in path {
                match get(&cursor, &key)? {
                    Some(next) => cursor = next,
                    None => return Ok(arg(&vals, 2)),
                }
            }
            Ok(cursor)
        }
        O::First | O::Second => {
            let i = if op == O::First { 0 } else { 1 };
            Ok(
                seq_items(&vals[0], if i == 0 { "first" } else { "second" })?
                    .into_iter()
                    .nth(i)
                    .unwrap_or(RValue::Nil),
            )
        }
        O::ParseLong => {
            let s = string(&vals[0], "parse-long")?;
            Ok(parse_java_long(s).map_or(RValue::Nil, RValue::Long))
        }
        O::ParseDouble => parse_double(string(&vals[0], "parse-double")?),
        O::ParseBoolean => Ok(match string(&vals[0], "parse-boolean")? {
            "true" => RValue::Bool(true),
            "false" => RValue::Bool(false),
            _ => RValue::Nil,
        }),
        O::Boolean => bool_v(vals[0].truthy()),
        O::StringPred => bool_v(matches!(vals[0], RValue::Str(_))),
        O::NumberPred => bool_v(vals[0].is_number()),
        O::BooleanPred => bool_v(matches!(vals[0], RValue::Bool(_))),
        O::MapPred => bool_v(matches!(vals[0], RValue::Map(_))),
        O::VectorPred => bool_v(matches!(vals[0], RValue::Vector(_))),
        O::SetPred => bool_v(matches!(vals[0], RValue::Set(_))),
        O::CollPred => bool_v(matches!(
            vals[0],
            RValue::Vector(_) | RValue::Set(_) | RValue::Map(_)
        )),
        O::IntegerPred => bool_v(is_integer(&vals[0])),
        O::IntPred => bool_v(matches!(vals[0], RValue::Long(_))),
        O::DoublePred => bool_v(matches!(vals[0], RValue::Double(_))),
        // A keyword is its string: `name` and `keyword` give a string back as it is.
        O::Name => match &vals[0] {
            RValue::Str(s) => Ok(RValue::Str(s.clone())),
            other => Err(type_err("name", "a string", other)),
        },
        O::KeywordFn => match &vals[0] {
            RValue::Str(s) => Ok(RValue::Str(s.clone())),
            RValue::Nil => Ok(RValue::Nil),
            other => Err(type_err("keyword", "a string", other)),
        },
        O::SetFn => {
            let mut set = RSet::new();
            for item in seq_items(&vals[0], "set")? {
                set.conj(item);
            }
            Ok(RValue::Set(set))
        }
        O::VecFn => Ok(RValue::Vector(seq_items(&vals[0], "vec")?)),
        O::Assoc => assoc(vals),
        O::AssocIn => {
            let path = seq_items(&vals[1], "assoc-in")?;
            assoc_in(&vals[0], &path, vals[2].clone())
        }
        O::Dissoc => match &vals[0] {
            RValue::Nil => Ok(RValue::Nil),
            RValue::Map(m) => {
                let mut m = m.clone();
                for k in &vals[1..] {
                    m.dissoc(k);
                }
                Ok(RValue::Map(m))
            }
            other => Err(type_err("dissoc", "a map or nil", other)),
        },
        O::Merge => {
            let mut acc: Option<RMap> = None;
            for v in &vals {
                match v {
                    RValue::Nil => {}
                    RValue::Map(m) => {
                        let target = acc.get_or_insert_with(RMap::new);
                        for (k, val) in m.iter() {
                            target.assoc(k.clone(), val.clone());
                        }
                    }
                    other => return Err(type_err("merge", "maps or nil", other)),
                }
            }
            // `merge` keeps the first map as it is (an array or hash map), as `conj` does.
            if let (Some(RValue::Map(first)), Some(_)) = (vals.first(), &acc) {
                let mut m = first.clone();
                for v in &vals[1..] {
                    if let RValue::Map(other) = v {
                        for (k, val) in other.iter() {
                            m.assoc(k.clone(), val.clone());
                        }
                    }
                }
                return Ok(RValue::Map(m));
            }
            Ok(acc.map_or(RValue::Nil, RValue::Map))
        }
        O::SelectKeys => {
            let mut out = RMap::new();
            if let RValue::Map(m) = &vals[0] {
                for k in seq_items(&vals[1], "select-keys")? {
                    if let Some(v) = m.get(&k) {
                        out.assoc(k, v.clone());
                    }
                }
            } else if !matches!(vals[0], RValue::Nil) {
                return Err(type_err("select-keys", "a map or nil", &vals[0]));
            }
            Ok(RValue::Map(out))
        }
        O::Conj => conj(vals),
        O::Concat => {
            let mut out = Vec::new();
            for v in &vals {
                out.extend(seq_items(v, "concat")?);
            }
            Ok(RValue::Vector(out))
        }
        O::Keys | O::Vals => match &vals[0] {
            RValue::Nil => Ok(RValue::Nil),
            RValue::Map(m) if m.is_empty() => Ok(RValue::Nil),
            RValue::Map(m) => Ok(RValue::Vector(
                m.iter()
                    .into_iter()
                    .map(|(k, v)| if op == O::Keys { k.clone() } else { v.clone() })
                    .collect(),
            )),
            other => Err(type_err(
                if op == O::Keys { "keys" } else { "vals" },
                "a map or nil",
                other,
            )),
        },
        O::Last => Ok(seq_items(&vals[0], "last")?.pop().unwrap_or(RValue::Nil)),
        O::Rest => {
            let items = seq_items(&vals[0], "rest")?;
            Ok(RValue::Vector(items.into_iter().skip(1).collect()))
        }
        O::Nth => {
            let items = match &vals[0] {
                RValue::Nil => return Ok(arg(&vals, 2)),
                RValue::Vector(v) => v,
                other => return Err(type_err("nth", "a vector or a sequence", other)),
            };
            let i = integer_arg(&vals[1], "nth")?;
            match (i >= 0).then(|| items.get(i as usize)).flatten() {
                Some(v) => Ok(v.clone()),
                None if vals.len() > 2 => Ok(vals[2].clone()),
                None => Err(PureExprError::IndexOutOfBounds {
                    op: "nth",
                    index: i,
                    len: items.len(),
                }),
            }
        }
        O::Take | O::Drop => {
            let name = if op == O::Take { "take" } else { "drop" };
            let n = integer_arg(&vals[0], name)?.max(0) as usize;
            let items = seq_items(&vals[1], name)?;
            let out: Vec<RValue> = if op == O::Take {
                items.into_iter().take(n).collect()
            } else {
                items.into_iter().skip(n).collect()
            };
            Ok(RValue::Vector(out))
        }
        O::Distinct => {
            // `distinct` destructures its argument with `nth`: maps and sets are an error.
            if matches!(vals[0], RValue::Map(_) | RValue::Set(_)) {
                return Err(type_err(
                    "distinct",
                    "a vector, a sequence or nil",
                    &vals[0],
                ));
            }
            let mut seen = RSet::new();
            let mut out = Vec::new();
            for item in seq_items(&vals[0], "distinct")? {
                if !seen.contains(&item) {
                    seen.conj(item.clone());
                    out.push(item);
                }
            }
            Ok(RValue::Vector(out))
        }
        O::Reverse => {
            let mut items = seq_items(&vals[0], "reverse")?;
            items.reverse();
            Ok(RValue::Vector(items))
        }
        O::Flatten => {
            let mut out = Vec::new();
            flatten_into(&vals[0], &mut out, true);
            Ok(RValue::Vector(out))
        }
        O::Range => range(&vals),
        O::Subs => subs(&vals),
        O::Compare => {
            let c = compare_java(&vals[0], &vals[1]).map_err(|e| invalid("compare", e))?;
            Ok(RValue::Long(c))
        }
        O::Add | O::Sub | O::Mul => arith(op, &vals),
        O::Div => divide(&vals),
        O::Quot | O::Rem | O::Mod => int_div(op, &vals[0], &vals[1]),
        O::Inc | O::Dec => arith(
            if op == O::Inc { O::Add } else { O::Sub },
            &[vals[0].clone(), RValue::Long(1)],
        )
        .map_err(|e| rename(e, if op == O::Inc { "inc" } else { "dec" })),
        O::Min | O::Max => {
            let name = if op == O::Min { "min" } else { "max" };
            let mut best = vals[0].clone();
            number(&best, name)?;
            for v in &vals[1..] {
                number(v, name)?;
                let o = compare_numbers(&best, v).map_err(|e| invalid(name, e.0))?;
                // `x` is kept only when it is strictly better: `(max 1 1.0)` is 1.0.
                let keep = if op == O::Min {
                    o == Ordering::Less
                } else {
                    o == Ordering::Greater
                };
                if !keep {
                    best = v.clone();
                }
            }
            Ok(best)
        }
        O::Abs => match &vals[0] {
            RValue::Long(n) => n
                .checked_abs()
                .map(RValue::Long)
                .ok_or_else(|| invalid("abs", "integer overflow")),
            RValue::BigInt(n) => Ok(RValue::BigInt(n.abs())),
            RValue::Double(f) => Ok(RValue::Double(f.abs())),
            other => Err(type_err("abs", "a number", other)),
        },
        O::ZeroPred | O::PosPred | O::NegPred => {
            let name = match op {
                O::ZeroPred => "zero?",
                O::PosPred => "pos?",
                _ => "neg?",
            };
            number(&vals[0], name)?;
            let o = compare_numbers(&vals[0], &RValue::Long(0)).map_err(|e| invalid(name, e.0))?;
            bool_v(match op {
                O::ZeroPred => o == Ordering::Equal,
                O::PosPred => o == Ordering::Greater,
                _ => o == Ordering::Less,
            })
        }
        O::EvenPred | O::OddPred => {
            let name = if op == O::EvenPred { "even?" } else { "odd?" };
            let n = bigint_of(&vals[0]).ok_or_else(|| type_err(name, "an integer", &vals[0]))?;
            let even = n.is_even();
            bool_v(if op == O::EvenPred { even } else { !even })
        }
        O::IntCast => {
            let n = match &vals[0] {
                RValue::Long(n) => *n,
                RValue::BigInt(n) => n.to_i64().unwrap_or(i64::MAX),
                RValue::Double(f) => f.trunc().clamp(i64::MIN as f64, i64::MAX as f64) as i64,
                other => return Err(type_err("int", "a number", other)),
            };
            if i32::try_from(n).is_err()
                || matches!(&vals[0], RValue::Double(f) if f.trunc() != (n as f64))
            {
                return Err(invalid("int", "value out of range for int"));
            }
            Ok(RValue::Long(n))
        }
        O::DoubleCast => {
            number(&vals[0], "double")?;
            finite(to_f64(&vals[0]), "double")
        }
        O::MathRound if vals.len() == 2 => {
            number(&vals[0], "math/round")?;
            let places = match as_i64(&vals[1]) {
                Some(p) if (0..=crate::pure_value::MAX_ROUND_PLACES).contains(&p) => p as u32,
                _ => {
                    return Err(invalid(
                        "math/round",
                        format!(
                            "decimal places are a whole number from 0 to {}",
                            crate::pure_value::MAX_ROUND_PLACES
                        ),
                    ));
                }
            };
            finite(
                crate::pure_value::round_to_places(to_f64(&vals[0]), places),
                "math/round",
            )
        }
        O::MathRound => {
            number(&vals[0], "math/round")?;
            let f = to_f64(&vals[0]);
            // `Math.round`: floor(x + 0.5), clamped to the long range.
            let r = (f + 0.5).floor();
            Ok(RValue::Long(
                r.clamp(i64::MIN as f64, i64::MAX as f64) as i64
            ))
        }
        O::MathFloor | O::MathCeil | O::MathSqrt => {
            let name = match op {
                O::MathFloor => "math/floor",
                O::MathCeil => "math/ceil",
                _ => "math/sqrt",
            };
            number(&vals[0], name)?;
            let f = to_f64(&vals[0]);
            finite(
                match op {
                    O::MathFloor => f.floor(),
                    O::MathCeil => f.ceil(),
                    _ => f.sqrt(),
                },
                name,
            )
        }
        O::MathPow => {
            number(&vals[0], "math/pow")?;
            number(&vals[1], "math/pow")?;
            finite(to_f64(&vals[0]).powf(to_f64(&vals[1])), "math/pow")
        }
        O::TimeParse
        | O::TimeFormatIso
        | O::TimeFormat
        | O::TimePlus
        | O::TimeBetween
        | O::TimeRound
        | O::TimeField
        | O::JournalRandDouble
        | O::JournalRandInt
        | O::JournalRandomUuid => legacy(op, &vals),
    }
}

fn rename(e: PureExprError, op: &'static str) -> PureExprError {
    match e {
        PureExprError::Invalid { message, .. } => PureExprError::Invalid { op, message },
        PureExprError::TypeError { expected, got, .. } => {
            PureExprError::TypeError { op, expected, got }
        }
        other => other,
    }
}

/// Operations whose arguments and results are plain JSON (strings, numbers, instants): run by the
/// JSON implementation, with the result decoded.
fn legacy(op: PureExprOp, vals: &[RValue]) -> Res {
    let json = vals
        .iter()
        .map(|v| encode(v).map_err(|e| invalid("argument", e.0)))
        .collect::<Result<Vec<_>, _>>()?;
    decode(&crate::pure_expr::eval_eager_op(op, &json)?).map_err(|e| invalid("result", e.0))
}

fn finite(f: f64, op: &'static str) -> Res {
    if f.is_finite() {
        Ok(RValue::Double(f))
    } else {
        Err(PureExprError::NonFiniteNumber { op })
    }
}

/// Java's `Character.isWhitespace`.
fn java_whitespace(c: char) -> bool {
    matches!(c, '\u{1c}'..='\u{1f}')
        || (c.is_whitespace() && !matches!(c, '\u{a0}' | '\u{2007}' | '\u{202f}' | '\u{85}'))
}

fn java_trim(s: &str) -> &str {
    s.trim_matches(java_whitespace)
}

/// `Long.valueOf`: an optional sign and ASCII digits, nothing else; `None` when it does not fit.
fn parse_java_long(s: &str) -> Option<i64> {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<i64>().ok()
}

/// `parse-double` (`Double.valueOf`): surrounding control characters and spaces are ignored. A
/// form only Java reads (a `d`/`f` suffix, a hexadecimal float) is refused rather than answered
/// with `nil`, and so is a result that is not finite.
fn parse_double(s: &str) -> Res {
    let t = s.trim_matches(|c: char| c <= ' ');
    let javaish = t.contains(['x', 'X'])
        || t.ends_with(['d', 'D', 'f', 'F'])
        || matches!(
            t,
            "NaN" | "+NaN" | "-NaN" | "Infinity" | "+Infinity" | "-Infinity"
        );
    if javaish {
        return Err(invalid(
            "parse-double",
            format!("\"{s}\" is read differently by Java's Double.valueOf"),
        ));
    }
    let plain = t.strip_prefix(['+', '-']).unwrap_or(t);
    let shape_ok = !plain.is_empty()
        && plain
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
        && plain.bytes().any(|b| b.is_ascii_digit());
    match t.parse::<f64>() {
        Ok(f) if shape_ok => finite(f, "parse-double"),
        _ => Ok(RValue::Nil),
    }
}

fn assoc(vals: Vec<RValue>) -> Res {
    let mut it = vals.into_iter();
    let mut coll = it.next().unwrap_or(RValue::Nil);
    let rest: Vec<RValue> = it.collect();
    for pair in rest.chunks(2) {
        let (k, v) = (pair[0].clone(), pair.get(1).cloned().unwrap_or(RValue::Nil));
        coll = assoc1(coll, k, v)?;
    }
    Ok(coll)
}

fn assoc1(coll: RValue, k: RValue, v: RValue) -> Res {
    match coll {
        RValue::Nil => {
            let mut m = RMap::new();
            m.assoc(k, v);
            Ok(RValue::Map(m))
        }
        RValue::Map(mut m) => {
            m.assoc(k, v);
            Ok(RValue::Map(m))
        }
        RValue::Vector(mut items) => {
            let i = integer_arg(&k, "assoc")?;
            if i < 0 || i as usize > items.len() {
                return Err(PureExprError::IndexOutOfBounds {
                    op: "assoc",
                    index: i,
                    len: items.len(),
                });
            }
            if i as usize == items.len() {
                items.push(v);
            } else {
                items[i as usize] = v;
            }
            Ok(RValue::Vector(items))
        }
        other => Err(type_err("assoc", "a map, a vector or nil", &other)),
    }
}

fn assoc_in(coll: &RValue, path: &[RValue], v: RValue) -> Res {
    let Some((k, rest)) = path.split_first() else {
        return Ok(v);
    };
    let inner = if rest.is_empty() {
        v
    } else {
        let current = get(coll, k)?.unwrap_or(RValue::Nil);
        assoc_in(&current, rest, v)?
    };
    assoc1(coll.clone(), k.clone(), inner)
}

fn conj(vals: Vec<RValue>) -> Res {
    let mut it = vals.into_iter();
    let Some(mut coll) = it.next() else {
        return Ok(RValue::Vector(Vec::new()));
    };
    for x in it {
        coll = match coll {
            RValue::Nil => RValue::Vector(vec![x]),
            RValue::Vector(mut v) => {
                v.push(x);
                RValue::Vector(v)
            }
            RValue::Set(mut s) => {
                s.conj(x);
                RValue::Set(s)
            }
            RValue::Map(mut m) => {
                match x {
                    RValue::Nil => {}
                    RValue::Vector(pair) if pair.len() == 2 => {
                        m.assoc(pair[0].clone(), pair[1].clone());
                    }
                    RValue::Map(other) => {
                        for (k, v) in other.iter() {
                            m.assoc(k.clone(), v.clone());
                        }
                    }
                    other => {
                        return Err(invalid(
                            "conj",
                            format!(
                                "conj onto a map takes a [key value] vector or a map, not a {}",
                                other.type_name()
                            ),
                        ));
                    }
                }
                RValue::Map(m)
            }
            other => return Err(type_err("conj", "a collection or nil", &other)),
        };
    }
    Ok(coll)
}

fn flatten_into(v: &RValue, out: &mut Vec<RValue>, top: bool) {
    match v {
        RValue::Vector(items) => {
            for item in items {
                flatten_into(item, out, false);
            }
        }
        // `flatten` walks sequential collections only; a top-level non-sequential gives ().
        _ if top => {}
        other => out.push(other.clone()),
    }
}

/// The most elements `range` may produce.
const MAX_RANGE: i64 = 100_000;

fn range(vals: &[RValue]) -> Res {
    let ints = vals
        .iter()
        .map(|v| integer_arg(v, "range"))
        .collect::<Result<Vec<_>, _>>()?;
    let (start, end, step) = match ints.as_slice() {
        [end] => (0, *end, 1),
        [start, end] => (*start, *end, 1),
        [start, end, step] => (*start, *end, *step),
        _ => return Err(invalid("range", "expects 1 to 3 arguments")),
    };
    if step == 0 {
        return Err(invalid("range", "step must not be 0"));
    }
    let count = if (step > 0 && start >= end) || (step < 0 && start <= end) {
        0
    } else {
        let span = (i128::from(end) - i128::from(start)).abs();
        let s = i128::from(step).abs();
        ((span + s - 1) / s) as i64
    };
    if count > MAX_RANGE {
        return Err(invalid(
            "range",
            format!("would produce {count} elements; at most {MAX_RANGE} are allowed"),
        ));
    }
    Ok(RValue::Vector(
        (0..count).map(|i| RValue::Long(start + i * step)).collect(),
    ))
}

/// `subs`: by UTF-16 code units, as Java. A cut inside a surrogate pair is refused.
fn subs(vals: &[RValue]) -> Res {
    let s = string(&vals[0], "subs")?;
    let units: Vec<u16> = s.encode_utf16().collect();
    let len = units.len() as i64;
    let start = integer_arg(&vals[1], "subs")?;
    let end = match vals.get(2) {
        Some(v) => integer_arg(v, "subs")?,
        None => len,
    };
    if start < 0 || end > len || start > end {
        return Err(PureExprError::IndexOutOfBounds {
            op: "subs",
            index: if start < 0 || start > end { start } else { end },
            len: units.len(),
        });
    }
    String::from_utf16(&units[start as usize..end as usize])
        .map(RValue::Str)
        .map_err(|_| invalid("subs", "the cut falls inside a character"))
}

/// `compare`: numbers give -1, 0 or 1; strings and keywords give the
/// difference of the first differing UTF-16 units (or of the lengths); vectors compare lengths,
/// then elements.
fn compare_java(a: &RValue, b: &RValue) -> Result<i64, String> {
    fn strings(x: &str, y: &str) -> i64 {
        let (p, q): (Vec<u16>, Vec<u16>) = (x.encode_utf16().collect(), y.encode_utf16().collect());
        for (u, v) in p.iter().zip(&q) {
            if u != v {
                return i64::from(*u) - i64::from(*v);
            }
        }
        p.len() as i64 - q.len() as i64
    }
    Ok(match (a, b) {
        (RValue::Str(x), RValue::Str(y)) => strings(x, y),
        (RValue::Vector(x), RValue::Vector(y)) => {
            if x.len() != y.len() {
                return Ok(if x.len() < y.len() { -1 } else { 1 });
            }
            for (p, q) in x.iter().zip(y) {
                let c = compare_java(p, q)?;
                if c != 0 {
                    return Ok(c);
                }
            }
            0
        }
        _ => match compare(a, b).map_err(|e| e.0)? {
            Ordering::Less => -1,
            Ordering::Equal => 0,
            Ordering::Greater => 1,
        },
    })
}

enum Num {
    Long(i64),
    Big(BigInt),
    Double(f64),
}

fn num(v: &RValue, op: &'static str) -> Result<Num, PureExprError> {
    match v {
        RValue::Long(n) => Ok(Num::Long(*n)),
        RValue::BigInt(n) => Ok(Num::Big(n.clone())),
        RValue::Double(f) => Ok(Num::Double(*f)),
        other => Err(type_err(op, "a number", other)),
    }
}

fn op_name(op: PureExprOp) -> &'static str {
    match op {
        PureExprOp::Add => "+",
        PureExprOp::Sub => "-",
        PureExprOp::Mul => "*",
        PureExprOp::Quot => "quot",
        PureExprOp::Rem => "rem",
        PureExprOp::Mod => "mod",
        _ => "/",
    }
}

/// `+`, `-`, `*`: a double makes the result a double; otherwise a big integer makes it a big
/// integer; two longs stay a long, and overflowing the long range is an error.
fn arith(op: PureExprOp, vals: &[RValue]) -> Res {
    let name = op_name(op);
    let nums = vals
        .iter()
        .map(|v| num(v, name))
        .collect::<Result<Vec<_>, _>>()?;
    if nums.is_empty() {
        return Ok(RValue::Long(if op == PureExprOp::Mul { 1 } else { 0 }));
    }
    let any_double = nums.iter().any(|n| matches!(n, Num::Double(_)));
    let any_big = nums.iter().any(|n| matches!(n, Num::Big(_)));
    if op == PureExprOp::Sub && nums.len() == 1 {
        return match &nums[0] {
            Num::Long(n) => n
                .checked_neg()
                .map(RValue::Long)
                .ok_or_else(|| invalid(name, "integer overflow")),
            Num::Big(n) => Ok(RValue::BigInt(-n)),
            Num::Double(f) => Ok(RValue::Double(-f)),
        };
    }
    if any_double {
        let fs: Vec<f64> = vals.iter().map(to_f64).collect();
        let mut acc = fs[0];
        for f in &fs[1..] {
            acc = match op {
                PureExprOp::Add => acc + f,
                PureExprOp::Sub => acc - f,
                _ => acc * f,
            };
        }
        return finite(acc, name);
    }
    if any_big {
        let bs: Vec<BigInt> = vals.iter().filter_map(bigint_of).collect();
        let mut acc = bs[0].clone();
        for b in &bs[1..] {
            acc = match op {
                PureExprOp::Add => acc + b,
                PureExprOp::Sub => acc - b,
                _ => acc * b,
            };
        }
        return Ok(RValue::BigInt(acc));
    }
    let ls: Vec<i64> = vals.iter().filter_map(as_i64).collect();
    let mut acc = ls[0];
    for l in &ls[1..] {
        acc = match op {
            PureExprOp::Add => acc.checked_add(*l),
            PureExprOp::Sub => acc.checked_sub(*l),
            _ => acc.checked_mul(*l),
        }
        .ok_or_else(|| invalid(name, "integer overflow"))?;
    }
    Ok(RValue::Long(acc))
}

/// `/`: exact for integers that divide evenly, a decimal otherwise (`(/ 10 4)` is `2.5`);
/// division by zero and a result that is not finite are refused.
fn divide(vals: &[RValue]) -> Res {
    let vals: Vec<RValue> = if vals.len() == 1 {
        vec![RValue::Long(1), vals[0].clone()]
    } else {
        vals.to_vec()
    };
    let mut acc = vals[0].clone();
    number(&acc, "/")?;
    for d in &vals[1..] {
        number(d, "/")?;
        acc = match (&acc, d) {
            (x, y) if matches!(x, RValue::Double(_)) || matches!(y, RValue::Double(_)) => {
                let q = to_f64(y);
                if q == 0.0 && !matches!(y, RValue::Double(_)) {
                    return Err(PureExprError::DivisionByZero);
                }
                finite(to_f64(x) / q, "/")?
            }
            (x, y) => {
                let (p, q) = (
                    bigint_of(x).unwrap_or_default(),
                    bigint_of(y).unwrap_or_default(),
                );
                if q.is_zero() {
                    return Err(PureExprError::DivisionByZero);
                }
                let (quot, rem) = p.div_rem(&q);
                // A division that does not come out even gives a decimal.
                if !rem.is_zero() {
                    acc = finite(to_f64(x) / to_f64(y), "/")?;
                    continue;
                }
                if matches!(x, RValue::BigInt(_)) || matches!(y, RValue::BigInt(_)) {
                    RValue::BigInt(quot)
                } else {
                    match quot.to_i64() {
                        Some(n) => RValue::Long(n),
                        None => return Err(invalid("/", "integer overflow")),
                    }
                }
            }
        };
    }
    Ok(acc)
}

fn int_div(op: PureExprOp, a: &RValue, b: &RValue) -> Res {
    let name = op_name(op);
    number(a, name)?;
    number(b, name)?;
    if matches!(a, RValue::Double(_)) || matches!(b, RValue::Double(_)) {
        let (x, y) = (to_f64(a), to_f64(b));
        if y == 0.0 {
            return Err(PureExprError::DivisionByZero);
        }
        // The remainder: n - trunc(n/d)·d (not IEEE fmod); `mod` adds d when
        // the signs differ.
        let q = x / y;
        if !(i64::MIN as f64..=i64::MAX as f64).contains(&q) {
            return Err(invalid(name, "the quotient is out of the long range"));
        }
        let rem = x - (q as i64 as f64) * y;
        let r = match op {
            PureExprOp::Quot => q.trunc(),
            PureExprOp::Rem => rem,
            _ => {
                if rem == 0.0 || (x > 0.0) == (y > 0.0) {
                    rem
                } else {
                    rem + y
                }
            }
        };
        return finite(r, name);
    }
    let (x, y) = (
        bigint_of(a).unwrap_or_default(),
        bigint_of(b).unwrap_or_default(),
    );
    if y.is_zero() {
        return Err(PureExprError::DivisionByZero);
    }
    let r = match op {
        PureExprOp::Quot => &x / &y,
        PureExprOp::Rem => &x % &y,
        _ => x.mod_floor(&y),
    };
    if matches!(a, RValue::BigInt(_)) || matches!(b, RValue::BigInt(_)) {
        return Ok(RValue::BigInt(r));
    }
    r.to_i64()
        .map(RValue::Long)
        .ok_or_else(|| invalid(name, "integer overflow"))
}

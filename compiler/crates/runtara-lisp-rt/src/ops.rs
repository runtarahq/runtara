// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The language's operators: one function for each, taking the evaluated arguments and giving
//! a value or a refusal. [`Op`] names them, for a caller that picks one at run time.
//!
//! What each gives is recorded in the language's cases (`cases.tsv` in `runtara-lisp`).

use std::cmp::Ordering;

use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{Signed, ToPrimitive, Zero};

use crate::error::OpError;
use crate::value::{
    self, RMap, RSet, RValue, RVector, as_i64, bigint_of, compare_numbers, encode, equiv,
    is_integer, str_of, to_f64,
};

/// What an operator gives.
pub type Res = Result<RValue, OpError>;

/// An operator's function.
pub type OpFn = fn(Vec<RValue>) -> Res;

macro_rules! operators {
    ($($variant:ident $name:literal => $function:ident,)*) => {
        /// An operator of the language.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Op {
            $($variant,)*
        }

        impl Op {
            /// Every operator, in declaration order.
            pub const ALL: &'static [Op] = &[$(Op::$variant,)*];

            /// The operator's name in the pure IR.
            pub const fn name(self) -> &'static str {
                match self {
                    $(Op::$variant => $name,)*
                }
            }

            /// The name of the operator's function in this module, which is also what a
            /// runtime module exports it as, after `rt_op_`.
            pub const fn function_name(self) -> &'static str {
                match self {
                    $(Op::$variant => stringify!($function),)*
                }
            }

            /// The operator's function.
            pub const fn function(self) -> OpFn {
                match self {
                    $(Op::$variant => $function,)*
                }
            }

            /// Apply the operator to evaluated arguments.
            pub fn apply(self, vals: Vec<RValue>) -> Res {
                self.function()(vals)
            }
        }
    };
}

/// Every operator: its variant, its name in the pure IR, and its function. `$callback` is a
/// macro given the whole list.
macro_rules! for_each_operator {
    ($callback:ident) => {
        $callback! {
            Not "not" => not,
            Eq "eq" => eq,
            Ne "ne" => ne,
            Lt "lt" => lt,
            Lte "lte" => lte,
            Gt "gt" => gt,
            Gte "gte" => gte,
            Str "str" => str,
            StartsWith "starts-with" => starts_with,
            EndsWith "ends-with" => ends_with,
            Includes "includes" => includes,
            StrTrim "str-trim" => str_trim,
            StrLowerCase "str-lower-case" => str_lower_case,
            StrUpperCase "str-upper-case" => str_upper_case,
            StrJoin "str-join" => str_join,
            StrSplit "str-split" => str_split,
            StrReplace "str-replace" => str_replace,
            StrBlank "str-blank" => str_blank,
            StrChars "str-chars" => str_chars,
            Contains "contains" => contains,
            Empty "empty" => empty,
            Count "count" => count,
            Some "some" => some,
            NilPred "nil-pred" => nil_pred,
            Get "get" => get,
            GetIn "get-in" => get_in,
            ParseLong "parse-long" => parse_long,
            ParseDouble "parse-double" => parse_double,
            ParseBoolean "parse-boolean" => parse_boolean,
            Boolean "boolean" => boolean,
            StringPred "string-pred" => string_pred,
            NumberPred "number-pred" => number_pred,
            BooleanPred "boolean-pred" => boolean_pred,
            MapPred "map-pred" => map_pred,
            VectorPred "vector-pred" => vector_pred,
            Assoc "assoc" => assoc,
            AssocIn "assoc-in" => assoc_in,
            Dissoc "dissoc" => dissoc,
            Merge "merge" => merge,
            SelectKeys "select-keys" => select_keys,
            Conj "conj" => conj,
            Concat "concat" => concat,
            Keys "keys" => keys,
            Vals "vals" => vals,
            Last "last" => last,
            Rest "rest" => rest,
            Nth "nth" => nth,
            Take "take" => take,
            Drop "drop" => drop,
            Distinct "distinct" => distinct,
            Reverse "reverse" => reverse,
            Flatten "flatten" => flatten,
            Range "range" => range,
            Subs "subs" => subs,
            Compare "compare" => compare,
            Add "add" => add,
            Sub "sub" => sub,
            Mul "mul" => mul,
            Div "div" => div,
            Quot "quot" => quot,
            Mod "mod" => mod_op,
            Rem "rem" => rem,
            Inc "inc" => inc,
            Dec "dec" => dec,
            Min "min" => min,
            Max "max" => max,
            Abs "abs" => abs,
            ZeroPred "zero-pred" => zero_pred,
            PosPred "pos-pred" => pos_pred,
            NegPred "neg-pred" => neg_pred,
            EvenPred "even-pred" => even_pred,
            OddPred "odd-pred" => odd_pred,
            IntCast "int-cast" => int_cast,
            DoubleCast "double-cast" => double_cast,
            MathRound "math-round" => math_round,
            MathFloor "math-floor" => math_floor,
            MathCeil "math-ceil" => math_ceil,
            MathPow "math-pow" => math_pow,
            MathSqrt "math-sqrt" => math_sqrt,
            TimeParse "time-parse" => time_parse,
            TimeFormatIso "time-format-iso" => time_format_iso,
            TimeFormat "time-format" => time_format,
            TimePlus "time-plus" => time_plus,
            TimeBetween "time-between" => time_between,
            TimeRound "time-round" => time_round,
            TimeField "time-field" => time_field,
            First "first" => first,
            Second "second" => second,
            NumEq "==" => num_eq,
            PrStr "pr-str" => pr_str,
            NoMatchingClause "no-matching-clause" => no_matching_clause,
            Deref "deref" => deref,
            RaiseUnread "raise-unread" => raise_unread,
            SetPred "set-pred" => set_pred,
            CollPred "coll-pred" => coll_pred,
            IntegerPred "integer-pred" => integer_pred,
            IntPred "int-pred" => int_pred,
            DoublePred "double-pred" => double_pred,
            Name "name" => name,
            KeywordFn "keyword-fn" => keyword_fn,
            SetFn "set-fn" => set_fn,
            VecFn "vec-fn" => vec_fn,
            Fail "fail" => fail,
        }
    };
}
pub(crate) use for_each_operator;

for_each_operator!(operators);

fn invalid(op: &'static str, message: impl Into<String>) -> OpError {
    OpError::Invalid {
        op,
        message: message.into(),
    }
}

fn type_err(op: &'static str, expected: &'static str, got: &RValue) -> OpError {
    OpError::TypeError {
        op,
        expected,
        got: got.type_name(),
    }
}

/// The elements of something `seq` walks: a vector, a set (in insertion order), a map
/// (its `[k v]` entries) or `nil`. A string would be a sequence of characters, which have no JSON
/// form, so it is refused, like anything else.
pub fn seq_items(v: &RValue, op: &'static str) -> Result<Vec<RValue>, OpError> {
    Ok(match v {
        RValue::Nil => Vec::new(),
        RValue::Vector(items) => items.to_vec(),
        RValue::Set(set) => set.iter().into_iter().cloned().collect(),
        RValue::Map(map) => map
            .iter()
            .into_iter()
            .map(|(k, v)| RValue::Vector(vec![k.clone(), v.clone()].into()))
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

pub fn sort_keyed(keyed: &mut [(RValue, RValue)]) -> Result<(), OpError> {
    let mut failure = None;
    keyed.sort_by(|(a, _), (b, _)| match value::compare(a, b) {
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
pub fn lookup(coll: &RValue, key: &RValue) -> Result<Option<RValue>, OpError> {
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

fn arg(vals: &[RValue], i: usize) -> RValue {
    vals.get(i).cloned().unwrap_or(RValue::Nil)
}

fn bool_v(b: bool) -> Res {
    Ok(RValue::Bool(b))
}

fn string<'a>(v: &'a RValue, op: &'static str) -> Result<&'a str, OpError> {
    match v {
        RValue::Str(s) => Ok(s),
        other => Err(type_err(op, "a string", other)),
    }
}

fn number(v: &RValue, op: &'static str) -> Result<(), OpError> {
    if v.is_number() {
        Ok(())
    } else {
        Err(type_err(op, "a number", v))
    }
}

fn integer_arg(v: &RValue, op: &'static str) -> Result<i64, OpError> {
    match v {
        RValue::Long(n) => Ok(*n),
        RValue::BigInt(n) => n
            .to_i64()
            .ok_or_else(|| invalid(op, "integer out of range")),
        other => Err(type_err(op, "an integer", other)),
    }
}

// ============================================================================
// The operators
// ============================================================================

/// `not`.
pub fn not(vals: Vec<RValue>) -> Res {
    bool_v(!arg(&vals, 0).truthy())
}

/// `eq`.
pub fn eq(vals: Vec<RValue>) -> Res {
    bool_v(vals.windows(2).all(|w| equiv(&w[0], &w[1])))
}

/// `ne`.
pub fn ne(vals: Vec<RValue>) -> Res {
    bool_v(!vals.windows(2).all(|w| equiv(&w[0], &w[1])))
}

/// `==`.
pub fn num_eq(vals: Vec<RValue>) -> Res {
    for v in &vals {
        number(v, "==")?;
    }
    let mut all = true;
    for w in vals.windows(2) {
        all &= compare_numbers(&w[0], &w[1]).map_err(|e| invalid("==", e.0))? == Ordering::Equal;
    }
    bool_v(all)
}

/// Shared by `lt`, `lte`, `gt`, `gte`.
fn lt_group(op: Op, vals: Vec<RValue>) -> Res {
    use Op as O;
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

/// `lt`.
pub fn lt(vals: Vec<RValue>) -> Res {
    lt_group(Op::Lt, vals)
}

/// `lte`.
pub fn lte(vals: Vec<RValue>) -> Res {
    lt_group(Op::Lte, vals)
}

/// `gt`.
pub fn gt(vals: Vec<RValue>) -> Res {
    lt_group(Op::Gt, vals)
}

/// `gte`.
pub fn gte(vals: Vec<RValue>) -> Res {
    lt_group(Op::Gte, vals)
}

/// `str`.
pub fn str(vals: Vec<RValue>) -> Res {
    let mut out = String::new();
    for v in &vals {
        out.push_str(&str_of(v).map_err(|e| invalid("str", e.0))?);
    }
    Ok(RValue::Str(out.into()))
}

/// `deref`.
pub fn deref(vals: Vec<RValue>) -> Res {
    if vals.len() != 1 {
        return Err(invalid(
            "deref",
            format!("expected 1 argument, got {}", vals.len()),
        ));
    }
    match vals.into_iter().next().unwrap() {
        RValue::DeferredError(deferred) => Err(raised(&deferred.raise())),
        v => Ok(v),
    }
}

/// `raise-unread`: at the end of a `let`, one of its futures. A failure no `@` has raised is
/// raised here; anything else gives `nil`.
pub fn raise_unread(vals: Vec<RValue>) -> Res {
    if vals.len() != 1 {
        return Err(invalid(
            "future",
            format!("expected 1 argument, got {}", vals.len()),
        ));
    }
    match vals.into_iter().next().unwrap() {
        RValue::DeferredError(deferred) if !deferred.was_raised() => Err(raised(&deferred.raise())),
        _ => Ok(RValue::Nil),
    }
}

/// A failure raised with `error`, as `fail` raises it. An error that has no stored form is
/// refused instead.
fn raised(error: &RValue) -> OpError {
    match value::encode_exact(error) {
        Ok(error) => OpError::Raised(error),
        Err(refused) => invalid("fail", refused.0),
    }
}

/// `no-matching-clause`.
pub fn no_matching_clause(vals: Vec<RValue>) -> Res {
    Err(invalid(
        "case",
        format!("no clause matches {}", value::pr_str(&arg(&vals, 0))),
    ))
}

/// `pr-str`.
pub fn pr_str(vals: Vec<RValue>) -> Res {
    match vals.as_slice() {
        [] => Ok(RValue::Str(String::new().into())),
        [one] => Ok(RValue::Str(value::pr_str(one).into())),
        many => {
            let mut out = String::new();
            for (i, v) in many.iter().enumerate() {
                if i > 0 {
                    out.push(' ');
                }
                out.push_str(&value::pr_str(v));
            }
            Ok(RValue::Str(out.into()))
        }
    }
}

/// Shared by `starts-with`, `ends-with`, `includes`.
fn starts_with_group(op: Op, vals: Vec<RValue>) -> Res {
    use Op as O;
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

/// `starts-with`.
pub fn starts_with(vals: Vec<RValue>) -> Res {
    starts_with_group(Op::StartsWith, vals)
}

/// `ends-with`.
pub fn ends_with(vals: Vec<RValue>) -> Res {
    starts_with_group(Op::EndsWith, vals)
}

/// `includes`.
pub fn includes(vals: Vec<RValue>) -> Res {
    starts_with_group(Op::Includes, vals)
}

/// `str-trim`.
pub fn str_trim(vals: Vec<RValue>) -> Res {
    Ok(RValue::Str(
        java_trim(string(&vals[0], "str/trim")?).to_string().into(),
    ))
}

/// `str-lower-case`.
pub fn str_lower_case(vals: Vec<RValue>) -> Res {
    Ok(RValue::Str(
        string(&vals[0], "str/lower-case")?.to_lowercase().into(),
    ))
}

/// `str-upper-case`.
pub fn str_upper_case(vals: Vec<RValue>) -> Res {
    Ok(RValue::Str(
        string(&vals[0], "str/upper-case")?.to_uppercase().into(),
    ))
}

/// `str-blank`.
pub fn str_blank(vals: Vec<RValue>) -> Res {
    match &vals[0] {
        RValue::Nil => bool_v(true),
        RValue::Str(s) => bool_v(s.chars().all(java_whitespace)),
        other => Err(type_err("str/blank?", "a string or nil", other)),
    }
}

/// `str-chars`: the characters of a text, each a text of its own. A character is a whole
/// one, whatever `count` makes of the text; the empty text and nil have none.
pub fn str_chars(vals: Vec<RValue>) -> Res {
    match &vals[0] {
        RValue::Nil => Ok(RValue::Vector(RVector::new())),
        RValue::Str(s) => Ok(RValue::Vector(
            s.chars()
                .map(|c| RValue::Str(c.to_string().into()))
                .collect(),
        )),
        other => Err(type_err("str/chars", "a string or nil", other)),
    }
}

/// `str-join`.
pub fn str_join(vals: Vec<RValue>) -> Res {
    let (sep, coll) = match vals.len() {
        1 => (String::new(), &vals[0]),
        _ => (
            str_of(&vals[0]).map_err(|e| invalid("str/join", e.0))?,
            &vals[1],
        ),
    };
    let mut out = String::new();
    for (i, item) in seq_items(coll, "str/join")?.iter().enumerate() {
        if i > 0 {
            out.push_str(&sep);
        }
        out.push_str(&str_of(item).map_err(|e| invalid("str/join", e.0))?);
    }
    Ok(RValue::Str(out.into()))
}

/// `str-split`.
pub fn str_split(vals: Vec<RValue>) -> Res {
    for v in vals.iter().take(2) {
        string(v, "str/split")?;
    }
    json_form(&vals)?;
    crate::text::split(&vals)
}

/// `str-replace`.
pub fn str_replace(vals: Vec<RValue>) -> Res {
    for v in vals.iter().take(2) {
        string(v, "str/replace")?;
    }
    json_form(&vals)?;
    crate::text::replace(&vals)
}

/// `contains`.
pub fn contains(vals: Vec<RValue>) -> Res {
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

/// `empty`.
pub fn empty(vals: Vec<RValue>) -> Res {
    match &vals[0] {
        RValue::Nil => bool_v(true),
        RValue::Str(s) => bool_v(s.is_empty()),
        RValue::Vector(v) => bool_v(v.is_empty()),
        RValue::Set(s) => bool_v(s.is_empty()),
        RValue::Map(m) => bool_v(m.is_empty()),
        other => Err(type_err("empty?", "a collection, a string or nil", other)),
    }
}

/// `count`.
pub fn count(vals: Vec<RValue>) -> Res {
    Ok(RValue::Long(match &vals[0] {
        RValue::Nil => 0,
        RValue::Str(s) => {
            if s.is_ascii() {
                s.len() as i64
            } else {
                s.encode_utf16().count() as i64
            }
        }
        RValue::Vector(v) => v.len() as i64,
        RValue::Set(s) => s.len() as i64,
        RValue::Map(m) => m.len() as i64,
        other => return Err(type_err("count", "a collection, a string or nil", other)),
    }))
}

/// `some`.
pub fn some(vals: Vec<RValue>) -> Res {
    bool_v(!matches!(vals[0], RValue::Nil))
}

/// `nil-pred`.
pub fn nil_pred(vals: Vec<RValue>) -> Res {
    bool_v(matches!(vals[0], RValue::Nil))
}

/// `get`.
pub fn get(vals: Vec<RValue>) -> Res {
    Ok(lookup(&vals[0], &vals[1])?.unwrap_or_else(|| arg(&vals, 2)))
}

/// `get-in`.
pub fn get_in(vals: Vec<RValue>) -> Res {
    let path = seq_items(&vals[1], "get-in")?;
    let mut cursor = vals[0].clone();
    for key in path {
        match lookup(&cursor, &key)? {
            Some(next) => cursor = next,
            None => return Ok(arg(&vals, 2)),
        }
    }
    Ok(cursor)
}

/// Shared by `first`, `second`.
fn first_group(op: Op, vals: Vec<RValue>) -> Res {
    use Op as O;
    let i = if op == O::First { 0 } else { 1 };
    if let RValue::Vector(items) = &vals[0] {
        return Ok(items.get(i).cloned().unwrap_or(RValue::Nil));
    }
    Ok(
        seq_items(&vals[0], if i == 0 { "first" } else { "second" })?
            .into_iter()
            .nth(i)
            .unwrap_or(RValue::Nil),
    )
}

/// `first`.
pub fn first(vals: Vec<RValue>) -> Res {
    first_group(Op::First, vals)
}

/// `second`.
pub fn second(vals: Vec<RValue>) -> Res {
    first_group(Op::Second, vals)
}

/// `parse-long`.
pub fn parse_long(vals: Vec<RValue>) -> Res {
    let s = string(&vals[0], "parse-long")?;
    Ok(parse_java_long(s).map_or(RValue::Nil, RValue::Long))
}

/// `parse-double`.
pub fn parse_double(vals: Vec<RValue>) -> Res {
    parse_double_of(string(&vals[0], "parse-double")?)
}

/// `parse-boolean`.
pub fn parse_boolean(vals: Vec<RValue>) -> Res {
    Ok(match string(&vals[0], "parse-boolean")? {
        "true" => RValue::Bool(true),
        "false" => RValue::Bool(false),
        _ => RValue::Nil,
    })
}

/// `boolean`.
pub fn boolean(vals: Vec<RValue>) -> Res {
    bool_v(vals[0].truthy())
}

/// `string-pred`.
pub fn string_pred(vals: Vec<RValue>) -> Res {
    bool_v(matches!(vals[0], RValue::Str(_)))
}

/// `number-pred`.
pub fn number_pred(vals: Vec<RValue>) -> Res {
    bool_v(vals[0].is_number())
}

/// `boolean-pred`.
pub fn boolean_pred(vals: Vec<RValue>) -> Res {
    bool_v(matches!(vals[0], RValue::Bool(_)))
}

/// `map-pred`.
pub fn map_pred(vals: Vec<RValue>) -> Res {
    bool_v(matches!(vals[0], RValue::Map(_)))
}

/// `vector-pred`.
pub fn vector_pred(vals: Vec<RValue>) -> Res {
    bool_v(matches!(vals[0], RValue::Vector(_)))
}

/// `set-pred`.
pub fn set_pred(vals: Vec<RValue>) -> Res {
    bool_v(matches!(vals[0], RValue::Set(_)))
}

/// `coll-pred`.
pub fn coll_pred(vals: Vec<RValue>) -> Res {
    bool_v(matches!(
        vals[0],
        RValue::Vector(_) | RValue::Set(_) | RValue::Map(_)
    ))
}

/// `integer-pred`.
pub fn integer_pred(vals: Vec<RValue>) -> Res {
    bool_v(is_integer(&vals[0]))
}

/// `int-pred`.
pub fn int_pred(vals: Vec<RValue>) -> Res {
    bool_v(matches!(vals[0], RValue::Long(_)))
}

/// `double-pred`.
pub fn double_pred(vals: Vec<RValue>) -> Res {
    bool_v(matches!(vals[0], RValue::Double(_)))
}

// A keyword is its string: `name` and `keyword` give a string back as it is.
/// `name`.
pub fn name(vals: Vec<RValue>) -> Res {
    match &vals[0] {
        RValue::Str(s) => Ok(RValue::Str(s.clone())),
        other => Err(type_err("name", "a string", other)),
    }
}

/// `keyword-fn`.
pub fn keyword_fn(vals: Vec<RValue>) -> Res {
    match &vals[0] {
        RValue::Str(s) => Ok(RValue::Str(s.clone())),
        RValue::Nil => Ok(RValue::Nil),
        other => Err(type_err("keyword", "a string", other)),
    }
}

/// `set-fn`.
pub fn set_fn(vals: Vec<RValue>) -> Res {
    let mut set = RSet::new();
    for item in seq_items(&vals[0], "set")? {
        set.conj(item);
    }
    Ok(RValue::Set(set))
}

/// `vec-fn`.
pub fn vec_fn(vals: Vec<RValue>) -> Res {
    Ok(RValue::Vector(seq_items(&vals[0], "vec")?.into()))
}

/// `assoc`.
pub fn assoc(vals: Vec<RValue>) -> Res {
    assoc_of(vals)
}

/// `assoc-in`.
pub fn assoc_in(vals: Vec<RValue>) -> Res {
    let path = seq_items(&vals[1], "assoc-in")?;
    assoc_in_of(&vals[0], &path, vals[2].clone())
}

/// `dissoc`.
pub fn dissoc(vals: Vec<RValue>) -> Res {
    match &vals[0] {
        RValue::Nil => Ok(RValue::Nil),
        RValue::Map(m) => {
            let mut m = m.clone();
            for k in &vals[1..] {
                m.dissoc(k);
            }
            Ok(RValue::Map(m))
        }
        other => Err(type_err("dissoc", "a map or nil", other)),
    }
}

/// `merge`.
pub fn merge(vals: Vec<RValue>) -> Res {
    // The first map is kept as it is, and shared, not copied: the entries of the rest are
    // put into it in order.
    let mut acc: Option<RMap> = None;
    for v in &vals {
        match (v, &mut acc) {
            (RValue::Nil, _) => {}
            (RValue::Map(m), None) => acc = Some(m.clone()),
            (RValue::Map(m), Some(target)) => {
                for (k, val) in m.iter() {
                    target.assoc(k.clone(), val.clone());
                }
            }
            (other, _) => return Err(type_err("merge", "maps or nil", other)),
        }
    }
    Ok(acc.map_or(RValue::Nil, RValue::Map))
}

/// `select-keys`.
pub fn select_keys(vals: Vec<RValue>) -> Res {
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

/// `conj`.
pub fn conj(vals: Vec<RValue>) -> Res {
    conj_of(vals)
}

/// `concat`.
pub fn concat(vals: Vec<RValue>) -> Res {
    let mut out = Vec::new();
    for v in &vals {
        out.extend(seq_items(v, "concat")?);
    }
    Ok(RValue::Vector(out.into()))
}

/// Shared by `keys`, `vals`.
fn keys_group(op: Op, vals: Vec<RValue>) -> Res {
    use Op as O;
    match &vals[0] {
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
    }
}

/// `keys`.
pub fn keys(vals: Vec<RValue>) -> Res {
    keys_group(Op::Keys, vals)
}

/// `vals`.
pub fn vals(vals: Vec<RValue>) -> Res {
    keys_group(Op::Vals, vals)
}

/// `last`.
pub fn last(vals: Vec<RValue>) -> Res {
    if let RValue::Vector(items) = &vals[0] {
        return Ok(items.last().cloned().unwrap_or(RValue::Nil));
    }
    Ok(seq_items(&vals[0], "last")?.pop().unwrap_or(RValue::Nil))
}

/// `rest`.
pub fn rest(vals: Vec<RValue>) -> Res {
    // What is left of a vector is a view of it.
    if let RValue::Vector(items) = &vals[0] {
        return Ok(RValue::Vector(items.slice(1, items.len())));
    }
    let items = seq_items(&vals[0], "rest")?;
    Ok(RValue::Vector(items.into_iter().skip(1).collect()))
}

/// `nth`.
pub fn nth(vals: Vec<RValue>) -> Res {
    let items = match &vals[0] {
        RValue::Nil => return Ok(arg(&vals, 2)),
        RValue::Vector(v) => v,
        other => return Err(type_err("nth", "a vector or a sequence", other)),
    };
    let i = integer_arg(&vals[1], "nth")?;
    match (i >= 0).then(|| items.get(i as usize)).flatten() {
        Some(v) => Ok(v.clone()),
        None if vals.len() > 2 => Ok(vals[2].clone()),
        None => Err(OpError::IndexOutOfBounds {
            op: "nth",
            index: i,
            len: items.len(),
        }),
    }
}

/// Shared by `take`, `drop`.
fn take_group(op: Op, vals: Vec<RValue>) -> Res {
    use Op as O;
    let name = if op == O::Take { "take" } else { "drop" };
    let n = integer_arg(&vals[0], name)?.max(0) as usize;
    // A part of a vector is a view of it.
    if let RValue::Vector(items) = &vals[1] {
        return Ok(RValue::Vector(if op == O::Take {
            items.slice(0, n)
        } else {
            items.slice(n, items.len())
        }));
    }
    let items = seq_items(&vals[1], name)?;
    let out: Vec<RValue> = if op == O::Take {
        items.into_iter().take(n).collect()
    } else {
        items.into_iter().skip(n).collect()
    };
    Ok(RValue::Vector(out.into()))
}

/// `take`.
pub fn take(vals: Vec<RValue>) -> Res {
    take_group(Op::Take, vals)
}

/// `drop`.
pub fn drop(vals: Vec<RValue>) -> Res {
    take_group(Op::Drop, vals)
}

/// `distinct`.
pub fn distinct(vals: Vec<RValue>) -> Res {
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
    Ok(RValue::Vector(out.into()))
}

/// `reverse`.
pub fn reverse(vals: Vec<RValue>) -> Res {
    let mut items = seq_items(&vals[0], "reverse")?;
    items.reverse();
    Ok(RValue::Vector(items.into()))
}

/// `flatten`.
pub fn flatten(vals: Vec<RValue>) -> Res {
    let mut out = Vec::new();
    flatten_into(&vals[0], &mut out, true);
    Ok(RValue::Vector(out.into()))
}

/// `range`.
pub fn range(vals: Vec<RValue>) -> Res {
    range_of(&vals)
}

/// `subs`.
pub fn subs(vals: Vec<RValue>) -> Res {
    subs_of(&vals)
}

/// `compare`.
pub fn compare(vals: Vec<RValue>) -> Res {
    let c = compare_java(&vals[0], &vals[1]).map_err(|e| invalid("compare", e))?;
    Ok(RValue::Long(c))
}

/// `add`.
pub fn add(vals: Vec<RValue>) -> Res {
    arith_add(&vals)
}

/// `sub`.
pub fn sub(vals: Vec<RValue>) -> Res {
    arith_sub(&vals)
}

/// `mul`.
pub fn mul(vals: Vec<RValue>) -> Res {
    arith_mul(&vals)
}

/// `div`.
pub fn div(vals: Vec<RValue>) -> Res {
    divide(&vals)
}

/// Shared by `quot`, `rem`, `mod`.
fn quot_group(op: Op, vals: Vec<RValue>) -> Res {
    int_div(op, &vals[0], &vals[1])
}

/// `quot`.
pub fn quot(vals: Vec<RValue>) -> Res {
    quot_group(Op::Quot, vals)
}

/// `rem`.
pub fn rem(vals: Vec<RValue>) -> Res {
    quot_group(Op::Rem, vals)
}

/// `mod`.
pub fn mod_op(vals: Vec<RValue>) -> Res {
    quot_group(Op::Mod, vals)
}

/// `inc`.
pub fn inc(vals: Vec<RValue>) -> Res {
    match &vals[0] {
        RValue::Long(n) => n
            .checked_add(1)
            .map(RValue::Long)
            .ok_or_else(|| invalid("inc", "integer overflow")),
        RValue::BigInt(n) => Ok(RValue::BigInt(n + 1)),
        RValue::Double(f) => finite(f + 1.0, "inc"),
        other => Err(type_err("inc", "a number", other)),
    }
}

/// `dec`.
pub fn dec(vals: Vec<RValue>) -> Res {
    match &vals[0] {
        RValue::Long(n) => n
            .checked_sub(1)
            .map(RValue::Long)
            .ok_or_else(|| invalid("dec", "integer overflow")),
        RValue::BigInt(n) => Ok(RValue::BigInt(n - 1)),
        RValue::Double(f) => finite(f - 1.0, "dec"),
        other => Err(type_err("dec", "a number", other)),
    }
}

/// Shared by `min`, `max`.
fn min_group(op: Op, vals: Vec<RValue>) -> Res {
    use Op as O;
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

/// `min`.
pub fn min(vals: Vec<RValue>) -> Res {
    min_group(Op::Min, vals)
}

/// `max`.
pub fn max(vals: Vec<RValue>) -> Res {
    min_group(Op::Max, vals)
}

/// `abs`.
pub fn abs(vals: Vec<RValue>) -> Res {
    match &vals[0] {
        RValue::Long(n) => n
            .checked_abs()
            .map(RValue::Long)
            .ok_or_else(|| invalid("abs", "integer overflow")),
        RValue::BigInt(n) => Ok(RValue::BigInt(n.abs())),
        RValue::Double(f) => Ok(RValue::Double(f.abs())),
        other => Err(type_err("abs", "a number", other)),
    }
}

/// Shared by `zero-pred`, `pos-pred`, `neg-pred`.
fn zero_pred_group(op: Op, vals: Vec<RValue>) -> Res {
    use Op as O;
    if let RValue::Long(n) = vals[0] {
        return bool_v(match op {
            O::ZeroPred => n == 0,
            O::PosPred => n > 0,
            _ => n < 0,
        });
    }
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

/// `zero-pred`.
pub fn zero_pred(vals: Vec<RValue>) -> Res {
    zero_pred_group(Op::ZeroPred, vals)
}

/// `pos-pred`.
pub fn pos_pred(vals: Vec<RValue>) -> Res {
    zero_pred_group(Op::PosPred, vals)
}

/// `neg-pred`.
pub fn neg_pred(vals: Vec<RValue>) -> Res {
    zero_pred_group(Op::NegPred, vals)
}

/// Shared by `even-pred`, `odd-pred`.
fn even_pred_group(op: Op, vals: Vec<RValue>) -> Res {
    use Op as O;
    let even = match &vals[0] {
        RValue::Long(n) => n & 1 == 0,
        RValue::BigInt(n) => n.is_even(),
        other => {
            let name = if op == O::EvenPred { "even?" } else { "odd?" };
            return Err(type_err(name, "an integer", other));
        }
    };
    bool_v(if op == O::EvenPred { even } else { !even })
}

/// `even-pred`.
pub fn even_pred(vals: Vec<RValue>) -> Res {
    even_pred_group(Op::EvenPred, vals)
}

/// `odd-pred`.
pub fn odd_pred(vals: Vec<RValue>) -> Res {
    even_pred_group(Op::OddPred, vals)
}

/// `int-cast`.
pub fn int_cast(vals: Vec<RValue>) -> Res {
    let n = match &vals[0] {
        RValue::Long(n) => *n,
        RValue::BigInt(n) => n.to_i64().unwrap_or(i64::MAX),
        RValue::Double(f) => f.trunc().clamp(i64::MIN as f64, i64::MAX as f64) as i64,
        other => return Err(type_err("int", "a number", other)),
    };
    if i32::try_from(n).is_err() || matches!(&vals[0], RValue::Double(f) if f.trunc() != (n as f64))
    {
        return Err(invalid("int", "value out of range for int"));
    }
    Ok(RValue::Long(n))
}

/// `double-cast`.
pub fn double_cast(vals: Vec<RValue>) -> Res {
    number(&vals[0], "double")?;
    finite(to_f64(&vals[0]), "double")
}

/// `math-round`, when `vals.len() == 2`.
fn math_round_guarded(vals: Vec<RValue>) -> Res {
    number(&vals[0], "math/round")?;
    let places = match as_i64(&vals[1]) {
        Some(p) if (0..=crate::value::MAX_ROUND_PLACES).contains(&p) => p as u32,
        _ => {
            return Err(invalid(
                "math/round",
                format!(
                    "decimal places are a whole number from 0 to {}",
                    crate::value::MAX_ROUND_PLACES
                ),
            ));
        }
    };
    finite(
        crate::value::round_to_places(to_f64(&vals[0]), places),
        "math/round",
    )
}

/// `math-round`.
pub fn math_round(vals: Vec<RValue>) -> Res {
    if vals.len() == 2 {
        return math_round_guarded(vals);
    }
    number(&vals[0], "math/round")?;
    let f = to_f64(&vals[0]);
    // `Math.round`: floor(x + 0.5), clamped to the long range.
    let r = (f + 0.5).floor();
    Ok(RValue::Long(
        r.clamp(i64::MIN as f64, i64::MAX as f64) as i64
    ))
}

/// `math-floor`.
pub fn math_floor(vals: Vec<RValue>) -> Res {
    number(&vals[0], "math/floor")?;
    finite(to_f64(&vals[0]).floor(), "math/floor")
}

/// `math-ceil`.
pub fn math_ceil(vals: Vec<RValue>) -> Res {
    number(&vals[0], "math/ceil")?;
    finite(to_f64(&vals[0]).ceil(), "math/ceil")
}

/// `math-sqrt`.
pub fn math_sqrt(vals: Vec<RValue>) -> Res {
    number(&vals[0], "math/sqrt")?;
    finite(to_f64(&vals[0]).sqrt(), "math/sqrt")
}

/// `math-pow`.
pub fn math_pow(vals: Vec<RValue>) -> Res {
    number(&vals[0], "math/pow")?;
    number(&vals[1], "math/pow")?;
    // Not `f64::powf`, which is the platform's and differs between a host and wasm in the
    // last digit.
    finite(libm::pow(to_f64(&vals[0]), to_f64(&vals[1])), "math/pow")
}

#[cfg(not(feature = "time"))]
fn time_unavailable(op: &'static str) -> Res {
    Err(invalid(
        op,
        "this runtime module was built without the `time` feature",
    ))
}

/// `time-parse`.
pub fn time_parse(vals: Vec<RValue>) -> Res {
    #[cfg(feature = "time")]
    {
        json_form(&vals)?;
        crate::time::parse(&vals)
    }
    #[cfg(not(feature = "time"))]
    {
        let _ = vals;
        time_unavailable("time/parse")
    }
}

/// `time-format-iso`.
pub fn time_format_iso(vals: Vec<RValue>) -> Res {
    #[cfg(feature = "time")]
    {
        json_form(&vals)?;
        crate::time::format_iso(&vals)
    }
    #[cfg(not(feature = "time"))]
    {
        let _ = vals;
        time_unavailable("time/format-iso")
    }
}

/// `time-format`.
pub fn time_format(vals: Vec<RValue>) -> Res {
    #[cfg(feature = "time")]
    {
        json_form(&vals)?;
        crate::time::format(&vals)
    }
    #[cfg(not(feature = "time"))]
    {
        let _ = vals;
        time_unavailable("time/format")
    }
}

/// `time-plus`.
pub fn time_plus(vals: Vec<RValue>) -> Res {
    #[cfg(feature = "time")]
    {
        json_form(&vals)?;
        crate::time::plus(&vals)
    }
    #[cfg(not(feature = "time"))]
    {
        let _ = vals;
        time_unavailable("time/plus")
    }
}

/// `time-between`.
pub fn time_between(vals: Vec<RValue>) -> Res {
    #[cfg(feature = "time")]
    {
        json_form(&vals)?;
        crate::time::between(&vals)
    }
    #[cfg(not(feature = "time"))]
    {
        let _ = vals;
        time_unavailable("time/between")
    }
}

/// `time-round`.
pub fn time_round(vals: Vec<RValue>) -> Res {
    #[cfg(feature = "time")]
    {
        json_form(&vals)?;
        crate::time::round(&vals)
    }
    #[cfg(not(feature = "time"))]
    {
        let _ = vals;
        time_unavailable("time/round")
    }
}

/// `time-field`.
pub fn time_field(vals: Vec<RValue>) -> Res {
    #[cfg(feature = "time")]
    {
        json_form(&vals)?;
        crate::time::field(&vals)
    }
    #[cfg(not(feature = "time"))]
    {
        let _ = vals;
        time_unavailable("time/field")
    }
}

/// `fail`: raise the argument as an error. It never gives a value.
pub fn fail(vals: Vec<RValue>) -> Res {
    Err(raised(&arg(&vals, 0)))
}

// ============================================================================
// What the operators share
// ============================================================================

/// The functions of `runtara.time`, `str/split` and `str/replace` take
/// only values that have a JSON form: an argument with none (an integer beyond 64 bits, a map
/// whose keys collide as JSON) is refused, whether or not the function would read it.
fn json_form(vals: &[RValue]) -> Result<(), OpError> {
    for v in vals {
        encode(v).map_err(|e| invalid("argument", e.0))?;
    }
    Ok(())
}

fn finite(f: f64, op: &'static str) -> Res {
    if f.is_finite() {
        Ok(RValue::Double(f))
    } else {
        Err(OpError::NonFiniteNumber { op })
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
fn parse_double_of(s: &str) -> Res {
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

fn assoc_of(vals: Vec<RValue>) -> Res {
    let mut it = vals.into_iter();
    let mut coll = it.next().unwrap_or(RValue::Nil);
    while let Some(k) = it.next() {
        let v = it.next().unwrap_or(RValue::Nil);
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
                return Err(OpError::IndexOutOfBounds {
                    op: "assoc",
                    index: i,
                    len: items.len(),
                });
            }
            if i as usize == items.len() {
                items.push(v);
            } else {
                items.set(i as usize, v);
            }
            Ok(RValue::Vector(items))
        }
        other => Err(type_err("assoc", "a map, a vector or nil", &other)),
    }
}

fn assoc_in_of(coll: &RValue, path: &[RValue], v: RValue) -> Res {
    let Some((k, rest)) = path.split_first() else {
        return Ok(v);
    };
    let inner = if rest.is_empty() {
        v
    } else {
        let current = lookup(coll, k)?.unwrap_or(RValue::Nil);
        assoc_in_of(&current, rest, v)?
    };
    assoc1(coll.clone(), k.clone(), inner)
}

fn conj_of(vals: Vec<RValue>) -> Res {
    let mut it = vals.into_iter();
    let Some(mut coll) = it.next() else {
        return Ok(RValue::Vector(RVector::new()));
    };
    for x in it {
        coll = match coll {
            RValue::Nil => RValue::Vector(vec![x].into()),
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

fn range_of(vals: &[RValue]) -> Res {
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
fn subs_of(vals: &[RValue]) -> Res {
    let s = string(&vals[0], "subs")?;
    let start = integer_arg(&vals[1], "subs")?;
    if s.is_ascii() {
        let len = s.len() as i64;
        let end = match vals.get(2) {
            Some(v) => integer_arg(v, "subs")?,
            None => len,
        };
        if start < 0 || end > len || start > end {
            return Err(OpError::IndexOutOfBounds {
                op: "subs",
                index: if start < 0 || start > end { start } else { end },
                len: s.len(),
            });
        }
        return Ok(RValue::Str(s[start as usize..end as usize].into()));
    }
    let units: Vec<u16> = s.encode_utf16().collect();
    let len = units.len() as i64;
    let end = match vals.get(2) {
        Some(v) => integer_arg(v, "subs")?,
        None => len,
    };
    if start < 0 || end > len || start > end {
        return Err(OpError::IndexOutOfBounds {
            op: "subs",
            index: if start < 0 || start > end { start } else { end },
            len: units.len(),
        });
    }
    String::from_utf16(&units[start as usize..end as usize])
        .map(|text| RValue::Str(text.into()))
        .map_err(|_| invalid("subs", "the cut falls inside a character"))
}

/// `compare`: numbers give -1, 0 or 1; strings and keywords give the
/// difference of the first differing UTF-16 units (or of the lengths); vectors value::compare lengths,
/// then elements.
fn compare_java(a: &RValue, b: &RValue) -> Result<i64, String> {
    fn strings(x: &str, y: &str) -> i64 {
        if x.is_ascii() && y.is_ascii() {
            for (&u, &v) in x.as_bytes().iter().zip(y.as_bytes()) {
                if u != v {
                    return i64::from(u) - i64::from(v);
                }
            }
            return x.len() as i64 - y.len() as i64;
        }
        let mut xi = x.encode_utf16();
        let mut yi = y.encode_utf16();
        loop {
            match (xi.next(), yi.next()) {
                (Some(u), Some(v)) if u != v => return i64::from(u) - i64::from(v),
                (Some(_), Some(_)) => continue,
                (Some(_), None) => return 1 + xi.count() as i64,
                (None, Some(_)) => return -(1 + yi.count() as i64),
                (None, None) => return 0,
            }
        }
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
        _ => match value::compare(a, b).map_err(|e| e.0)? {
            Ordering::Less => -1,
            Ordering::Equal => 0,
            Ordering::Greater => 1,
        },
    })
}

fn op_name(op: Op) -> &'static str {
    match op {
        Op::Add => "+",
        Op::Sub => "-",
        Op::Mul => "*",
        Op::Quot => "quot",
        Op::Rem => "rem",
        Op::Mod => "mod",
        _ => "/",
    }
}

/// `+`, `-`, `*`: a double makes the result a double; otherwise a big integer makes it a big
/// integer; two longs stay a long, and overflowing the long range is an error.
///
/// Specialized per operator so linking `+` does not retain `BigInt` multiplication or
/// subtraction.
#[inline(always)]
fn arith_fold(
    name: &'static str,
    empty: i64,
    unary_neg: bool,
    vals: &[RValue],
    f_op: impl Fn(f64, f64) -> f64,
    b_op: impl Fn(BigInt, &BigInt) -> BigInt,
    i_op: impl Fn(i64, i64) -> Option<i64>,
) -> Res {
    if let [RValue::Long(a), RValue::Long(b)] = vals {
        return i_op(*a, *b)
            .map(RValue::Long)
            .ok_or_else(|| invalid(name, "integer overflow"));
    }
    let mut any_double = false;
    let mut any_big = false;
    for v in vals {
        match v {
            RValue::Long(_) => {}
            RValue::Double(_) => any_double = true,
            RValue::BigInt(_) => any_big = true,
            other => return Err(type_err(name, "a number", other)),
        }
    }
    if vals.is_empty() {
        return Ok(RValue::Long(empty));
    }
    if unary_neg && vals.len() == 1 {
        return match &vals[0] {
            RValue::Long(n) => n
                .checked_neg()
                .map(RValue::Long)
                .ok_or_else(|| invalid(name, "integer overflow")),
            RValue::BigInt(n) => Ok(RValue::BigInt(-n)),
            RValue::Double(f) => Ok(RValue::Double(-f)),
            _ => unreachable!("checked above"),
        };
    }
    if any_double {
        let mut acc = to_f64(&vals[0]);
        for v in &vals[1..] {
            acc = f_op(acc, to_f64(v));
        }
        return finite(acc, name);
    }
    if any_big {
        let mut acc = bigint_of(&vals[0]).expect("checked above");
        for v in &vals[1..] {
            let rhs = bigint_of(v).expect("checked above");
            acc = b_op(acc, &rhs);
        }
        return Ok(RValue::BigInt(acc));
    }
    let mut acc = as_i64(&vals[0]).expect("checked above");
    for v in &vals[1..] {
        let rhs = as_i64(v).expect("checked above");
        acc = i_op(acc, rhs).ok_or_else(|| invalid(name, "integer overflow"))?;
    }
    Ok(RValue::Long(acc))
}

fn arith_add(vals: &[RValue]) -> Res {
    arith_fold(
        "+",
        0,
        false,
        vals,
        |a, b| a + b,
        |a, b| a + b,
        i64::checked_add,
    )
}

fn arith_sub(vals: &[RValue]) -> Res {
    arith_fold(
        "-",
        0,
        true,
        vals,
        |a, b| a - b,
        |a, b| a - b,
        i64::checked_sub,
    )
}

fn arith_mul(vals: &[RValue]) -> Res {
    arith_fold(
        "*",
        1,
        false,
        vals,
        |a, b| a * b,
        |a, b| a * b,
        i64::checked_mul,
    )
}

/// `/`: exact for integers that divide evenly, a decimal otherwise (`(/ 10 4)` is `2.5`);
/// division by zero and a result that is not finite are refused.
fn divide(vals: &[RValue]) -> Res {
    let (mut acc, rest) = if vals.len() == 1 {
        (RValue::Long(1), vals)
    } else {
        (vals[0].clone(), &vals[1..])
    };
    number(&acc, "/")?;
    for d in rest {
        number(d, "/")?;
        acc = match (&acc, d) {
            (RValue::Long(a), RValue::Long(b)) => {
                if *b == 0 {
                    return Err(OpError::DivisionByZero);
                }
                if *a == i64::MIN && *b == -1 {
                    return Err(invalid("/", "integer overflow"));
                }
                if *a % *b == 0 {
                    RValue::Long(*a / *b)
                } else {
                    finite(*a as f64 / *b as f64, "/")?
                }
            }
            (x, y) if matches!(x, RValue::Double(_)) || matches!(y, RValue::Double(_)) => {
                let q = to_f64(y);
                if q == 0.0 && !matches!(y, RValue::Double(_)) {
                    return Err(OpError::DivisionByZero);
                }
                finite(to_f64(x) / q, "/")?
            }
            (x, y) => {
                let (p, q) = (
                    bigint_of(x).unwrap_or_default(),
                    bigint_of(y).unwrap_or_default(),
                );
                if q.is_zero() {
                    return Err(OpError::DivisionByZero);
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

fn int_div(op: Op, a: &RValue, b: &RValue) -> Res {
    if let (RValue::Long(x), RValue::Long(y)) = (a, b) {
        if *y == 0 {
            return Err(OpError::DivisionByZero);
        }
        return match op {
            Op::Quot => x
                .checked_div(*y)
                .map(RValue::Long)
                .ok_or_else(|| invalid(op_name(op), "integer overflow")),
            Op::Rem => {
                if *x == i64::MIN && *y == -1 {
                    Ok(RValue::Long(0))
                } else {
                    Ok(RValue::Long(*x % *y))
                }
            }
            _ => {
                if *x == i64::MIN && *y == -1 {
                    Ok(RValue::Long(0))
                } else {
                    let r = *x % *y;
                    let m = if r != 0 && (r < 0) != (*y < 0) {
                        r + *y
                    } else {
                        r
                    };
                    Ok(RValue::Long(m))
                }
            }
        };
    }
    let name = op_name(op);
    number(a, name)?;
    number(b, name)?;
    if matches!(a, RValue::Double(_)) || matches!(b, RValue::Double(_)) {
        let (x, y) = (to_f64(a), to_f64(b));
        if y == 0.0 {
            return Err(OpError::DivisionByZero);
        }
        // The remainder: n - trunc(n/d)·d (not IEEE fmod); `mod` adds d when
        // the signs differ.
        let q = x / y;
        if !(i64::MIN as f64..=i64::MAX as f64).contains(&q) {
            return Err(invalid(name, "the quotient is out of the long range"));
        }
        let rem = x - (q as i64 as f64) * y;
        let r = match op {
            Op::Quot => q.trunc(),
            Op::Rem => rem,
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
        return Err(OpError::DivisionByZero);
    }
    let r = match op {
        Op::Quot => &x / &y,
        Op::Rem => &x % &y,
        _ => x.mod_floor(&y),
    };
    if matches!(a, RValue::BigInt(_)) || matches!(b, RValue::BigInt(_)) {
        return Ok(RValue::BigInt(r));
    }
    r.to_i64()
        .map(RValue::Long)
        .ok_or_else(|| invalid(name, "integer overflow"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_operator_has_its_own_name_and_function_name() {
        let names: HashSet<_> = Op::ALL.iter().map(|op| op.name()).collect();
        let functions: HashSet<_> = Op::ALL.iter().map(|op| op.function_name()).collect();
        assert_eq!(names.len(), Op::ALL.len());
        assert_eq!(functions.len(), Op::ALL.len());
        assert_eq!(Op::ALL.len(), 103);
    }

    #[test]
    fn a_function_name_is_the_name_in_snake_case() {
        assert_eq!(Op::StrLowerCase.name(), "str-lower-case");
        assert_eq!(Op::StrLowerCase.function_name(), "str_lower_case");
        // `mod` is a keyword, and `==` is not an identifier.
        assert_eq!(Op::Mod.function_name(), "mod_op");
        assert_eq!(Op::NumEq.name(), "==");
        assert_eq!(Op::NumEq.function_name(), "num_eq");
    }

    #[test]
    fn an_operator_applies_through_its_name_or_its_function() {
        let args = || vec![RValue::Long(2), RValue::Long(3)];
        assert_val!(Op::Add.apply(args()).unwrap(), RValue::Long(5));
        assert_val!(add(args()).unwrap(), RValue::Long(5));
        assert_val!(Op::Mul.function()(args()).unwrap(), RValue::Long(6));
        assert!(
            Op::Div
                .apply(vec![RValue::Long(1), RValue::Long(0)])
                .is_err()
        );
    }

    #[test]
    fn a_power_is_the_same_on_every_platform() {
        // The platform's `powf` gives ...186 here on some hosts.
        let pow = math_pow(vec![RValue::Double(2.5), RValue::Double(2.5)]).unwrap();
        assert_val!(pow, RValue::Double(9.882117688026185));
        let exact = math_pow(vec![RValue::Long(2), RValue::Long(10)]).unwrap();
        assert_val!(exact, RValue::Double(1024.0));
    }

    #[test]
    fn operators_sharing_a_body_stay_distinct() {
        let args = || vec![RValue::Long(7), RValue::Long(2)];
        assert_val!(quot(args()).unwrap(), RValue::Long(3));
        assert_val!(rem(args()).unwrap(), RValue::Long(1));
        assert_val!(lt(args()).unwrap(), RValue::Bool(false));
        assert_val!(gt(args()).unwrap(), RValue::Bool(true));
        // `math/round` with places and without are one operator.
        assert_val!(
            math_round(vec![RValue::Double(2.5)]).unwrap(),
            RValue::Long(3)
        );
        assert_val!(
            math_round(vec![RValue::Double(2.345), RValue::Long(2)]).unwrap(),
            RValue::Double(2.35)
        );
    }

    #[test]
    fn i64_fast_paths_handle_overflow_and_sign_edge_cases() {
        // Overflow in checked i64 arithmetic.
        assert!(add(vec![RValue::Long(i64::MAX), RValue::Long(1)]).is_err());
        assert!(sub(vec![RValue::Long(i64::MIN), RValue::Long(1)]).is_err());
        assert!(mul(vec![RValue::Long(i64::MIN), RValue::Long(-1)]).is_err());
        assert!(inc(vec![RValue::Long(i64::MAX)]).is_err());
        assert!(dec(vec![RValue::Long(i64::MIN)]).is_err());
        assert!(div(vec![RValue::Long(i64::MIN), RValue::Long(-1)]).is_err());
        assert!(quot(vec![RValue::Long(i64::MIN), RValue::Long(-1)]).is_err());

        // `rem` and `mod` on `i64::MIN` and `-1` must not panic and give 0.
        assert_val!(
            rem(vec![RValue::Long(i64::MIN), RValue::Long(-1)]).unwrap(),
            RValue::Long(0)
        );
        assert_val!(
            mod_op(vec![RValue::Long(i64::MIN), RValue::Long(-1)]).unwrap(),
            RValue::Long(0)
        );

        // Sign combinations of `mod` vs `rem`.
        assert_val!(
            mod_op(vec![RValue::Long(-7), RValue::Long(3)]).unwrap(),
            RValue::Long(2)
        );
        assert_val!(
            mod_op(vec![RValue::Long(7), RValue::Long(-3)]).unwrap(),
            RValue::Long(-2)
        );
        assert_val!(
            mod_op(vec![RValue::Long(-7), RValue::Long(-3)]).unwrap(),
            RValue::Long(-1)
        );
        assert_val!(
            rem(vec![RValue::Long(-7), RValue::Long(3)]).unwrap(),
            RValue::Long(-1)
        );
        assert_val!(
            div(vec![RValue::Long(10), RValue::Long(4)]).unwrap(),
            RValue::Double(2.5)
        );
        assert_val!(
            div(vec![RValue::Long(10), RValue::Long(2)]).unwrap(),
            RValue::Long(5)
        );

        // `even?` / `odd?` on negative and boundary longs.
        assert_val!(
            even_pred(vec![RValue::Long(i64::MIN)]).unwrap(),
            RValue::Bool(true)
        );
        assert_val!(
            odd_pred(vec![RValue::Long(i64::MAX)]).unwrap(),
            RValue::Bool(true)
        );
        assert_val!(
            even_pred(vec![RValue::Long(-3)]).unwrap(),
            RValue::Bool(false)
        );
        assert_val!(
            odd_pred(vec![RValue::Long(-3)]).unwrap(),
            RValue::Bool(true)
        );
    }

    #[test]
    fn string_fast_paths_match_utf16_semantics_for_ascii_and_unicode() {
        // ASCII fast paths.
        assert_val!(
            count(vec![RValue::Str("hello".into())]).unwrap(),
            RValue::Long(5)
        );
        assert_val!(
            subs(vec![
                RValue::Str("abcdef".into()),
                RValue::Long(1),
                RValue::Long(4)
            ])
            .unwrap(),
            RValue::Str("bcd".into())
        );
        assert_val!(
            compare(vec![RValue::Str("abc".into()), RValue::Str("abd".into())]).unwrap(),
            RValue::Long(-1)
        );
        assert_val!(
            compare(vec![RValue::Str("ab".into()), RValue::Str("abc".into())]).unwrap(),
            RValue::Long(-1)
        );

        // Non-ASCII including surrogate pair (😀 is 2 UTF-16 units).
        assert_val!(
            count(vec![RValue::Str("a😀b".into())]).unwrap(),
            RValue::Long(4)
        );
        assert_val!(
            subs(vec![
                RValue::Str("a😀b".into()),
                RValue::Long(1),
                RValue::Long(3)
            ])
            .unwrap(),
            RValue::Str("😀".into())
        );
        assert!(
            subs(vec![
                RValue::Str("a😀b".into()),
                RValue::Long(1),
                RValue::Long(2)
            ])
            .is_err()
        );
        assert_val!(
            compare(vec![RValue::Str("a😀".into()), RValue::Str("a😀b".into())]).unwrap(),
            RValue::Long(-1)
        );
        assert_val!(
            compare(vec![RValue::Str("a😀b".into()), RValue::Str("a😀".into())]).unwrap(),
            RValue::Long(1)
        );
    }
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The JSON Schema a dry run checks agent inputs and outputs against, and
//! the values it synthesizes from one.
//!
//! A subset, enough for capability schemas: `type` (one or several,
//! `nullable`), `enum`, `const`, `properties`, `required`,
//! `additionalProperties`, `items`, `anyOf`/`oneOf`/`allOf`, the numeric and
//! length bounds. Anything else is not checked. A check never fails a run:
//! what it finds is reported in the trace.

use serde_json::{Map, Value};

/// How deep a check or a synthesized value goes: a schema that refers to
/// itself without end stops here.
const MAX_DEPTH: usize = 32;

/// What `value` breaks of `schema`, one message per mismatch, each naming
/// where (`$`, `$.field`, `$[0]`).
pub fn check(schema: &Value, value: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    check_at(schema, value, "$", 0, &mut errors);
    errors
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn is_type(value: &Value, ty: &str) -> bool {
    match ty {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "integer" => match value {
            Value::Number(n) => {
                n.is_i64() || n.is_u64() || n.as_f64().is_some_and(|f| f.fract() == 0.0)
            }
            _ => false,
        },
        "number" => value.is_number(),
        "string" => value.is_string(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        // An unknown type name is not something to hold a value to.
        _ => true,
    }
}

fn declared_types(schema: &Map<String, Value>) -> Option<Vec<String>> {
    let mut types: Vec<String> = match schema.get("type")? {
        Value::String(ty) => vec![ty.clone()],
        Value::Array(types) => types
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        _ => return None,
    };
    if schema.get("nullable").and_then(Value::as_bool) == Some(true) {
        types.push("null".into());
    }
    Some(types)
}

fn check_at(schema: &Value, value: &Value, at: &str, depth: usize, errors: &mut Vec<String>) {
    if depth > MAX_DEPTH {
        return;
    }
    let schema = match schema {
        Value::Bool(false) => {
            errors.push(format!("{at}: no value is allowed here"));
            return;
        }
        Value::Object(schema) => schema,
        _ => return,
    };
    if let Some(types) = declared_types(schema)
        && !types.iter().any(|ty| is_type(value, ty))
    {
        errors.push(format!(
            "{at}: expected {}, got {}",
            types.join(" or "),
            type_name(value)
        ));
        return;
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.contains(value)
    {
        errors.push(format!(
            "{at}: {value} is not one of {}",
            Value::from(allowed.clone())
        ));
    }
    if let Some(constant) = schema.get("const")
        && constant != value
    {
        errors.push(format!("{at}: expected {constant}, got {value}"));
    }
    for (keyword, any) in [("anyOf", true), ("oneOf", true)] {
        if let Some(options) = schema.get(keyword).and_then(Value::as_array)
            && !options.is_empty()
            && !options.iter().any(|option| {
                let mut sub = Vec::new();
                check_at(option, value, at, depth + 1, &mut sub);
                sub.is_empty() == any
            })
        {
            errors.push(format!("{at}: matches none of {keyword}"));
        }
    }
    if let Some(all) = schema.get("allOf").and_then(Value::as_array) {
        for option in all {
            check_at(option, value, at, depth + 1, errors);
        }
    }
    match value {
        Value::Object(object) => check_object(schema, object, at, depth, errors),
        Value::Array(items) => {
            if let Some(min) = schema.get("minItems").and_then(Value::as_u64)
                && (items.len() as u64) < min
            {
                errors.push(format!("{at}: fewer than {min} items"));
            }
            if let Some(max) = schema.get("maxItems").and_then(Value::as_u64)
                && (items.len() as u64) > max
            {
                errors.push(format!("{at}: more than {max} items"));
            }
            if let Some(item_schema) = schema.get("items") {
                for (index, item) in items.iter().enumerate() {
                    check_at(
                        item_schema,
                        item,
                        &format!("{at}[{index}]"),
                        depth + 1,
                        errors,
                    );
                }
            }
        }
        Value::String(text) => {
            let length = text.chars().count() as u64;
            if let Some(min) = schema.get("minLength").and_then(Value::as_u64)
                && length < min
            {
                errors.push(format!("{at}: shorter than {min} characters"));
            }
            if let Some(max) = schema.get("maxLength").and_then(Value::as_u64)
                && length > max
            {
                errors.push(format!("{at}: longer than {max} characters"));
            }
        }
        Value::Number(number) => {
            let number = number.as_f64().unwrap_or_default();
            if let Some(min) = schema.get("minimum").and_then(Value::as_f64)
                && number < min
            {
                errors.push(format!("{at}: {number} is less than {min}"));
            }
            if let Some(max) = schema.get("maximum").and_then(Value::as_f64)
                && number > max
            {
                errors.push(format!("{at}: {number} is more than {max}"));
            }
        }
        _ => {}
    }
}

fn check_object(
    schema: &Map<String, Value>,
    object: &Map<String, Value>,
    at: &str,
    depth: usize,
    errors: &mut Vec<String>,
) {
    let properties = schema.get("properties").and_then(Value::as_object);
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for name in required.iter().filter_map(Value::as_str) {
            if !object.contains_key(name) {
                errors.push(format!("{at}: missing required field `{name}`"));
            }
        }
    }
    for (name, field) in object {
        let field_at = format!("{at}.{name}");
        match properties.and_then(|properties| properties.get(name)) {
            Some(field_schema) => check_at(field_schema, field, &field_at, depth + 1, errors),
            None => match schema.get("additionalProperties") {
                Some(Value::Bool(false)) => {
                    errors.push(format!("{at}: unexpected field `{name}`"));
                }
                Some(extra @ Value::Object(_)) => {
                    check_at(extra, field, &field_at, depth + 1, errors)
                }
                _ => {}
            },
        }
    }
}

/// A value `schema` accepts, made from what it says of itself: its
/// `example`, `examples[0]`, `default`, `const` or first `enum` value, else
/// one of its type (an object with its required fields, an empty array, the
/// least number in range, a string of the least length).
pub fn synthesize(schema: &Value) -> Value {
    synthesize_at(schema, 0)
}

fn synthesize_at(schema: &Value, depth: usize) -> Value {
    let Some(schema) = schema.as_object() else {
        return Value::Null;
    };
    if depth > MAX_DEPTH {
        return Value::Null;
    }
    for keyword in ["example", "default", "const"] {
        if let Some(value) = schema.get(keyword) {
            return value.clone();
        }
    }
    for keyword in ["examples", "enum"] {
        if let Some(first) = schema
            .get(keyword)
            .and_then(Value::as_array)
            .and_then(|values| values.first())
        {
            return first.clone();
        }
    }
    for keyword in ["anyOf", "oneOf", "allOf"] {
        if let Some(first) = schema
            .get(keyword)
            .and_then(Value::as_array)
            .and_then(|options| options.first())
        {
            return synthesize_at(first, depth + 1);
        }
    }
    let ty = declared_types(schema)
        .and_then(|types| types.into_iter().find(|ty| ty != "null"))
        .unwrap_or_else(|| {
            if schema.contains_key("properties") {
                "object".into()
            } else if schema.contains_key("items") {
                "array".into()
            } else {
                "null".into()
            }
        });
    match ty.as_str() {
        "object" => {
            let mut object = Map::new();
            let properties = schema.get("properties").and_then(Value::as_object);
            let required = schema.get("required").and_then(Value::as_array);
            if let (Some(properties), Some(required)) = (properties, required) {
                for name in required.iter().filter_map(Value::as_str) {
                    let field = properties.get(name).cloned().unwrap_or(Value::Null);
                    object.insert(name.to_owned(), synthesize_at(&field, depth + 1));
                }
            }
            Value::Object(object)
        }
        "array" => {
            let min = schema.get("minItems").and_then(Value::as_u64).unwrap_or(0);
            let item = schema.get("items").cloned().unwrap_or(Value::Null);
            Value::Array(
                (0..min.min(16))
                    .map(|_| synthesize_at(&item, depth + 1))
                    .collect(),
            )
        }
        "string" => {
            let min = schema.get("minLength").and_then(Value::as_u64).unwrap_or(0);
            Value::String("x".repeat(min.min(1024) as usize))
        }
        "integer" => Value::from(
            schema
                .get("minimum")
                .and_then(Value::as_f64)
                .map(|min| min.ceil() as i64)
                .unwrap_or(0),
        ),
        "number" => serde_json::Number::from_f64(
            schema.get("minimum").and_then(Value::as_f64).unwrap_or(0.0),
        )
        .map(Value::Number)
        .unwrap_or(Value::Null),
        "boolean" => Value::Bool(false),
        _ => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn order() -> Value {
        json!({
            "type": "object",
            "required": ["id", "lines"],
            "properties": {
                "id": {"type": "string", "minLength": 1},
                "total": {"type": "number", "minimum": 0},
                "status": {"enum": ["open", "closed"]},
                "lines": {"type": "array", "items": {"type": "object", "required": ["sku"],
                          "properties": {"sku": {"type": "string"}}}}
            },
            "additionalProperties": false
        })
    }

    #[test]
    fn a_matching_value_has_no_errors() {
        let value = json!({"id": "o-1", "total": 3.5, "status": "open", "lines": [{"sku": "a"}]});
        assert!(check(&order(), &value).is_empty());
    }

    #[test]
    fn mismatches_name_where_they_are() {
        let value = json!({"total": -1, "status": "lost", "lines": [{"qty": 1}], "extra": true});
        let errors = check(&order(), &value);
        for expected in [
            "$: missing required field `id`",
            "$.total: -1 is less than 0",
            "$.status: \"lost\" is not one of",
            "$.lines[0]: missing required field `sku`",
            "$: unexpected field `extra`",
        ] {
            assert!(
                errors.iter().any(|error| error.starts_with(expected)),
                "{expected} in {errors:?}"
            );
        }
        assert_eq!(
            check(&json!({"type": "integer"}), &json!("7")),
            ["$: expected integer, got string"]
        );
        assert!(check(&json!({"type": "string", "nullable": true}), &Value::Null).is_empty());
    }

    #[test]
    fn a_synthesized_value_passes_its_schema() {
        let made = synthesize(&order());
        assert_eq!(made, json!({"id": "x", "lines": []}));
        assert!(check(&order(), &made).is_empty());
        assert_eq!(
            synthesize(&json!({"type": "object", "example": {"ok": true}})),
            json!({"ok": true})
        );
    }
}

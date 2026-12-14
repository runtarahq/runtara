// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Structural validation of a JSON value against the JSON Schema subset that
//! [`crate::schema_convert::dsl_schema_to_json_schema`] emits.
//!
//! This is deliberately **not** a general-purpose JSON Schema validator. It
//! checks the structural contract that downstream field mappings depend on —
//! `type`, `required`, nested `properties`, `enum`, and array `items` — and
//! ignores every other keyword.
//!
//! In particular `additionalProperties`, `minLength`/`maxLength`,
//! `minimum`/`maximum` and `pattern` are **not** enforced. The LLM providers'
//! structured-output modes don't enforce them either (they're advisory hints in
//! the schema we send), so treating them as validation failures would reject
//! responses that are otherwise conformant.

use serde_json::Value;

/// Validate `value` against the structural constraints in `schema`.
///
/// Returns every violation found, each as a human-readable message prefixed
/// with the dotted path of the offending location (`$` for the root).
pub fn validate_against_json_schema(value: &Value, schema: &Value) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    validate_value(value, schema, "", &mut errors);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn schema_allows_null(schema: &Value) -> bool {
    let Some(obj) = schema.as_object() else {
        return false;
    };
    if obj.get("nullable").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    match obj.get("type") {
        Some(Value::String(t)) if t == "null" => return true,
        Some(Value::Array(ts)) if ts.iter().any(|t| t.as_str() == Some("null")) => return true,
        _ => {}
    }
    for keyword in ["anyOf", "oneOf"] {
        if let Some(branches) = obj.get(keyword).and_then(Value::as_array)
            && branches.iter().any(schema_allows_null)
        {
            return true;
        }
    }
    if let Some(allowed) = obj.get("enum").and_then(Value::as_array)
        && allowed.contains(&Value::Null)
    {
        return true;
    }
    false
}

fn validate_value(value: &Value, schema: &Value, path: &str, errors: &mut Vec<String>) {
    let Some(schema) = schema.as_object() else {
        return;
    };

    let allows_nullable = schema.get("nullable").and_then(Value::as_bool) == Some(true);
    if value.is_null() && allows_nullable {
        return;
    }

    match schema.get("type") {
        Some(Value::String(expected)) => {
            if !type_matches(value, expected) {
                errors.push(format!(
                    "{}: expected {expected}, got {}",
                    label(path),
                    type_name(value)
                ));
                // A type mismatch makes the nested checks meaningless — one clear error
                // beats a cascade of consequential ones.
                return;
            }
        }
        Some(Value::Array(expected_list)) => {
            let expected_names: Vec<&str> =
                expected_list.iter().filter_map(Value::as_str).collect();
            if !expected_names.is_empty()
                && !expected_names
                    .iter()
                    .any(|expected| type_matches(value, expected))
            {
                errors.push(format!(
                    "{}: expected {}, got {}",
                    label(path),
                    expected_names.join(" | "),
                    type_name(value)
                ));
                return;
            }
        }
        _ => {}
    }

    if schema.get("type").is_none() {
        for keyword in ["anyOf", "oneOf"] {
            if let Some(branches) = schema.get(keyword).and_then(Value::as_array)
                && !branches.is_empty()
            {
                let matched = branches.iter().any(|branch| {
                    let mut branch_errors = Vec::new();
                    validate_value(value, branch, path, &mut branch_errors);
                    branch_errors.is_empty()
                });
                if !matched {
                    errors.push(format!(
                        "{}: {} does not match any `{keyword}` schema",
                        label(path),
                        render(value)
                    ));
                    return;
                }
            }
        }
    }

    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.iter().any(|candidate| candidate == value)
    {
        errors.push(format!(
            "{}: {} is not one of the allowed values",
            label(path),
            render(value)
        ));
    }

    match value {
        Value::Object(map) => {
            let properties = schema.get("properties").and_then(Value::as_object);
            let required: Vec<&str> = schema
                .get("required")
                .and_then(Value::as_array)
                .map(|names| names.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            for name in &required {
                match map.get(*name) {
                    None => errors.push(format!(
                        "{}: required property `{name}` is missing",
                        label(path)
                    )),
                    Some(Value::Null) => {
                        let allows_null = properties
                            .and_then(|props| props.get(*name))
                            .is_some_and(schema_allows_null);
                        if !allows_null {
                            errors.push(format!(
                                "{}: required property `{name}` is null",
                                label(path)
                            ));
                        }
                    }
                    Some(_) => {}
                }
            }

            if let Some(properties) = properties {
                for (name, property_schema) in properties {
                    let Some(child) = map.get(name) else {
                        continue;
                    };
                    // Optional properties may be omitted or explicitly null; a
                    // null on a *required* non-nullable property is already reported above.
                    if child.is_null() {
                        continue;
                    }
                    validate_value(child, property_schema, &child_path(path, name), errors);
                }
            }
        }
        Value::Array(items) => {
            if let Some(item_schema) = schema.get("items") {
                for (index, item) in items.iter().enumerate() {
                    validate_value(item, item_schema, &format!("{path}[{index}]"), errors);
                }
            }
        }
        _ => {}
    }
}

fn type_matches(value: &Value, expected: &str) -> bool {
    match expected {
        "null" => value.is_null(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        // An integral f64 (`3.0`) counts as an integer — providers routinely
        // serialize whole numbers that way.
        "integer" => {
            value.is_i64() || value.is_u64() || value.as_f64().is_some_and(|n| n.fract() == 0.0)
        }
        "number" => value.is_number(),
        // Unknown type keywords aren't enforced.
        _ => true,
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(number) => {
            if number.is_f64() {
                "number"
            } else {
                "integer"
            }
        }
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn label(path: &str) -> &str {
    if path.is_empty() { "$" } else { path }
}

fn child_path(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_string()
    } else {
        format!("{path}.{name}")
    }
}

/// Render a value for an error message, bounded so a large blob can't dominate
/// the failure text.
fn render(value: &Value) -> String {
    const MAX: usize = 60;
    let rendered = serde_json::to_string(value).unwrap_or_else(|_| "<unrenderable>".to_string());
    if rendered.chars().count() <= MAX {
        return rendered;
    }
    let mut truncated: String = rendered.chars().take(MAX).collect();
    truncated.push('\u{2026}');
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema_convert::dsl_schema_to_json_schema;
    use crate::{SchemaField, SchemaFieldType};
    use serde_json::json;
    use std::collections::HashMap;

    fn field(field_type: SchemaFieldType, required: bool) -> SchemaField {
        SchemaField {
            field_type,
            description: None,
            required,
            default: None,
            example: None,
            items: None,
            enum_values: None,
            enum_options: None,
            integration: None,
            label: None,
            placeholder: None,
            order: None,
            format: None,
            min: None,
            max: None,
            pattern: None,
            properties: None,
            visible_when: None,
            required_when: None,
            nullable: None,
        }
    }

    /// The schema a structured-output request with this DSL config sends:
    /// `sentiment` (required enum string), `confidence` (required number),
    /// `reasoning` (optional string).
    fn sentiment_schema() -> Value {
        let mut schema = HashMap::new();
        let mut sentiment = field(SchemaFieldType::String, true);
        sentiment.enum_values = Some(vec![json!("positive"), json!("negative")]);
        schema.insert("sentiment".to_string(), sentiment);
        schema.insert(
            "confidence".to_string(),
            field(SchemaFieldType::Number, true),
        );
        schema.insert(
            "reasoning".to_string(),
            field(SchemaFieldType::String, false),
        );
        dsl_schema_to_json_schema(&schema)
    }

    #[test]
    fn conforming_object_passes() {
        let value = json!({"sentiment": "positive", "confidence": 0.9, "reasoning": "clear"});
        assert!(validate_against_json_schema(&value, &sentiment_schema()).is_ok());
    }

    #[test]
    fn missing_required_property_is_reported() {
        let value = json!({"confidence": 0.9});
        let errors = validate_against_json_schema(&value, &sentiment_schema())
            .expect_err("missing required property");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("`sentiment`"), "{errors:?}");
        assert!(errors[0].contains("missing"), "{errors:?}");
    }

    #[test]
    fn required_null_property_is_reported_once() {
        let value = json!({"sentiment": null, "confidence": 0.9});
        let errors = validate_against_json_schema(&value, &sentiment_schema())
            .expect_err("null required property");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("is null"), "{errors:?}");
    }

    #[test]
    fn wrong_scalar_type_is_reported() {
        let value = json!({"sentiment": 3, "confidence": 0.9});
        let errors =
            validate_against_json_schema(&value, &sentiment_schema()).expect_err("wrong type");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0], "sentiment: expected string, got integer");
    }

    #[test]
    fn enum_violation_is_reported() {
        let value = json!({"sentiment": "ecstatic", "confidence": 0.9});
        let errors =
            validate_against_json_schema(&value, &sentiment_schema()).expect_err("bad enum");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].starts_with("sentiment:"), "{errors:?}");
        assert!(errors[0].contains("allowed values"), "{errors:?}");
    }

    #[test]
    fn optional_property_may_be_absent_or_null() {
        let schema = sentiment_schema();
        let absent = json!({"sentiment": "positive", "confidence": 0.9});
        assert!(validate_against_json_schema(&absent, &schema).is_ok());
        let null = json!({"sentiment": "positive", "confidence": 0.9, "reasoning": null});
        assert!(validate_against_json_schema(&null, &schema).is_ok());
    }

    #[test]
    fn integral_float_satisfies_integer() {
        let mut schema = HashMap::new();
        schema.insert("count".to_string(), field(SchemaFieldType::Integer, true));
        let schema = dsl_schema_to_json_schema(&schema);

        assert!(validate_against_json_schema(&json!({"count": 3.0}), &schema).is_ok());
        let errors = validate_against_json_schema(&json!({"count": 3.5}), &schema)
            .expect_err("fractional number is not an integer");
        assert_eq!(errors[0], "count: expected integer, got number");
    }

    #[test]
    fn nested_object_errors_carry_a_dotted_path() {
        let mut inner = HashMap::new();
        inner.insert("city".to_string(), field(SchemaFieldType::String, true));
        let mut address = field(SchemaFieldType::Object, true);
        address.properties = Some(inner);
        let mut schema = HashMap::new();
        schema.insert("address".to_string(), address);
        let schema = dsl_schema_to_json_schema(&schema);

        let errors = validate_against_json_schema(&json!({"address": {"city": 12}}), &schema)
            .expect_err("nested type mismatch");
        assert_eq!(errors[0], "address.city: expected string, got integer");
    }

    #[test]
    fn array_item_errors_carry_an_index() {
        let mut schema = HashMap::new();
        let mut tags = field(SchemaFieldType::Array, true);
        tags.items = Some(Box::new(field(SchemaFieldType::String, false)));
        schema.insert("tags".to_string(), tags);
        let schema = dsl_schema_to_json_schema(&schema);

        let errors = validate_against_json_schema(&json!({"tags": ["a", 2]}), &schema)
            .expect_err("bad array item");
        assert_eq!(errors[0], "tags[1]: expected string, got integer");
    }

    #[test]
    fn non_object_root_is_reported_against_the_root_path() {
        let errors = validate_against_json_schema(&json!("just a string"), &sentiment_schema())
            .expect_err("root type mismatch");
        assert_eq!(errors, vec!["$: expected object, got string"]);
    }

    #[test]
    fn undeclared_properties_are_accepted() {
        // `dsl_schema_to_json_schema` emits `additionalProperties: false`, which
        // this validator deliberately does not enforce — extra keys don't break
        // the downstream mappings this guards.
        let value = json!({"sentiment": "positive", "confidence": 0.9, "extra": true});
        assert!(validate_against_json_schema(&value, &sentiment_schema()).is_ok());
    }

    #[test]
    fn bounds_and_pattern_are_not_enforced() {
        // Same rationale: the providers treat these as advisory, so enforcing
        // them here would fail otherwise-conformant responses.
        let mut name = field(SchemaFieldType::String, true);
        name.min = Some(5.0);
        name.pattern = Some("^[A-Z]+$".to_string());
        let mut schema = HashMap::new();
        schema.insert("name".to_string(), name);
        let schema = dsl_schema_to_json_schema(&schema);

        assert!(validate_against_json_schema(&json!({"name": "ab"}), &schema).is_ok());
    }

    #[test]
    fn every_violation_is_collected() {
        let value = json!({"sentiment": "ecstatic", "reasoning": 7});
        let errors =
            validate_against_json_schema(&value, &sentiment_schema()).expect_err("three problems");
        assert_eq!(errors.len(), 3, "{errors:?}");
        assert!(
            errors.iter().any(|e| e.contains("`confidence`")),
            "{errors:?}"
        );
        assert!(
            errors
                .iter()
                .any(|e| e.starts_with("sentiment:") && e.contains("allowed values")),
            "{errors:?}"
        );
        assert!(
            errors
                .iter()
                .any(|e| e == "reasoning: expected string, got integer"),
            "{errors:?}"
        );
    }

    #[test]
    fn required_union_type_with_null_accepts_null_and_scalar_and_rejects_mismatch() {
        let schema = json!({
            "type": "object",
            "properties": {
                "score": {"type": ["number", "null"]}
            },
            "required": ["score"],
            "additionalProperties": false
        });

        assert!(validate_against_json_schema(&json!({"score": null}), &schema).is_ok());
        assert!(validate_against_json_schema(&json!({"score": 42}), &schema).is_ok());

        let errors = validate_against_json_schema(&json!({"score": "not-a-number"}), &schema)
            .expect_err("wrong type for union");
        assert_eq!(errors, vec!["score: expected number | null, got string"]);

        let missing = validate_against_json_schema(&json!({}), &schema)
            .expect_err("missing required nullable property");
        assert_eq!(missing, vec!["$: required property `score` is missing"]);
    }

    #[test]
    fn required_nullable_flag_accepts_null() {
        let schema = json!({
            "type": "object",
            "properties": {
                "note": {"type": "string", "nullable": true}
            },
            "required": ["note"]
        });

        assert!(validate_against_json_schema(&json!({"note": null}), &schema).is_ok());
        assert!(validate_against_json_schema(&json!({"note": "ok"}), &schema).is_ok());
        let errors = validate_against_json_schema(&json!({"note": 12}), &schema)
            .expect_err("wrong non-null type");
        assert_eq!(errors, vec!["note: expected string, got integer"]);
    }

    #[test]
    fn required_null_type_accepts_null_and_rejects_non_null() {
        let schema = json!({
            "type": "object",
            "properties": {
                "empty": {"type": "null"}
            },
            "required": ["empty"]
        });

        assert!(validate_against_json_schema(&json!({"empty": null}), &schema).is_ok());
        let errors = validate_against_json_schema(&json!({"empty": "nope"}), &schema)
            .expect_err("non-null value for type=null");
        assert_eq!(errors, vec!["empty: expected null, got string"]);
    }

    #[test]
    fn required_any_of_and_one_of_nullable_accept_null_and_validate_branches() {
        for keyword in ["anyOf", "oneOf"] {
            let schema = json!({
                "type": "object",
                "properties": {
                    "label": {
                        keyword: [{"type": "string"}, {"type": "null"}]
                    }
                },
                "required": ["label"]
            });

            assert!(
                validate_against_json_schema(&json!({"label": null}), &schema).is_ok(),
                "{keyword} should accept null"
            );
            assert!(
                validate_against_json_schema(&json!({"label": "urgent"}), &schema).is_ok(),
                "{keyword} should accept string"
            );
            let errors = validate_against_json_schema(&json!({"label": 123}), &schema)
                .expect_err("invalid branch value");
            assert_eq!(errors.len(), 1, "{keyword}: {errors:?}");
            assert!(errors[0].starts_with("label:"), "{errors:?}");
            assert!(errors[0].contains(keyword), "{errors:?}");
        }
    }

    #[test]
    fn required_enum_containing_null_accepts_null() {
        let schema = json!({
            "type": "object",
            "properties": {
                "grade": {"enum": ["a", "b", null]}
            },
            "required": ["grade"]
        });

        assert!(validate_against_json_schema(&json!({"grade": null}), &schema).is_ok());
        assert!(validate_against_json_schema(&json!({"grade": "a"}), &schema).is_ok());
        let errors = validate_against_json_schema(&json!({"grade": "c"}), &schema)
            .expect_err("disallowed enum value");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("allowed values"), "{errors:?}");
    }

    #[test]
    fn required_non_nullable_number_still_rejects_null() {
        let schema = json!({
            "type": "object",
            "properties": {
                "count": {"type": "number"}
            },
            "required": ["count"]
        });

        let errors = validate_against_json_schema(&json!({"count": null}), &schema)
            .expect_err("non-nullable required number must reject null");
        assert_eq!(errors, vec!["$: required property `count` is null"]);
    }

    #[test]
    fn required_property_missing_from_properties_rejects_null() {
        let schema = json!({
            "type": "object",
            "properties": {},
            "required": ["unknown"]
        });

        let errors = validate_against_json_schema(&json!({"unknown": null}), &schema)
            .expect_err("required property with no schema must reject null");
        assert_eq!(errors, vec!["$: required property `unknown` is null"]);
    }

    #[test]
    fn array_items_support_nullable_types() {
        let schema = json!({
            "type": "object",
            "properties": {
                "union_items": {
                    "type": "array",
                    "items": {"type": ["string", "null"]}
                },
                "flag_items": {
                    "type": "array",
                    "items": {"type": "string", "nullable": true}
                }
            }
        });

        assert!(
            validate_against_json_schema(
                &json!({"union_items": ["a", null], "flag_items": [null, "b"]}),
                &schema
            )
            .is_ok()
        );
        let errors = validate_against_json_schema(
            &json!({"union_items": ["a", 1], "flag_items": [2]}),
            &schema,
        )
        .expect_err("invalid array item types");
        assert_eq!(
            errors,
            vec![
                "flag_items[0]: expected string, got integer",
                "union_items[1]: expected string | null, got integer",
            ]
        );
    }

    #[test]
    fn nested_nullable_objects_any_of_mismatches_and_root_null_enum() {
        let schema = json!({
            "type": "object",
            "properties": {
                "address": {
                    "type": ["object", "null"],
                    "properties": {
                        "city": {"type": "string"},
                        "zip": {"type": "integer", "nullable": true}
                    },
                    "required": ["city", "zip"]
                },
                "choice": {
                    "oneOf": [
                        {"type": "object", "properties": {"id": {"type": "integer"}}, "required": ["id"]},
                        {"type": "string"}
                    ]
                }
            },
            "required": ["address", "choice"]
        });

        assert!(
            validate_against_json_schema(&json!({"address": null, "choice": "ok"}), &schema)
                .is_ok()
        );
        assert!(
            validate_against_json_schema(
                &json!({"address": {"city": "NYC", "zip": null}, "choice": {"id": 7}}),
                &schema
            )
            .is_ok()
        );

        let nested_errors = validate_against_json_schema(
            &json!({"address": {"city": 123}, "choice": {"id": "wrong"}}),
            &schema,
        )
        .expect_err("nested mismatches");
        assert!(
            nested_errors
                .iter()
                .any(|e| e.contains("`zip`") && e.contains("missing"))
        );
        assert!(
            nested_errors
                .iter()
                .any(|e| e == "address.city: expected string, got integer")
        );
        assert!(
            nested_errors
                .iter()
                .any(|e| e.starts_with("choice:") && e.contains("oneOf"))
        );

        let root_enum = json!({"enum": [null, "a"]});
        assert!(validate_against_json_schema(&Value::Null, &root_enum).is_ok());
        assert!(validate_against_json_schema(&json!("a"), &root_enum).is_ok());
        assert!(validate_against_json_schema(&json!("b"), &root_enum).is_err());
    }
}

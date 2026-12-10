// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::collections::HashMap;

use runtara_dsl::SchemaField;
use runtara_dsl::form::schema_fields_form_definition;
use serde_json::Value;

fn canonicalize(value: Value) -> Value {
    match value {
        Value::Object(values) => Value::Object(
            values
                .into_iter()
                .map(|(key, value)| (key, canonicalize(value)))
                .collect(),
        ),
        Value::Array(values) => Value::Array(values.into_iter().map(canonicalize).collect()),
        value => value,
    }
}

#[test]
fn representative_workflow_form_matches_the_stable_snapshot() {
    let fields: HashMap<String, SchemaField> = serde_json::from_value(serde_json::json!({
        "kind": {
            "type": "string", "label": "Kind", "required": true,
            "enum": ["person", "company"], "order": 1
        },
        "company_name": {
            "type": "string", "label": "Company name", "placeholder": "Acme",
            "min": 2, "max": 80, "pattern": "^[A-Za-z]",
            "visibleWhen": { "field": "kind", "equals": "company" }, "order": 2
        },
        "tags": {
            "type": "array", "items": { "type": "string" }, "format": "tags",
            "nullable": true, "order": 3
        }
    }))
    .unwrap();
    let normalized = schema_fields_form_definition(&fields);
    let actual =
        serde_json::to_string_pretty(&canonicalize(serde_json::to_value(normalized).unwrap()))
            .unwrap();
    let expected = include_str!("snapshots/normalized_workflow_form.json").trim();
    assert_eq!(actual, expected);
}

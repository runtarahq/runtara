// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

use serde::Serialize;
use serde_json::{Map, Value};

use crate::{AgentError, percent_encode};

/// Builds a JSON object (or `application/x-www-form-urlencoded` body) from
/// flattened capability inputs, omitting unset optional fields.
#[derive(Default, Debug, Clone)]
pub struct Body {
    fields: Map<String, Value>,
    envelope: Option<&'static str>,
    error: Option<String>,
}

impl Body {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn field<T: Serialize>(mut self, name: &str, value: &T) -> Self {
        match serde_json::to_value(value) {
            Ok(value) => {
                self.fields.insert(name.to_string(), value);
            }
            Err(e) => {
                self.error.get_or_insert_with(|| e.to_string());
            }
        }
        self
    }

    pub fn field_opt<T: Serialize>(self, name: &str, value: &Option<T>) -> Self {
        match value {
            Some(value) => self.field(name, value),
            None => self,
        }
    }

    /// Wraps the fields gathered so far under one top-level key, e.g.
    /// `{"ticket": { ... }}`.
    pub fn envelope(mut self, name: &'static str) -> Self {
        if let Some(prev) = self.envelope.take() {
            let inner = Value::Object(std::mem::take(&mut self.fields));
            let mut outer = Map::new();
            outer.insert(prev.to_string(), inner);
            self.fields = outer;
        }
        self.envelope = Some(name);
        self
    }

    /// Finalizes the body into a JSON [`Value`], returning an error if any
    /// field failed serialization.
    pub fn build(self, prefix: &str) -> Result<Value, AgentError> {
        if let Some(error) = self.error {
            return Err(AgentError::permanent(
                format!("{prefix}_INVALID_REQUEST"),
                error,
            ));
        }
        let body = Value::Object(self.fields);
        Ok(match self.envelope {
            Some(name) => {
                let mut outer = Map::new();
                outer.insert(name.to_string(), body);
                Value::Object(outer)
            }
            None => body,
        })
    }
}

/// Encodes a JSON object into `application/x-www-form-urlencoded` bytes.
///
/// Array values repeat the key once per item; nested JSON objects are
/// serialized as JSON strings.
pub fn encode_form(value: &Value, prefix: &str) -> Result<Vec<u8>, AgentError> {
    let Some(map) = value.as_object() else {
        return Err(AgentError::permanent(
            format!("{prefix}_INVALID_REQUEST"),
            "form request body must be a JSON object",
        ));
    };
    let mut pairs = Vec::new();
    for (key, val) in map {
        push_form_field(&mut pairs, key, val, prefix)?;
    }
    Ok(pairs.join("&").into_bytes())
}

fn push_form_field(
    out: &mut Vec<String>,
    key: &str,
    val: &Value,
    prefix: &str,
) -> Result<(), AgentError> {
    let encoded_key = percent_encode(key);
    match val {
        Value::Null => out.push(format!("{encoded_key}=")),
        Value::String(s) => out.push(format!("{encoded_key}={}", percent_encode(s))),
        Value::Bool(b) => out.push(format!("{encoded_key}={b}")),
        Value::Number(n) => out.push(format!("{encoded_key}={}", percent_encode(&n.to_string()))),
        Value::Array(items) => {
            for item in items {
                push_form_field(out, key, item, prefix)?;
            }
        }
        Value::Object(_) => {
            let encoded = serde_json::to_string(val).map_err(|e| {
                AgentError::permanent(format!("{prefix}_INVALID_REQUEST"), e.to_string())
            })?;
            out.push(format!("{encoded_key}={}", percent_encode(&encoded)));
        }
    }
    Ok(())
}

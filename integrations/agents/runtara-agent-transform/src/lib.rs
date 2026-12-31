//! Transform agent — JSON string parsing and serialization — as a WebAssembly
//! component.
//!
//! Capability metadata travels through `#[capability_input]` / `#[capability]` /
//! `#[capability_output]` annotations on the same Rust types and functions that
//! the wasm cdylib's `invoke` dispatcher calls into. The workspace binary
//! `runtara-agent-bundle-emit` reads these macro-emitted `&'static` statics on
//! the host architecture and writes `runtara_agent_transform.meta.json` next to
//! the `.wasm` — the JSON is a build artifact, never hand-edited.
//!
//! Capabilities (2):
//! - `from-json-string`   — parse a JSON string into a value
//! - `to-json-string`     — serialize a value to a JSON string

#![allow(clippy::result_large_err)]

pub use runtara_agent_kit::AgentError;
use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use serde::{Deserialize, Serialize};
use serde_json::Value;

// -----------------------------------------------------------------------------
// Input types
// -----------------------------------------------------------------------------

#[derive(Debug, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Parse JSON Input")]
pub struct FromJsonStringInput {
    #[field(
        display_name = "JSON String",
        description = "The JSON string to parse into a value",
        example = r#""{\"name\":\"Alice\",\"age\":30}""#
    )]
    pub value: Option<String>,
}

#[derive(Debug, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Stringify JSON Input")]
pub struct ToJsonStringInput {
    #[field(
        display_name = "Input Value",
        description = "The value to serialize to a JSON string",
        example = r#"{"name": "Alice", "age": 30}"#
    )]
    pub value: Value,
}

// -----------------------------------------------------------------------------
// Output types
// -----------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "JSON String Output")]
pub struct ToJsonStringOutput {
    #[field(display_name = "JSON", description = "The serialized JSON string")]
    pub json: String,

    #[field(
        display_name = "Length",
        description = "Length of the JSON string in characters"
    )]
    pub length: usize,
}

// -----------------------------------------------------------------------------
// Capabilities — annotated for metadata; the `__executor_*` fns the macro emits
// are what the wasm Guest impl dispatches to.
// -----------------------------------------------------------------------------

/// Parses a JSON string into a Value
#[capability(
    module = "transform",
    display_name = "From JSON String",
    summary = "Turn data written as text into structured values.",
    description = "Parse a JSON string into a structured value",
    errors(permanent("TRANSFORM_JSON_PARSE_ERROR", "Failed to parse JSON string"),)
)]
pub fn from_json_string(input: FromJsonStringInput) -> Result<Value, AgentError> {
    match input.value {
        Some(json_str) if !json_str.is_empty() => serde_json::from_str(&json_str).map_err(|e| {
            AgentError::permanent(
                "TRANSFORM_JSON_PARSE_ERROR",
                format!("Failed to parse JSON: {}", e),
            )
            .with_attr("parse_error", e.to_string())
        }),
        _ => Ok(Value::Null),
    }
}

/// Converts a Value to a JSON string
#[capability(
    module = "transform",
    display_name = "To JSON String",
    summary = "Turn a value into text that other systems can read.",
    description = "Convert a value to a JSON string",
    errors(permanent("TRANSFORM_JSON_SERIALIZE_ERROR", "Failed to serialize value to JSON"),)
)]
pub fn to_json_string(input: ToJsonStringInput) -> Result<ToJsonStringOutput, AgentError> {
    let json = serde_json::to_string(&input.value).map_err(|e| {
        AgentError::permanent(
            "TRANSFORM_JSON_SERIALIZE_ERROR",
            format!("Failed to serialize JSON: {}", e),
        )
        .with_attr("serialize_error", e.to_string())
    })?;
    let length = json.len();
    Ok(ToJsonStringOutput { json, length })
}

// -----------------------------------------------------------------------------
// AgentInfo assembler (host-only; the wasm binary doesn't need it)
// -----------------------------------------------------------------------------

/// Build the canonical `AgentInfo` for this agent by walking the macro-emitted
/// `&'static` statics. The workspace `runtara-agent-bundle-emit` binary calls
/// this on the host architecture and writes the JSON to disk; the wasm binary
/// itself never executes this code, so we cfg-gate it out to keep the
/// component small.
#[cfg(not(target_arch = "wasm32"))]
pub fn agent_info() -> runtara_dsl::agent_meta::AgentInfo {
    use runtara_dsl::agent_meta::{
        AgentInfo, CapabilityMeta, InputTypeMeta, OutputTypeMeta, capability_to_api_with_types,
    };
    use std::collections::HashMap;

    let caps: &[&'static CapabilityMeta] = &[
        &__CAPABILITY_META_FROM_JSON_STRING,
        &__CAPABILITY_META_TO_JSON_STRING,
    ];
    let input_types: HashMap<&'static str, &'static InputTypeMeta> = [
        (
            "FromJsonStringInput",
            &__INPUT_META_FromJsonStringInput as &InputTypeMeta,
        ),
        ("ToJsonStringInput", &__INPUT_META_ToJsonStringInput),
    ]
    .into_iter()
    .collect();
    let output_types: HashMap<&'static str, &'static OutputTypeMeta> = [(
        "ToJsonStringOutput",
        &__OUTPUT_META_ToJsonStringOutput as &OutputTypeMeta,
    )]
    .into_iter()
    .collect();

    let capabilities = caps
        .iter()
        .map(|cap| {
            capability_to_api_with_types(
                cap,
                input_types.get(cap.input_type).copied(),
                output_types.get(cap.output_type).copied(),
                &output_types,
            )
        })
        .collect();

    AgentInfo {
        id: "transform".into(),
        name: "Transform".into(),
        description: "Transform capabilities for parsing and serializing JSON strings".into(),
        has_side_effects: false,
        supports_connections: false,
        integration_ids: vec![],
        capabilities,
    }
}

// -----------------------------------------------------------------------------
// Wasm component plumbing
// -----------------------------------------------------------------------------

runtara_agent_macro::agent_component!(
    agent = "transform",
    capabilities = [from_json_string, to_json_string],
);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_from_json_string() {
        let input = FromJsonStringInput {
            value: Some(r#"{"name":"Alice","age":30}"#.to_string()),
        };

        let result = from_json_string(input).unwrap();
        assert_eq!(result, json!({"name": "Alice", "age": 30}));
    }

    #[test]
    fn test_to_json_string() {
        let input = ToJsonStringInput {
            value: json!({"name": "Alice", "age": 30}),
        };

        let result = to_json_string(input).unwrap();
        assert!(result.json.contains("Alice"));
        assert!(result.json.contains("30"));
        assert!(result.length > 0);
    }
}

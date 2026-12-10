// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! DSL Type Definitions - Single Source of Truth
//!
//! This crate defines the workflow DSL types used throughout the codebase:
//! - Runtime deserialization of workflow JSON
//! - Compiler type-safe access to workflow structure
//! - Auto-generation of JSON Schema via schemars (in build.rs)
//!
//! Changes to these types update the generated JSON Schema on rebuild; the
//! server serves it at `GET /api/runtime/specs/dsl`.

// Provide imports needed by schema_types.rs. Derives use the fully-qualified
// `schemars::JsonSchema` path (gated behind the `json-schema` feature), so no
// top-level `use schemars` import is needed here.
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Default per-step outbound-HTTP timeout, in milliseconds.
///
/// Single source of truth for the timeout applied to AI/agent capability
/// calls when a step (or `AiAgentConfig.turnTimeout`) does not specify one.
/// Enforced at the outbound-HTTP layer (the server proxy honors the
/// `timeout_ms` the guest sends), not by preempting a running invoke — so it
/// bounds the HTTP call, not in-guest compute. Semantics are per-attempt:
/// worst-case wall-clock is `timeout × (1 + max_retries)`.
///
/// Not feature-gated: WASM agent crates consume this with
/// `default-features = false`, so it must be visible at the crate root under
/// any feature set.
pub const DEFAULT_STEP_TIMEOUT_MS: u64 = 180_000;

/// Shared runtime, error, concurrency, and canvas primitives.
pub mod common;
pub use common::*;

// Include the schema types
include!("schema_types.rs");

/// Shared workflow and external-input payload validation.
pub mod input_validation;

/// Execution label validation.
pub mod run_label;

// Path utilities
pub mod paths;

/// The pure expression tree: the Runtara Lisp language's, under the name
/// Runtara's crates have always used. It is evaluated by compiling it.
pub mod pure_expr {
    pub use runtara_lisp::pure_expr::*;
}
/// The language's values.
pub mod pure_value {
    pub use runtara_lisp::pure_value::*;
}

/// Variable names the runtime binds itself: identity, iteration and scope
/// bookkeeping. Authored variables (declared or Split/While
/// `config.variables`) must not use them, or they would shadow the real
/// values; validation rejects them (E137) and the compiler and runtime drop
/// them. Other `_`-prefixed names, such as a legacy `_cache_key_prefix`
/// namespace, are not reserved.
pub const RUNTIME_VARIABLE_NAMES: &[&str] = &[
    "_workflow_id",
    "_instance_id",
    "_tenant_id",
    "_signal_id",
    "_index",
    "_item",
    "_loop",
    "_loop_indices",
    "_loop_path",
    "_scope_id",
    "_parent_scope_id",
    "_manifest_graph_path",
    "_input_envelope",
    "_workflow_inputs",
];

/// The runtime-owned variables a workflow may read, with what each holds.
/// The other [`RUNTIME_VARIABLE_NAMES`] are scope and durability bookkeeping
/// and carry no stable meaning for authors. A While body also binds the
/// legacy `_previousOutputs`, the same value as `loop.outputs`.
pub const PUBLIC_RUNTIME_VARIABLES: &[(&str, &str)] = &[
    ("_workflow_id", "ID of the running workflow"),
    ("_instance_id", "ID of this run"),
    ("_tenant_id", "Tenant the run belongs to"),
    (
        "_signal_id",
        "Inside a WaitForSignal onWait graph: the signal being waited for",
    ),
    (
        "_index",
        "Inside a Split or While body: the innermost iteration's index, from 0",
    ),
    (
        "_item",
        "Inside a Split body: the current item (the body's `data`); inside a While in a Split, that Split's item",
    ),
    (
        "_loop",
        "Inside a While body: `{index, outputs}` of the current iteration, as `loop.*`; inside a Split in a While, that While's",
    ),
    (
        "_loop_indices",
        "Inside any Split or While body: the index of every enclosing iteration, outermost first",
    ),
];

/// Whether `name` is a runtime-owned variable binding (see
/// [`RUNTIME_VARIABLE_NAMES`]).
pub fn is_runtime_variable_name(name: &str) -> bool {
    RUNTIME_VARIABLE_NAMES.contains(&name)
}

// Agent capability metadata types for runtime introspection
pub mod agent_meta;

// Connection types agents declare as presets of generic types
pub mod derived_connection;

// `{param}` templates filled from connection parameters
pub mod url_template;

// How a reference path splits into lookup segments.
pub mod reference_path;

// Where operation-scoped (suspending or control) Agent steps may appear.
pub mod step_context_rules;

// Type coercion utilities for agent inputs
pub mod coercion;

// DSL flat-map schema → JSON Schema conversion
pub mod schema_convert;

// Structural validation of a value against a `schema_convert` JSON Schema.
pub mod schema_validate;

// Shared deterministic evaluator for UI/report-safe condition expressions.
pub mod condition_eval;

// Canonical schema-driven form model shared by connections, workflows, and reports.
pub mod form;

// Checking and canonicalising run state against a workflow's stateSchema.
pub mod state;

// Runtara DSL 4.0: the Runtara Lisp workflow language.
pub mod lisp_steps;

// ============================================================================
// MemoryTier Methods
// ============================================================================

impl MemoryTier {
    /// Total memory allocation in bytes
    pub fn total_memory_bytes(&self) -> usize {
        match self {
            MemoryTier::S => 8 * 1024 * 1024,    // 8MB
            MemoryTier::M => 64 * 1024 * 1024,   // 64MB
            MemoryTier::L => 128 * 1024 * 1024,  // 128MB
            MemoryTier::XL => 256 * 1024 * 1024, // 256MB
        }
    }

    /// Stack size in bytes
    pub fn stack_size_bytes(&self) -> usize {
        match self {
            MemoryTier::S => 1024 * 1024,      // 1MB
            MemoryTier::M => 4 * 1024 * 1024,  // 4MB
            MemoryTier::L => 8 * 1024 * 1024,  // 8MB
            MemoryTier::XL => 8 * 1024 * 1024, // 8MB
        }
    }

    /// Get as string
    pub fn as_str(&self) -> &'static str {
        match self {
            MemoryTier::S => "S",
            MemoryTier::M => "M",
            MemoryTier::L => "L",
            MemoryTier::XL => "XL",
        }
    }

    /// Parse from string (case-insensitive)
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_uppercase().as_str() {
            "S" => Some(MemoryTier::S),
            "M" => Some(MemoryTier::M),
            "L" => Some(MemoryTier::L),
            "XL" => Some(MemoryTier::XL),
            _ => None,
        }
    }
}

impl std::fmt::Display for MemoryTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

// ============================================================================
// SchemaFieldType Helper Methods
// ============================================================================

impl SchemaFieldType {
    /// Get as string representation
    pub fn as_str(&self) -> &'static str {
        match self {
            SchemaFieldType::String => "string",
            SchemaFieldType::Integer => "integer",
            SchemaFieldType::Number => "number",
            SchemaFieldType::Boolean => "boolean",
            SchemaFieldType::Array => "array",
            SchemaFieldType::Object => "object",
            SchemaFieldType::File => "file",
            SchemaFieldType::Connection => "connection",
        }
    }
}

impl std::fmt::Display for SchemaFieldType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

impl From<&SchemaFieldType> for String {
    fn from(t: &SchemaFieldType) -> Self {
        t.as_str().to_string()
    }
}

// ============================================================================
// MappingValue Helper Methods
// ============================================================================

impl MappingValue {
    /// Check if this is a reference (dynamic data lookup)
    pub fn is_reference(&self) -> bool {
        matches!(self, MappingValue::Reference(_))
    }

    /// Check if this is an immediate (static/literal) value
    pub fn is_immediate(&self) -> bool {
        matches!(self, MappingValue::Immediate(_))
    }

    /// Check if this is a composite (structured object/array with nested MappingValues)
    pub fn is_composite(&self) -> bool {
        matches!(self, MappingValue::Composite(_))
    }

    /// Check if this is a template (minijinja string interpolation)
    pub fn is_template(&self) -> bool {
        matches!(self, MappingValue::Template(_))
    }

    /// Get the string value if this is a reference
    pub fn as_reference_str(&self) -> Option<&str> {
        match self {
            MappingValue::Reference(r) => Some(&r.value),
            _ => None,
        }
    }

    /// Get the value if this is an immediate
    pub fn as_immediate_value(&self) -> Option<&serde_json::Value> {
        match self {
            MappingValue::Immediate(i) => Some(&i.value),
            _ => None,
        }
    }

    /// Get the inner composite value if this is a composite
    pub fn as_composite(&self) -> Option<&CompositeInner> {
        match self {
            MappingValue::Composite(c) => Some(&c.value),
            _ => None,
        }
    }

    /// Get the template string if this is a template
    pub fn as_template_str(&self) -> Option<&str> {
        match self {
            MappingValue::Template(t) => Some(&t.value),
            _ => None,
        }
    }

    /// Recursively collect all reference paths used in this MappingValue
    pub fn collect_references(&self) -> Vec<&str> {
        match self {
            MappingValue::Reference(r) => vec![r.value.as_str()],
            MappingValue::Immediate(_) => vec![],
            MappingValue::Composite(c) => c.value.collect_references(),
            // Template references can't be statically extracted without parsing;
            // validation handles this separately via regex extraction
            MappingValue::Template(_) => vec![],
        }
    }

    /// Returns true if this value or any nested value contains references
    pub fn has_references(&self) -> bool {
        match self {
            MappingValue::Reference(_) => true,
            MappingValue::Immediate(_) => false,
            MappingValue::Composite(c) => c.value.has_references(),
            // Templates may contain references via {{ steps.*.outputs.* }} etc.
            MappingValue::Template(_) => true,
        }
    }
}

// ============================================================================
// CompositeInner Helper Methods
// ============================================================================

impl CompositeInner {
    /// Check if this is an object composite
    pub fn is_object(&self) -> bool {
        matches!(self, CompositeInner::Object(_))
    }

    /// Check if this is an array composite
    pub fn is_array(&self) -> bool {
        matches!(self, CompositeInner::Array(_))
    }

    /// Get the fields if this is an object composite
    pub fn as_object(&self) -> Option<&HashMap<String, MappingValue>> {
        match self {
            CompositeInner::Object(map) => Some(map),
            _ => None,
        }
    }

    /// Get the elements if this is an array composite
    pub fn as_array(&self) -> Option<&Vec<MappingValue>> {
        match self {
            CompositeInner::Array(arr) => Some(arr),
            _ => None,
        }
    }

    /// Recursively collect all reference paths in this composite
    pub fn collect_references(&self) -> Vec<&str> {
        match self {
            CompositeInner::Object(map) => {
                map.values().flat_map(|v| v.collect_references()).collect()
            }
            CompositeInner::Array(arr) => arr.iter().flat_map(|v| v.collect_references()).collect(),
        }
    }

    /// Returns true if any nested value contains references
    pub fn has_references(&self) -> bool {
        match self {
            CompositeInner::Object(map) => map.values().any(|v| v.has_references()),
            CompositeInner::Array(arr) => arr.iter().any(|v| v.has_references()),
        }
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // ========================================================================
    // New Type Tests (v3.0.0)
    // ========================================================================

    #[test]
    fn test_value_type_serialization() {
        // Test new type names serialize correctly
        assert_eq!(
            serde_json::to_string(&ValueType::Integer).unwrap(),
            "\"integer\""
        );
        assert_eq!(
            serde_json::to_string(&ValueType::Number).unwrap(),
            "\"number\""
        );
        assert_eq!(
            serde_json::to_string(&ValueType::Boolean).unwrap(),
            "\"boolean\""
        );
        assert_eq!(
            serde_json::to_string(&ValueType::String).unwrap(),
            "\"string\""
        );
        assert_eq!(serde_json::to_string(&ValueType::Json).unwrap(), "\"json\"");
        assert_eq!(serde_json::to_string(&ValueType::File).unwrap(), "\"file\"");
    }

    #[test]
    fn test_value_type_deserialization() {
        // Test new type names deserialize correctly
        assert_eq!(
            serde_json::from_str::<ValueType>("\"integer\"").unwrap(),
            ValueType::Integer
        );
        assert_eq!(
            serde_json::from_str::<ValueType>("\"number\"").unwrap(),
            ValueType::Number
        );
        assert_eq!(
            serde_json::from_str::<ValueType>("\"boolean\"").unwrap(),
            ValueType::Boolean
        );
    }

    #[test]
    fn test_schema_field_type_serialization() {
        assert_eq!(
            serde_json::to_string(&SchemaFieldType::String).unwrap(),
            "\"string\""
        );
        assert_eq!(
            serde_json::to_string(&SchemaFieldType::Integer).unwrap(),
            "\"integer\""
        );
        assert_eq!(
            serde_json::to_string(&SchemaFieldType::Number).unwrap(),
            "\"number\""
        );
        assert_eq!(
            serde_json::to_string(&SchemaFieldType::Boolean).unwrap(),
            "\"boolean\""
        );
        assert_eq!(
            serde_json::to_string(&SchemaFieldType::Array).unwrap(),
            "\"array\""
        );
        assert_eq!(
            serde_json::to_string(&SchemaFieldType::Object).unwrap(),
            "\"object\""
        );
    }

    #[test]
    fn test_schema_field_type_as_str() {
        assert_eq!(SchemaFieldType::String.as_str(), "string");
        assert_eq!(SchemaFieldType::Integer.as_str(), "integer");
        assert_eq!(SchemaFieldType::Number.as_str(), "number");
        assert_eq!(SchemaFieldType::Boolean.as_str(), "boolean");
        assert_eq!(SchemaFieldType::Array.as_str(), "array");
        assert_eq!(SchemaFieldType::Object.as_str(), "object");
    }

    #[test]
    fn test_schema_field_type_display() {
        assert_eq!(format!("{}", SchemaFieldType::String), "string");
        assert_eq!(format!("{}", SchemaFieldType::Integer), "integer");
    }

    #[test]
    fn memory_tier_reads_lowercase_and_writes_uppercase() {
        let tier: MemoryTier = serde_json::from_value(serde_json::json!("xl")).unwrap();
        assert_eq!(tier, MemoryTier::XL);
        assert_eq!(serde_json::to_value(tier).unwrap(), serde_json::json!("XL"));
        let tier: MemoryTier = serde_json::from_value(serde_json::json!("M")).unwrap();
        assert_eq!(tier, MemoryTier::M);
    }

    #[test]
    fn public_runtime_variables_are_reserved() {
        for (name, _) in PUBLIC_RUNTIME_VARIABLES {
            assert!(is_runtime_variable_name(name), "{name} is not reserved");
        }
    }

    #[test]
    fn test_dsl_version() {
        assert_eq!(DSL_VERSION, "3.9.0");
    }

    // ========================================================================
    // Parsing Functions Tests
    // ========================================================================

    // ========================================================================
    // durable field: scenario, graph, and step levels
    // ========================================================================

    // ========================================================================
    // MemoryTier Tests
    // ========================================================================

    #[test]
    fn test_memory_tier_total_memory_bytes() {
        assert_eq!(MemoryTier::S.total_memory_bytes(), 8 * 1024 * 1024);
        assert_eq!(MemoryTier::M.total_memory_bytes(), 64 * 1024 * 1024);
        assert_eq!(MemoryTier::L.total_memory_bytes(), 128 * 1024 * 1024);
        assert_eq!(MemoryTier::XL.total_memory_bytes(), 256 * 1024 * 1024);
    }

    #[test]
    fn test_memory_tier_stack_size_bytes() {
        assert_eq!(MemoryTier::S.stack_size_bytes(), 1024 * 1024);
        assert_eq!(MemoryTier::M.stack_size_bytes(), 4 * 1024 * 1024);
        assert_eq!(MemoryTier::L.stack_size_bytes(), 8 * 1024 * 1024);
        assert_eq!(MemoryTier::XL.stack_size_bytes(), 8 * 1024 * 1024);
    }

    #[test]
    fn test_memory_tier_as_str() {
        assert_eq!(MemoryTier::S.as_str(), "S");
        assert_eq!(MemoryTier::M.as_str(), "M");
        assert_eq!(MemoryTier::L.as_str(), "L");
        assert_eq!(MemoryTier::XL.as_str(), "XL");
    }

    #[test]
    fn test_memory_tier_from_str() {
        assert_eq!(MemoryTier::parse("S"), Some(MemoryTier::S));
        assert_eq!(MemoryTier::parse("M"), Some(MemoryTier::M));
        assert_eq!(MemoryTier::parse("L"), Some(MemoryTier::L));
        assert_eq!(MemoryTier::parse("XL"), Some(MemoryTier::XL));
    }

    #[test]
    fn test_memory_tier_from_str_case_insensitive() {
        assert_eq!(MemoryTier::parse("s"), Some(MemoryTier::S));
        assert_eq!(MemoryTier::parse("m"), Some(MemoryTier::M));
        assert_eq!(MemoryTier::parse("l"), Some(MemoryTier::L));
        assert_eq!(MemoryTier::parse("xl"), Some(MemoryTier::XL));
        assert_eq!(MemoryTier::parse("Xl"), Some(MemoryTier::XL));
        assert_eq!(MemoryTier::parse("xL"), Some(MemoryTier::XL));
    }

    #[test]
    fn test_memory_tier_from_str_invalid() {
        assert_eq!(MemoryTier::parse("XXL"), None);
        assert_eq!(MemoryTier::parse(""), None);
        assert_eq!(MemoryTier::parse("invalid"), None);
        assert_eq!(MemoryTier::parse("SM"), None);
    }

    #[test]
    fn test_memory_tier_display() {
        assert_eq!(format!("{}", MemoryTier::S), "S");
        assert_eq!(format!("{}", MemoryTier::M), "M");
        assert_eq!(format!("{}", MemoryTier::L), "L");
        assert_eq!(format!("{}", MemoryTier::XL), "XL");
    }

    #[test]
    fn test_memory_tier_serialization() {
        assert_eq!(serde_json::to_string(&MemoryTier::S).unwrap(), "\"S\"");
        assert_eq!(serde_json::to_string(&MemoryTier::XL).unwrap(), "\"XL\"");
    }

    #[test]
    fn test_memory_tier_deserialization() {
        assert_eq!(
            serde_json::from_str::<MemoryTier>("\"S\"").unwrap(),
            MemoryTier::S
        );
        assert_eq!(
            serde_json::from_str::<MemoryTier>("\"XL\"").unwrap(),
            MemoryTier::XL
        );
    }

    // ========================================================================
    // MappingValue Helper Methods Tests
    // ========================================================================

    #[test]
    fn test_mapping_value_is_reference() {
        let ref_val = MappingValue::Reference(ReferenceValue {
            value: "data.field".to_string(),
            type_hint: None,
            default: None,
        });
        let imm_val = MappingValue::Immediate(ImmediateValue {
            value: serde_json::json!("static"),
        });

        assert!(ref_val.is_reference());
        assert!(!ref_val.is_immediate());
        assert!(!imm_val.is_reference());
        assert!(imm_val.is_immediate());
    }

    #[test]
    fn test_mapping_value_as_reference_str() {
        let ref_val = MappingValue::Reference(ReferenceValue {
            value: "steps.agent1.outputs.data".to_string(),
            type_hint: None,
            default: None,
        });
        let imm_val = MappingValue::Immediate(ImmediateValue {
            value: serde_json::json!("static"),
        });

        assert_eq!(
            ref_val.as_reference_str(),
            Some("steps.agent1.outputs.data")
        );
        assert_eq!(imm_val.as_reference_str(), None);
    }

    #[test]
    fn test_mapping_value_as_immediate_value() {
        let ref_val = MappingValue::Reference(ReferenceValue {
            value: "data.field".to_string(),
            type_hint: None,
            default: None,
        });
        let imm_val = MappingValue::Immediate(ImmediateValue {
            value: serde_json::json!({"key": "value"}),
        });

        assert!(ref_val.as_immediate_value().is_none());
        assert_eq!(
            imm_val.as_immediate_value(),
            Some(&serde_json::json!({"key": "value"}))
        );
    }

    #[test]
    fn test_mapping_value_reference_with_type_hint() {
        let ref_val = MappingValue::Reference(ReferenceValue {
            value: "data.count".to_string(),
            type_hint: Some(ValueType::Integer),
            default: None,
        });

        assert!(ref_val.is_reference());
        if let MappingValue::Reference(r) = ref_val {
            assert_eq!(r.type_hint, Some(ValueType::Integer));
        }
    }

    #[test]
    fn test_mapping_value_reference_with_default() {
        let ref_val = MappingValue::Reference(ReferenceValue {
            value: "data.optional".to_string(),
            type_hint: None,
            default: Some(serde_json::json!("default_value")),
        });

        if let MappingValue::Reference(r) = ref_val {
            assert_eq!(r.default, Some(serde_json::json!("default_value")));
        }
    }

    // ========================================================================
    // SchemaFieldType Tests
    // ========================================================================

    #[test]
    fn test_schema_field_type_from_string() {
        let s: String = (&SchemaFieldType::String).into();
        assert_eq!(s, "string");

        let i: String = (&SchemaFieldType::Integer).into();
        assert_eq!(i, "integer");

        let o: String = (&SchemaFieldType::Object).into();
        assert_eq!(o, "object");
    }

    // ========================================================================
    // StepTypeInfo Tests
    // ========================================================================

    // ========================================================================
    // ReferenceValue and ImmediateValue Tests
    // ========================================================================

    #[test]
    fn test_reference_value_serialization() {
        let ref_val = ReferenceValue {
            value: "steps.agent.outputs.result".to_string(),
            type_hint: Some(ValueType::String),
            default: Some(serde_json::json!("fallback")),
        };

        let json = serde_json::to_value(&ref_val).unwrap();
        // ReferenceValue uses "value" field (not "$ref")
        assert_eq!(json.get("value").unwrap(), "steps.agent.outputs.result");
        // type_hint is serialized as "type" (not "typeHint")
        assert_eq!(json.get("type").unwrap(), "string");
        assert_eq!(json.get("default").unwrap(), "fallback");
    }

    #[test]
    fn test_immediate_value_serialization() {
        let imm_val = ImmediateValue {
            value: serde_json::json!({
                "nested": {
                    "array": [1, 2, 3]
                }
            }),
        };

        let json = serde_json::to_value(&imm_val).unwrap();
        // ImmediateValue wraps in "value" field
        let value = json.get("value").expect("Should have value field");
        assert!(value.get("nested").is_some());
    }

    #[test]
    fn test_mapping_value_round_trip() {
        // Reference
        let original = MappingValue::Reference(ReferenceValue {
            value: "data.path".to_string(),
            type_hint: None,
            default: None,
        });
        let json = serde_json::to_string(&original).unwrap();
        let parsed: MappingValue = serde_json::from_str(&json).unwrap();
        assert!(parsed.is_reference());
        assert_eq!(parsed.as_reference_str(), Some("data.path"));

        // Immediate
        let original_imm = MappingValue::Immediate(ImmediateValue {
            value: serde_json::json!(42),
        });
        let json_imm = serde_json::to_string(&original_imm).unwrap();
        let parsed_imm: MappingValue = serde_json::from_str(&json_imm).unwrap();
        assert!(parsed_imm.is_immediate());
        assert_eq!(
            parsed_imm.as_immediate_value(),
            Some(&serde_json::json!(42))
        );
    }

    // ========================================================================
    // CompositeValue Tests
    // ========================================================================

    #[test]
    fn test_composite_value_object_serialization() {
        let mut fields = HashMap::new();
        fields.insert(
            "name".to_string(),
            MappingValue::Reference(ReferenceValue {
                value: "data.user.name".to_string(),
                type_hint: None,
                default: None,
            }),
        );
        fields.insert(
            "count".to_string(),
            MappingValue::Immediate(ImmediateValue {
                value: serde_json::json!(42),
            }),
        );

        let composite = MappingValue::Composite(CompositeValue {
            value: CompositeInner::Object(fields),
        });
        let json = serde_json::to_value(&composite).unwrap();

        assert_eq!(json.get("valueType").unwrap(), "composite");
        let value = json.get("value").unwrap();
        assert!(value.is_object());
        assert!(value.get("name").is_some());
        assert!(value.get("count").is_some());
    }

    #[test]
    fn test_composite_value_array_serialization() {
        let elements = vec![
            MappingValue::Reference(ReferenceValue {
                value: "data.first".to_string(),
                type_hint: None,
                default: None,
            }),
            MappingValue::Immediate(ImmediateValue {
                value: serde_json::json!("static"),
            }),
        ];

        let composite = MappingValue::Composite(CompositeValue {
            value: CompositeInner::Array(elements),
        });
        let json = serde_json::to_value(&composite).unwrap();

        assert_eq!(json.get("valueType").unwrap(), "composite");
        let value = json.get("value").unwrap();
        assert!(value.is_array());
        assert_eq!(value.as_array().unwrap().len(), 2);
    }

    #[test]
    fn test_composite_value_object_deserialization() {
        let json = r#"{
            "valueType": "composite",
            "value": {
                "userId": {"valueType": "reference", "value": "data.user.id"},
                "timestamp": {"valueType": "immediate", "value": 1234567890}
            }
        }"#;

        let parsed: MappingValue = serde_json::from_str(json).unwrap();
        assert!(parsed.is_composite());

        let inner = parsed.as_composite().unwrap();
        assert!(inner.is_object());

        let fields = inner.as_object().unwrap();
        assert_eq!(fields.len(), 2);
        assert!(fields.get("userId").unwrap().is_reference());
        assert!(fields.get("timestamp").unwrap().is_immediate());
    }

    #[test]
    fn test_composite_value_array_deserialization() {
        let json = r#"{
            "valueType": "composite",
            "value": [
                {"valueType": "reference", "value": "data.items[0]"},
                {"valueType": "immediate", "value": "fallback"}
            ]
        }"#;

        let parsed: MappingValue = serde_json::from_str(json).unwrap();
        assert!(parsed.is_composite());

        let inner = parsed.as_composite().unwrap();
        assert!(inner.is_array());

        let elements = inner.as_array().unwrap();
        assert_eq!(elements.len(), 2);
        assert!(elements[0].is_reference());
        assert!(elements[1].is_immediate());
    }

    #[test]
    fn test_nested_composite_value() {
        let json = r#"{
            "valueType": "composite",
            "value": {
                "outer": {
                    "valueType": "composite",
                    "value": {
                        "inner": {"valueType": "immediate", "value": "nested"}
                    }
                }
            }
        }"#;

        let parsed: MappingValue = serde_json::from_str(json).unwrap();
        assert!(parsed.is_composite());

        let outer = parsed.as_composite().unwrap().as_object().unwrap();
        let outer_val = outer.get("outer").unwrap();
        assert!(outer_val.is_composite());

        let inner = outer_val.as_composite().unwrap().as_object().unwrap();
        assert!(inner.get("inner").unwrap().is_immediate());
    }

    #[test]
    fn test_empty_composite_object() {
        let composite = MappingValue::Composite(CompositeValue {
            value: CompositeInner::Object(HashMap::new()),
        });
        let json = serde_json::to_value(&composite).unwrap();
        assert_eq!(json.get("valueType").unwrap(), "composite");
        assert!(json.get("value").unwrap().as_object().unwrap().is_empty());
    }

    #[test]
    fn test_empty_composite_array() {
        let composite = MappingValue::Composite(CompositeValue {
            value: CompositeInner::Array(vec![]),
        });
        let json = serde_json::to_value(&composite).unwrap();
        assert_eq!(json.get("valueType").unwrap(), "composite");
        assert!(json.get("value").unwrap().as_array().unwrap().is_empty());
    }

    #[test]
    fn test_mapping_value_collect_references() {
        // Simple reference
        let ref_val = MappingValue::Reference(ReferenceValue {
            value: "data.path".to_string(),
            type_hint: None,
            default: None,
        });
        assert_eq!(ref_val.collect_references(), vec!["data.path"]);

        // Immediate has no references
        let imm_val = MappingValue::Immediate(ImmediateValue {
            value: serde_json::json!("test"),
        });
        assert!(imm_val.collect_references().is_empty());

        // Nested composite
        let mut inner = HashMap::new();
        inner.insert(
            "nested".to_string(),
            MappingValue::Reference(ReferenceValue {
                value: "data.nested".to_string(),
                type_hint: None,
                default: None,
            }),
        );

        let mut outer = HashMap::new();
        outer.insert(
            "top".to_string(),
            MappingValue::Reference(ReferenceValue {
                value: "data.top".to_string(),
                type_hint: None,
                default: None,
            }),
        );
        outer.insert(
            "inner".to_string(),
            MappingValue::Composite(CompositeValue {
                value: CompositeInner::Object(inner),
            }),
        );

        let composite = MappingValue::Composite(CompositeValue {
            value: CompositeInner::Object(outer),
        });
        let refs = composite.collect_references();

        assert_eq!(refs.len(), 2);
        assert!(refs.contains(&"data.top"));
        assert!(refs.contains(&"data.nested"));
    }

    #[test]
    fn test_mapping_value_has_references() {
        let ref_val = MappingValue::Reference(ReferenceValue {
            value: "data.path".to_string(),
            type_hint: None,
            default: None,
        });
        assert!(ref_val.has_references());

        let imm_val = MappingValue::Immediate(ImmediateValue {
            value: serde_json::json!("test"),
        });
        assert!(!imm_val.has_references());

        // Composite with only immediates
        let mut fields = HashMap::new();
        fields.insert(
            "a".to_string(),
            MappingValue::Immediate(ImmediateValue {
                value: serde_json::json!(1),
            }),
        );
        let comp_no_refs = MappingValue::Composite(CompositeValue {
            value: CompositeInner::Object(fields),
        });
        assert!(!comp_no_refs.has_references());

        // Composite with references
        let mut fields_with_refs = HashMap::new();
        fields_with_refs.insert(
            "a".to_string(),
            MappingValue::Reference(ReferenceValue {
                value: "data.a".to_string(),
                type_hint: None,
                default: None,
            }),
        );
        let comp_with_refs = MappingValue::Composite(CompositeValue {
            value: CompositeInner::Object(fields_with_refs),
        });
        assert!(comp_with_refs.has_references());
    }

    #[test]
    fn test_mapping_value_is_composite() {
        let ref_val = MappingValue::Reference(ReferenceValue {
            value: "data.field".to_string(),
            type_hint: None,
            default: None,
        });
        let imm_val = MappingValue::Immediate(ImmediateValue {
            value: serde_json::json!("static"),
        });
        let comp_val = MappingValue::Composite(CompositeValue {
            value: CompositeInner::Object(HashMap::new()),
        });

        assert!(!ref_val.is_composite());
        assert!(!imm_val.is_composite());
        assert!(comp_val.is_composite());
    }

    #[test]
    fn test_composite_value_round_trip() {
        // Object composite
        let mut fields = HashMap::new();
        fields.insert(
            "key".to_string(),
            MappingValue::Reference(ReferenceValue {
                value: "data.key".to_string(),
                type_hint: None,
                default: None,
            }),
        );
        let original = MappingValue::Composite(CompositeValue {
            value: CompositeInner::Object(fields),
        });
        let json = serde_json::to_string(&original).unwrap();
        let parsed: MappingValue = serde_json::from_str(&json).unwrap();
        assert!(parsed.is_composite());
        assert!(parsed.as_composite().unwrap().is_object());

        // Array composite
        let elements = vec![MappingValue::Immediate(ImmediateValue {
            value: serde_json::json!("test"),
        })];
        let original_arr = MappingValue::Composite(CompositeValue {
            value: CompositeInner::Array(elements),
        });
        let json_arr = serde_json::to_string(&original_arr).unwrap();
        let parsed_arr: MappingValue = serde_json::from_str(&json_arr).unwrap();
        assert!(parsed_arr.is_composite());
        assert!(parsed_arr.as_composite().unwrap().is_array());
    }

    // ========================================================================
    // TemplateValue Tests
    // ========================================================================

    #[test]
    fn test_template_value_serde_roundtrip() {
        let original = MappingValue::Template(TemplateValue {
            value: "Hello {{ data.name }}".to_string(),
        });
        let json = serde_json::to_string(&original).unwrap();
        assert!(json.contains(r#""valueType":"template"#));
        assert!(json.contains(r#""value":"Hello {{ data.name }}"#));

        let parsed: MappingValue = serde_json::from_str(&json).unwrap();
        assert!(parsed.is_template());
        assert_eq!(parsed.as_template_str().unwrap(), "Hello {{ data.name }}");
    }

    #[test]
    fn test_template_value_from_json() {
        let json = r#"{"valueType": "template", "value": "Hello {{ data.user.name }}"}"#;
        let parsed: MappingValue = serde_json::from_str(json).unwrap();
        assert!(parsed.is_template());
        assert_eq!(
            parsed.as_template_str().unwrap(),
            "Hello {{ data.user.name }}"
        );
    }

    #[test]
    fn test_template_value_helper_methods() {
        let tmpl = MappingValue::Template(TemplateValue {
            value: "{{ data.x }}".to_string(),
        });
        assert!(tmpl.is_template());
        assert!(!tmpl.is_reference());
        assert!(!tmpl.is_immediate());
        assert!(!tmpl.is_composite());
        assert_eq!(tmpl.as_template_str(), Some("{{ data.x }}"));
        assert_eq!(tmpl.as_reference_str(), None);
        assert_eq!(tmpl.as_immediate_value(), None);
        assert!(tmpl.as_composite().is_none());
    }

    #[test]
    fn test_template_has_references_returns_true() {
        let tmpl = MappingValue::Template(TemplateValue {
            value: "{{ steps.x.outputs.y }}".to_string(),
        });
        assert!(tmpl.has_references());
    }

    #[test]
    fn test_template_collect_references_returns_empty() {
        // Templates can't statically extract references; validation handles this
        let tmpl = MappingValue::Template(TemplateValue {
            value: "{{ steps.x.outputs.y }}".to_string(),
        });
        assert!(tmpl.collect_references().is_empty());
    }

    // ========================================================================
    // LogLevel and LogStep Tests
    // ========================================================================

    // ========================================================================
    // WhileStep Tests
    // ========================================================================

    // ========================================================================
    // Terminal Error Introspection Tests
    // ========================================================================

    #[test]
    fn test_terminal_error_info_serialization() {
        let info = TerminalErrorInfo {
            step_id: "error1".to_string(),
            step_name: Some("My Error".to_string()),
            code: "MY_ERROR".to_string(),
            message: "Something went wrong".to_string(),
            category: "permanent".to_string(),
            severity: "error".to_string(),
            from_subgraph: false,
        };

        let json = serde_json::to_value(&info).unwrap();
        assert_eq!(json.get("stepId").unwrap(), "error1");
        assert_eq!(json.get("stepName").unwrap(), "My Error");
        assert_eq!(json.get("code").unwrap(), "MY_ERROR");
        assert_eq!(json.get("category").unwrap(), "permanent");
        assert_eq!(json.get("severity").unwrap(), "error");
        // from_subgraph is false, should be skipped
        assert!(json.get("fromSubgraph").is_none());

        // Test with from_subgraph = true
        let info_subgraph = TerminalErrorInfo {
            step_id: "error2".to_string(),
            step_name: None,
            code: "NESTED_ERROR".to_string(),
            message: "Nested".to_string(),
            category: "transient".to_string(),
            severity: "warning".to_string(),
            from_subgraph: true,
        };

        let json2 = serde_json::to_value(&info_subgraph).unwrap();
        assert_eq!(json2.get("fromSubgraph").unwrap(), true);
        // stepName is None, should be skipped
        assert!(json2.get("stepName").is_none());
    }

    // ========================================================================
    // Schema strictness tests — every step struct now has
    // `#[serde(deny_unknown_fields)]` so typos like `outputMapping` (which
    // doesn't exist) error at parse time instead of being silently dropped.
    // ========================================================================

    /// Reference-value typos too.
    #[test]
    fn test_reference_value_rejects_unknown_field() {
        let json = r#"{ "valueType": "reference", "value": "data.x", "default_": null }"#;
        let err = serde_json::from_str::<MappingValue>(json).expect_err("trailing underscore typo");
        assert!(err.to_string().contains("default_"));
    }
}

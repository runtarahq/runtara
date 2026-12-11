// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
// DSL Type Definitions - Single Source of Truth
//
// These types define the workflow DSL structure and are used by:
// 1. Runtime - for deserializing workflow JSON
// 2. Compiler - for type-safe access to workflow structure
// 3. build.rs - for auto-generating JSON Schema via schemars
//
// IMPORTANT: Changes to these types automatically update the JSON Schema.
// The schema is generated at build time and served at `GET /api/runtime/specs/dsl`.
//
// NOTE: This file is included by build.rs via include!() macro, so it cannot
// have `use` statements or `//!` doc comments. Imports are provided by the
// including module.
//
// Spelling conventions (DSL 3.6):
// - Field names and output keys are camelCase, and a millisecond field ends
//   in `Ms` (`timeoutMs`, `retryDelayMs`, `durationMs`).
// - Enum values are lowercase, camelCase when they are more than one word
//   (`valueType`, type hints, schema field types, `slidingWindow`).
// - Operators (condition `op`, Switch `matchType`) are SCREAMING_SNAKE_CASE,
//   as in SQL; `stepType` is PascalCase, as type names are.
// Deprecated spellings still read and warn (W093): `timeout`, `retryDelay`,
// `turnTimeout`, the `json` hint and GroupBy's `total_groups`. `memoryTier`
// (S, M, L, XL) also reads lowercase. DSL 4.0 removes the deprecated ones.

/// DSL version - bump when making breaking changes
pub const DSL_VERSION: &str = "3.9.0";

/// Memory allocation tier for workflow execution
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub enum MemoryTier {
    // Written uppercase; lowercase input is accepted too.
    #[serde(alias = "s")]
    S,
    #[serde(alias = "m")]
    M,
    #[serde(alias = "l")]
    L,
    #[default]
    #[serde(alias = "xl")]
    XL,
}


/// Behavior when `WaitForSignalStep.timeoutMs` elapses without a response.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ActionTimeoutBehavior {
    #[default]
    Fail,
    Remind,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "valueType", rename_all = "lowercase")]
pub enum MappingValue {
    /// Reference to data at a path (e.g., "data.user.name", "variables.count")
    Reference(ReferenceValue),

    /// Immediate/literal value (string, number, boolean, object, array)
    Immediate(ImmediateValue),


}

/// A reference to data at a specific path.
///
/// Paths use dot notation: "data.user.name", "steps.step1.outputs.items", "variables.counter"
///
/// Available root contexts:
/// - `data` - Current iteration data (in Split) or workflow input data
/// - `variables` - Workflow variables (user-defined + built-in)
/// - `steps.<stepId>.outputs` - Outputs from a previous step
/// - `workflow.inputs` - Original workflow inputs
///
/// Built-in variables (available in all steps, including subgraphs):
/// - `variables._workflow_id` - The workflow's id (the same for every execution)
/// - `variables._instance_id` - Execution instance UUID (unique per execution)
/// - `variables._tenant_id` - Tenant identifier
///
/// Example: `{ "valueType": "reference", "value": "data.user.name" }`
/// With type hint: `{ "valueType": "reference", "value": "steps.http.outputs.body.count", "type": "integer" }`
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReferenceValue {
    /// Path to the data using dot notation (e.g., "data.user.name")
    pub value: String,

    /// Expected type hint for the referenced value.
    /// Used when the source type is unknown (e.g., HTTP response body).
    /// If omitted, the value is passed through as-is (typically as JSON).
    ///
    /// The hint must be a known [`ValueType`] — an unrecognized name is rejected
    /// when the workflow is parsed. At runtime an `integer`/`number` hint coerces
    /// the resolved value; a `null` passes through, but a present value that
    /// cannot be parsed as the requested type fails the step rather than
    /// silently becoming `0`. Declare a `default` to supply an explicit fallback
    /// for such values.
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub type_hint: Option<ValueType>,

    /// Default value to use when the reference path is null/absent, when its
    /// shape does not match, or when a `type` hint cannot coerce the resolved
    /// value. This allows graceful handling of optional or malformed fields
    /// while providing an explicit fallback. The default is itself coerced
    /// through the `type` hint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<serde_json::Value>,
}

/// An immediate (literal) value.
///
/// For non-string types (number, boolean, object, array), the type is unambiguous.
/// For strings, this is always treated as a literal string, never as a reference.
///
/// Example: `{ "valueType": "immediate", "value": "Hello World" }`
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImmediateValue {
    /// The literal value (string, number, boolean, object, or array).
    ///
    /// In an Agent or AiAgent `inputMapping`, `{valueType: "reference", ...}`
    /// envelopes nested inside the value are resolved before the call: that
    /// is how a condition held in an immediate (an Object Model query) reads
    /// workflow data. Every other mapping passes the value on literally
    /// (W090 flags a nested reference there).
    pub value: serde_json::Value,
}

/// Type hints for reference values.
/// Used to interpret data from unknown sources (e.g., HTTP responses).
///
/// Note: Type names are aligned with VariableType for consistency:
/// - `integer` for whole numbers
/// - `number` for floating point
/// - `boolean` for true/false
/// - `json` for pass-through JSON (distinct from `object`/`array` in VariableType)
///
/// Coercion policy: `string`/`boolean` are total (any value has a
/// representation), and `json`/`file` pass through untouched. `integer`/`number`
/// are partial — `null` stays `null`, but a present value that cannot be parsed
/// as the requested type fails the step rather than silently coercing to `0`.
/// The reference's `default` (see [`ReferenceValue`]) supplies an explicit
/// fallback for such values.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "ValueType"))]
#[serde(rename_all = "lowercase")]
pub enum ValueType {
    /// String value
    String,
    /// Integer number
    Integer,
    /// Floating point number
    Number,
    /// Boolean value
    Boolean,
    /// JSON object; a JSON string holding an object is parsed
    Object,
    /// JSON array; a JSON string holding an array is parsed
    Array,
    /// Deprecated: passes the value through unchanged, the same as no hint.
    /// Use `object` or `array` (W093); DSL 4.0 removes it.
    Json,
    /// Base64-encoded file data (FileData structure with content, filename, mimeType)
    File,
}

/// Data types for schema fields.
/// Used in input/output schema definitions.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "SchemaFieldType"))]
#[serde(rename_all = "lowercase")]
pub enum SchemaFieldType {
    /// String value
    String,
    /// Integer number
    Integer,
    /// Floating point number
    Number,
    /// Boolean value
    Boolean,
    /// Array of values (use `items` to specify element type)
    Array,
    /// JSON object
    Object,
    /// Base64-encoded file data (FileData structure with content, filename, mimeType)
    File,
    /// A connection binding: the field value is a connection id (an opaque,
    /// per-tenant handle the host resolves to credentials at outbound-call
    /// time — never a secret). Use `integration` to constrain which integration
    /// the bound connection must belong to. This is how a workflow declares the
    /// connections a CALLER must supply — including a workflow compiled as an
    /// agent, whose `connection`-typed inputs ARE its capability's connection
    /// requirements.
    Connection,
}

/// Named option with optional effect description for an enum/boolean schema field.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EnumOption {
    /// Raw enum/boolean value matching an entry in `SchemaField.enum_values` (or boolean).
    pub value: serde_json::Value,
    /// Human-readable display label shown on decision/form option cards.
    pub label: String,
    /// Optional description / side-effect hint shown beneath the label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// A field definition for input/output schemas.
///
/// Used to define the structure of workflow inputs and outputs.
/// The field name is the key in the HashMap.
///
/// ## Form rendering extensions
///
/// The optional fields `label`, `placeholder`, `order`, `format`, `min`, `max`,
/// `pattern`, `properties`, `visible_when`, and `nullable` enable clients to
/// render rich forms from WaitForSignal response schemas. All are
/// backward-compatible — existing schemas without these fields continue to
/// work unchanged.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(feature = "json-schema", schemars(title = "SchemaField"))]
#[serde(rename_all = "camelCase")]
pub struct SchemaField {
    /// Field type (string, integer, number, boolean, array, object)
    #[serde(rename = "type")]
    pub field_type: SchemaFieldType,

    /// Human-readable description
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// Whether this field is required
    #[serde(default)]
    pub required: bool,

    /// Value used when the field is omitted. Workflow start inputs are filled
    /// from it before the `required` check, so the run sees it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<serde_json::Value>,

    /// Example value for documentation
    #[serde(skip_serializing_if = "Option::is_none")]
    pub example: Option<serde_json::Value>,

    /// For array types, the type of items in the array
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(no_recursion))]
    pub items: Option<Box<SchemaField>>,

    /// Allowed values (enum)
    #[serde(rename = "enum", skip_serializing_if = "Option::is_none")]
    pub enum_values: Option<Vec<serde_json::Value>>,

    /// Optional display labels and descriptions for enum/boolean values.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enum_options: Option<Vec<EnumOption>>,

    /// For `type: "connection"` — the integration id the bound connection must
    /// belong to (e.g. `hubspot`, `s3`). Drives the connection-picker filter in
    /// the editor and tenant-ownership + integration validation at bind time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integration: Option<String>,

    // -- Form rendering extensions (all optional, backward-compatible) --
    /// Short display label for form rendering.
    /// Falls back to the humanized field key name if not provided.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,

    /// Placeholder text shown in empty inputs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,

    /// Sort order for rendering fields in forms.
    /// Lower values appear first. Falls back to alphabetical order if not set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<i32>,

    /// Display format hint for the field type.
    ///
    /// For `string` type: `textarea`, `date`, `datetime`, `email`, `url`,
    /// `tel`, `color`, `password`, `markdown`.
    /// For `number` and `integer` types: `currency` (display as a currency
    /// amount).
    /// Unknown formats fall back to the default input for the type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,

    /// Minimum value (for numbers) or minimum length (for strings).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,

    /// Maximum value (for numbers) or maximum length (for strings).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,

    /// Regex validation pattern (for string fields).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,

    /// Sub-fields for `type: "object"`.
    /// Uses the same flat-map format recursively.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "utoipa", schema(no_recursion))]
    pub properties: Option<HashMap<String, SchemaField>>,

    /// Conditional visibility — show this field only when a sibling field
    /// matches a specific value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visible_when: Option<VisibleWhen>,

    /// Require this field when a sibling field matches the condition.
    /// Enforced on submitted inputs as well as in schema-driven forms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_when: Option<VisibleWhen>,

    /// Whether the field value may be `null`: input validation accepts an
    /// explicit `null` in place of the declared type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nullable: Option<bool>,
}

/// Conditional visibility rule for a schema field.
///
/// When attached to a field, the field is only shown in forms if the
/// referenced sibling field matches the condition. Only single-level
/// comparisons are supported — no complex boolean logic.
///
/// Example:
/// ```json
/// { "field": "approved", "equals": false }
/// ```
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct VisibleWhen {
    /// The sibling field name to check.
    pub field: String,

    /// Show this field when the sibling equals this value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub equals: Option<serde_json::Value>,

    /// Show this field when the sibling does NOT equal this value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_equals: Option<serde_json::Value>,
}

impl VisibleWhen {
    /// Whether the condition holds for the sibling's value, an absent sibling
    /// counting as `null`. Both `equals` and `notEquals` must hold when both
    /// are set; with neither it always holds. Equality is condition equality
    /// ([`crate::condition_eval::values_equal`]), as in a workflow condition,
    /// so `5.0` equals `5`.
    pub fn matches(&self, sibling: Option<&serde_json::Value>) -> bool {
        let sibling = sibling.unwrap_or(&serde_json::Value::Null);
        self.equals
            .as_ref()
            .is_none_or(|expected| crate::condition_eval::values_equal(sibling, expected))
            && self
                .not_equals
                .as_ref()
                .is_none_or(|excluded| !crate::condition_eval::values_equal(sibling, excluded))
    }
}

// ============================================================================
// Condition Types (for Conditional steps)
// ============================================================================

/// Condition expression operators
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ConditionOperator {
    // Logical operators
    And,
    Or,
    Not,

    // Comparison operators
    Gt,
    Gte,
    Lt,
    Lte,
    Eq,
    Ne,

    // String operators
    StartsWith,
    EndsWith,

    // Array operators
    Contains,
    In,
    NotIn,

    // Utility operators
    Length,
    IsDefined,
    IsEmpty,
    IsNotEmpty,

    // Similarity (server-side only; valid inside object-model query conditions)
    SimilarityGte,

    // Full-text search (server-side only; valid on tsvector columns inside
    // object-model query conditions). Maps to `field @@ plainto_tsquery(...)`.
    Match,

    // pgvector distance thresholds (server-side only; valid on `vector(N)`
    // columns inside object-model query conditions). Use these when you
    // want all neighbors within a fixed distance, no Top-K limit. For
    // ranked Top-K, use the `COSINE_DISTANCE` / `L2_DISTANCE` ExprFns in
    // a `score_expression` and `order_by` instead.
    CosineDistanceLte,
    L2DistanceLte,
}

/// A condition expression for conditional branching.
/// Can be either an operation (with operator and arguments) or a simple value check.
///
/// The `type` tag is optional: an object with `op` is an operation, and any
/// other object is a value. A value condition may therefore use `type` for a
/// reference's type hint instead of the tag, which a tagged value can't carry
/// (both are the `type` key). A value with a hint is written without the tag:
///
/// ```json
/// {"condition": {"valueType": "reference", "value": "data.count", "type": "integer"}}
/// ```
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[cfg_attr(
    any(feature = "json-schema", feature = "utoipa"),
    serde(tag = "type", rename_all = "lowercase")
)]
pub enum ConditionExpression {
    /// A comparison or logical operation
    Operation(ConditionOperation),

    /// A direct value (reference or immediate) - evaluated as truthy/falsy
    Value(MappingValue),
}

/// Whether a condition object is an operation: it has `op`, or the
/// `"operation"` tag.
fn is_operation_object(object: &serde_json::Map<String, serde_json::Value>) -> bool {
    object.contains_key("op")
        || object.get("type").and_then(serde_json::Value::as_str) == Some("operation")
}

/// Parse a condition object, tagged or not (see [`ConditionExpression`]).
fn condition_from_object(
    mut object: serde_json::Map<String, serde_json::Value>,
) -> Result<ConditionExpression, String> {
    if is_operation_object(&object) {
        match object.remove("type") {
            None => {}
            Some(serde_json::Value::String(tag)) if tag == "operation" => {}
            Some(other) => {
                return Err(format!(
                    "a condition with `op` is an operation, so its `type` must be \"operation\", got {other}"
                ));
            }
        }
        return serde_json::from_value(serde_json::Value::Object(object))
            .map(ConditionExpression::Operation)
            .map_err(|e| e.to_string());
    }
    if object.get("type").and_then(serde_json::Value::as_str) == Some("value") {
        object.remove("type");
    }
    if !object.contains_key("valueType") {
        return Err("a condition needs `op` (an operation) or `valueType` (a value)".to_string());
    }
    serde_json::from_value(serde_json::Value::Object(object))
        .map(ConditionExpression::Value)
        .map_err(|e| e.to_string())
}

impl Serialize for ConditionExpression {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::Error;
        let (tag, body) = match self {
            ConditionExpression::Operation(operation) => (
                Some("operation"),
                serde_json::to_value(operation).map_err(S::Error::custom)?,
            ),
            // A hinted reference keeps its hint in `type`, so it goes untagged.
            ConditionExpression::Value(
                value @ MappingValue::Reference(ReferenceValue {
                    type_hint: Some(_), ..
                }),
            ) => (None, serde_json::to_value(value).map_err(S::Error::custom)?),
            ConditionExpression::Value(value) => (
                Some("value"),
                serde_json::to_value(value).map_err(S::Error::custom)?,
            ),
        };
        let mut object = match body {
            serde_json::Value::Object(object) => object,
            _ => return Err(S::Error::custom("condition must serialize to an object")),
        };
        if let Some(tag) = tag {
            object.insert(
                "type".to_string(),
                serde_json::Value::String(tag.to_string()),
            );
        }
        object.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ConditionExpression {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error;
        match serde_json::Value::deserialize(deserializer)? {
            serde_json::Value::Object(object) => {
                condition_from_object(object).map_err(D::Error::custom)
            }
            other => Err(D::Error::custom(format!(
                "a condition must be an object, got {other}"
            ))),
        }
    }
}

/// An operation in a condition expression
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConditionOperation {
    /// The operator (AND, OR, GT, EQ, STARTS_WITH, etc.)
    pub op: ConditionOperator,

    /// The arguments to the operator (1+ depending on operator).
    /// Each argument can be a nested expression or a value (reference/immediate).
    pub arguments: Vec<ConditionArgument>,
}

/// An argument to a condition operation.
/// Can be a nested expression or a mapping value (reference or immediate).
///
/// Uses untagged serialization to avoid duplicate "type" fields when nesting
/// expressions (since both ConditionExpression and MappingValue use internally-tagged enums).
/// The deserializer distinguishes variants by structure:
/// - Expression: has `op` (the `"operation"` tag is optional), or carries the
///   `"value"` tag
/// - Value: any other object, read as a mapping value (its `type` is a hint)
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(untagged)]
pub enum ConditionArgument {
    /// Nested expression (for AND, OR, NOT, or any operator that takes expressions)
    #[cfg_attr(feature = "utoipa", schema(no_recursion))]
    Expression(Box<ConditionExpression>),

    /// A mapping value - either reference (data path) or immediate (literal)
    Value(MappingValue),
}

impl<'de> Deserialize<'de> for ConditionArgument {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        use serde::de::Error;
        let raw = serde_json::Value::deserialize(deserializer)?;
        let tagged_value = raw.get("type").and_then(serde_json::Value::as_str) == Some("value");
        match raw {
            serde_json::Value::Object(object) if is_operation_object(&object) || tagged_value => {
                condition_from_object(object)
                    .map(|expression| ConditionArgument::Expression(Box::new(expression)))
                    .map_err(D::Error::custom)
            }
            other => serde_json::from_value(other)
                .map(ConditionArgument::Value)
                .map_err(D::Error::custom),
        }
    }
}


#[cfg(test)]
mod connection_field_tests {
    use super::*;

    #[test]
    fn connection_field_parses_with_integration() {
        let field: SchemaField = serde_json::from_str(
            r#"{ "type": "connection", "integration": "hubspot", "required": true }"#,
        )
        .expect("connection field parses");
        assert!(matches!(field.field_type, SchemaFieldType::Connection));
        assert_eq!(field.integration.as_deref(), Some("hubspot"));
        assert!(field.required);
    }

    #[test]
    fn connection_field_round_trips_and_type_name_is_connection() {
        let field = SchemaField {
            field_type: SchemaFieldType::Connection,
            integration: Some("s3".to_string()),
            required: true,
            description: None,
            default: None,
            example: None,
            items: None,
            enum_values: None,
            enum_options: None,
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
        };
        let json = serde_json::to_value(&field).expect("serializes");
        assert_eq!(json["type"], "connection");
        assert_eq!(json["integration"], "s3");
        assert_eq!(SchemaFieldType::Connection.as_str(), "connection");
        // A non-connection field omits `integration`.
        assert!(
            serde_json::to_value(SchemaField {
                field_type: SchemaFieldType::String,
                integration: None,
                required: false,
                description: None,
                default: None,
                example: None,
                items: None,
                enum_values: None,
                enum_options: None,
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
            })
            .expect("serializes")
            .get("integration")
            .is_none()
        );
    }

    #[test]
    fn schema_field_enum_options_round_trips_and_omits_when_none() {
        let with_options: SchemaField = serde_json::from_value(serde_json::json!({
            "type": "string",
            "required": true,
            "enum": ["approve", "reject"],
            "enumOptions": [
                { "value": "approve", "label": "Approve", "description": "Pays the invoice" },
                { "value": "reject", "label": "Reject" }
            ]
        }))
        .expect("enumOptions parses");
        let opts = with_options.enum_options.as_ref().expect("enumOptions set");
        assert_eq!(opts.len(), 2);
        assert_eq!(opts[0].label, "Approve");
        assert_eq!(opts[0].description.as_deref(), Some("Pays the invoice"));
        assert_eq!(opts[1].description, None);

        let serialized = serde_json::to_value(&with_options).unwrap();
        assert_eq!(serialized["enumOptions"][0]["label"], "Approve");
        assert!(serialized["enumOptions"][1].get("description").is_none());

        let without_options: SchemaField =
            serde_json::from_value(serde_json::json!({ "type": "boolean" })).unwrap();
        assert!(without_options.enum_options.is_none());
        let serialized_min = serde_json::to_value(&without_options).unwrap();
        assert!(serialized_min.get("enumOptions").is_none());
    }

}

#[cfg(test)]
mod condition_tag_tests {
    use super::*;
    use serde_json::json;

    fn parse(value: serde_json::Value) -> Result<ConditionExpression, String> {
        serde_json::from_value(value).map_err(|e| e.to_string())
    }

    #[test]
    fn a_value_condition_can_carry_a_type_hint() {
        let condition = parse(json!({
            "valueType": "reference", "value": "data.count", "type": "integer"
        }))
        .unwrap();
        let ConditionExpression::Value(MappingValue::Reference(reference)) = &condition else {
            panic!("expected a reference value, got {condition:?}");
        };
        assert_eq!(reference.type_hint, Some(ValueType::Integer));
        // The hint survives a round trip, untagged.
        let written = serde_json::to_value(&condition).unwrap();
        assert_eq!(
            written,
            json!({"valueType": "reference", "value": "data.count", "type": "integer"})
        );
        assert!(matches!(
            parse(written).unwrap(),
            ConditionExpression::Value(MappingValue::Reference(ReferenceValue {
                type_hint: Some(ValueType::Integer),
                ..
            }))
        ));
    }

    #[test]
    fn the_tag_is_optional_and_still_written() {
        for (input, tag) in [
            (
                json!({"op": "IS_DEFINED", "arguments": [{"valueType": "reference", "value": "data.x"}]}),
                "operation",
            ),
            (
                json!({"type": "operation", "op": "IS_DEFINED", "arguments": [{"valueType": "reference", "value": "data.x"}]}),
                "operation",
            ),
            (json!({"valueType": "immediate", "value": true}), "value"),
            (
                json!({"type": "value", "valueType": "immediate", "value": true}),
                "value",
            ),
        ] {
            let condition = parse(input.clone()).unwrap_or_else(|e| panic!("{input}: {e}"));
            assert_eq!(
                serde_json::to_value(&condition).unwrap()["type"],
                tag,
                "{input}"
            );
        }
    }

    #[test]
    fn a_nested_operation_needs_no_tag() {
        let condition = parse(json!({
            "op": "AND",
            "arguments": [
                {"op": "GT", "arguments": [
                    {"valueType": "reference", "value": "data.n", "type": "integer"},
                    {"valueType": "immediate", "value": 1}
                ]},
                {"type": "value", "valueType": "immediate", "value": true}
            ]
        }))
        .unwrap();
        let ConditionExpression::Operation(and) = condition else {
            panic!("expected an operation");
        };
        let ConditionArgument::Expression(inner) = &and.arguments[0] else {
            panic!("expected a nested expression");
        };
        let ConditionExpression::Operation(gt) = inner.as_ref() else {
            panic!("expected a nested operation");
        };
        assert!(matches!(
            &gt.arguments[0],
            ConditionArgument::Value(MappingValue::Reference(ReferenceValue {
                type_hint: Some(ValueType::Integer),
                ..
            }))
        ));
        assert!(matches!(
            &and.arguments[1],
            ConditionArgument::Expression(value) if matches!(value.as_ref(), ConditionExpression::Value(_))
        ));
    }

    #[test]
    fn malformed_conditions_say_what_is_missing() {
        let error = parse(json!({"value": "data.x"})).unwrap_err();
        assert!(
            error.contains("`op` (an operation) or `valueType`"),
            "{error}"
        );
        let error = parse(json!({"op": "EQ", "type": "value", "arguments": []})).unwrap_err();
        assert!(
            error.contains("its `type` must be \"operation\""),
            "{error}"
        );
        let error = parse(json!({"op": "NOPE", "arguments": []})).unwrap_err();
        assert!(error.contains("NOPE"), "{error}");
        let error = parse(json!(true)).unwrap_err();
        assert!(error.contains("must be an object"), "{error}");
    }
}


// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Effect declarations: what the embedder tells the language about the calls
//! that touch the outside world.
//!
//! An effect is declared by name, with the imports that reach it and its
//! signature. Validation reads the names and signatures; the compiler reads the
//! imports and clock marker.
//!
//! Not yet stable: the type is fixed when the compiler's interface is.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::ast::DataType;
use crate::common::canonical_agent_id;

/// An effect's name as a call writes it: `namespace/member`.
///
/// The namespace is kept in its canonical form (lower case, `-` for `_`), so a
/// declaration and a call that spell it differently name the same effect. The
/// member is kept as written.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct EffectName {
    namespace: String,
    member: String,
}

impl EffectName {
    pub fn new(namespace: &str, member: &str) -> Self {
        Self {
            namespace: canonical_agent_id(namespace),
            member: member.to_string(),
        }
    }

    /// The name written `namespace/member`. The namespace may hold dots and
    /// neither part may be empty or hold a `/`.
    pub fn parse(text: &str) -> Option<Self> {
        let (namespace, member) = text.split_once('/')?;
        if namespace.is_empty()
            || member.is_empty()
            || member.contains('/')
            || namespace.starts_with('.')
            || namespace.ends_with('.')
            || namespace.contains("..")
        {
            return None;
        }
        Some(Self::new(namespace, member))
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    pub fn member(&self) -> &str {
        &self.member
    }
}

impl fmt::Display for EffectName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.namespace, self.member)
    }
}

impl TryFrom<String> for EffectName {
    type Error = String;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::parse(&text)
            .ok_or_else(|| format!("`{text}` is not an effect name (`namespace/member`)"))
    }
}

impl From<EffectName> for String {
    fn from(name: EffectName) -> Self {
        name.to_string()
    }
}

/// A function the compiled module imports: a module name and a field name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportName {
    pub module: String,
    pub name: String,
}

impl ImportName {
    pub fn new(module: &str, name: &str) -> Self {
        Self {
            module: module.to_string(),
            name: name.to_string(),
        }
    }
}

/// The type of one parameter or result of a wasm function: a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CoreType {
    I32,
    I64,
    F32,
    F64,
}

/// A function of the embedder's own shape that the compiled module imports
/// and hands to an effect's call, for the function that answers the call to
/// call in turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HandedImport {
    /// The module and name the function is imported under.
    pub import: ImportName,
    pub params: Vec<CoreType>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub results: Vec<CoreType>,
}

/// The imports that reach an effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EffectImports {
    /// Calls the effect and returns its outcome.
    pub call: ImportName,
    /// Begins the call and returns a ticket, for an effect that can overlap
    /// others. Without it the effect is only ever called in order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<ImportName>,
    /// A function the call is handed. The compiled module imports it, puts it
    /// in its function table, and gives the call (and the start) one more
    /// argument, last: the function's index in the table. Several effects may
    /// share one `call` and be handed different functions: a runtime module
    /// built once then answers calls that reach imports it was not built
    /// with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handed: Option<HandedImport>,
}

/// Value category of an [`EffectType`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EffectTypeKind {
    Any,
    Null,
    Boolean,
    Integer,
    Number,
    String,
    Array,
    Object,
}

impl EffectTypeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Null => "null",
            Self::Boolean => "boolean",
            Self::Integer => "integer",
            Self::Number => "number",
            Self::String => "string",
            Self::Array => "array",
            Self::Object => "object",
        }
    }
}

/// The static shape of a value accepted or returned by an effect.
///
/// Mirrors the output and field metadata an embedder declares for its effects
/// (primitives, arrays, nested objects, nullability, and fixed string enums),
/// allowing static validation to check cross-step field reads and types.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EffectType {
    #[serde(rename = "type")]
    pub kind: EffectTypeKind,
    /// Whether the value may be `nil` (for example an optional field on an output object).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub nullable: bool,
    /// For [`EffectTypeKind::Object`]: known fields by name. `None` denotes an open object
    /// permitting arbitrary keys (such as HTTP headers or arbitrary JSON maps).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<BTreeMap<String, EffectType>>,
    /// For [`EffectTypeKind::Array`]: element shape (`None` means `Any`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Box<EffectType>>,
    /// Allowed string values when the value is a fixed enum.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enum_values: Option<Vec<String>>,
}

impl Default for EffectType {
    fn default() -> Self {
        Self::any()
    }
}

impl EffectType {
    pub fn any() -> Self {
        Self::primitive(EffectTypeKind::Any)
    }

    pub fn null() -> Self {
        Self::primitive(EffectTypeKind::Null)
    }

    pub fn boolean() -> Self {
        Self::primitive(EffectTypeKind::Boolean)
    }

    pub fn integer() -> Self {
        Self::primitive(EffectTypeKind::Integer)
    }

    pub fn number() -> Self {
        Self::primitive(EffectTypeKind::Number)
    }

    pub fn string() -> Self {
        Self::primitive(EffectTypeKind::String)
    }

    pub fn open_object() -> Self {
        Self::primitive(EffectTypeKind::Object)
    }

    pub fn object(fields: impl IntoIterator<Item = (impl Into<String>, EffectType)>) -> Self {
        let mut map = BTreeMap::new();
        for (k, v) in fields {
            map.insert(k.into(), v);
        }
        Self {
            kind: EffectTypeKind::Object,
            nullable: false,
            fields: Some(map),
            items: None,
            enum_values: None,
        }
    }

    pub fn array(items: EffectType) -> Self {
        Self {
            kind: EffectTypeKind::Array,
            nullable: false,
            fields: None,
            items: Some(Box::new(items)),
            enum_values: None,
        }
    }

    pub fn from_data_type(dt: DataType) -> Self {
        match dt {
            DataType::String | DataType::Connection => Self::string(),
            DataType::Integer => Self::integer(),
            DataType::Number => Self::number(),
            DataType::Boolean => Self::boolean(),
            DataType::Array => Self::primitive(EffectTypeKind::Array),
            DataType::Object | DataType::File => Self::open_object(),
        }
    }

    pub fn nullable(mut self) -> Self {
        self.nullable = true;
        self
    }

    pub fn with_enum(mut self, values: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.enum_values = Some(values.into_iter().map(Into::into).collect());
        self
    }

    fn primitive(kind: EffectTypeKind) -> Self {
        Self {
            kind,
            nullable: false,
            fields: None,
            items: None,
            enum_values: None,
        }
    }

    fn is_unconstrained_any(&self) -> bool {
        self.kind == EffectTypeKind::Any
            && !self.nullable
            && self.fields.is_none()
            && self.items.is_none()
            && self.enum_values.is_none()
    }
}

/// One named input of an effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EffectInput {
    pub name: String,
    /// The input's type, where the embedder states one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_type: Option<DataType>,
    /// Whether a call must give this input.
    #[serde(default)]
    pub required: bool,
    /// Allowed string values when this input is a fixed enum.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enum_values: Option<Vec<String>>,
    /// Detailed nested schema (fields, items, nullability) when the embedder provides one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<EffectType>,
}

impl EffectInput {
    /// Construct a plain input with `name`, optional `data_type`, and `required` flag.
    pub fn new(name: impl Into<String>, data_type: Option<DataType>, required: bool) -> Self {
        Self {
            name: name.into(),
            data_type,
            required,
            enum_values: None,
            schema: None,
        }
    }
}

/// What an effect takes and returns.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EffectSignature {
    #[serde(default)]
    pub inputs: Vec<EffectInput>,
    /// Shape of the value returned by this effect (defaults to [`EffectType::any`] when
    /// omitted in JSON).
    #[serde(default, skip_serializing_if = "EffectType::is_unconstrained_any")]
    pub output: EffectType,
}

impl EffectSignature {
    pub fn input(&self, name: &str) -> Option<&EffectInput> {
        self.inputs.iter().find(|input| input.name == name)
    }

    /// The required inputs, in declaration order.
    pub fn required_inputs(&self) -> impl Iterator<Item = &EffectInput> {
        self.inputs.iter().filter(|input| input.required)
    }
}

/// How an embedder's form relates to a call, for validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormKind {
    /// The form replaces the call completely (for example a form-only namespace or an
    /// embedded child workflow's `run`). Validation does not require a declaration for the
    /// effect and permits function arguments and options.
    Replaces,
    /// The form wraps a call to a declared effect, consuming the named metadata options
    /// (for example `&["on-error", "max-retries", "retry-delay-ms"]`). Validation still checks
    /// the underlying effect declaration, arity, required inputs, and non-consumed options,
    /// while permitting functions inside `consumed_options`.
    Wraps {
        consumed_options: &'static [&'static str],
    },
}

/// The inputs of an effect that starts another run, which validation looks at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StartsRun {
    /// The input naming what to start. A value known only at run time cannot be checked
    /// before the call runs.
    pub target_input: String,
    /// The input carrying the new run's label. A constant one, in a loop, gives every
    /// iteration's run the same label.
    pub label_input: String,
}

/// One declared effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EffectDeclaration {
    pub name: EffectName,
    pub imports: EffectImports,
    #[serde(default)]
    pub signature: EffectSignature,
    /// The inputs a call gives by position, in order: `(clock/sleep 1000)` gives `ms` when this is
    /// `["ms"]`. With none, a call's one argument is a map of the inputs
    /// themselves.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub positional: Vec<String>,
    /// What kind of step a call of this effect is, for a plug's events. With none, it is the
    /// effect's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Whether this effect is the clock: it takes nothing and gives the time, in milliseconds.
    /// A deadline reads it once, on entry, to know when it expires. At most one effect is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clock: bool,
    /// Set for an effect that starts another run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starts_run: Option<StartsRun>,
}

/// Why an effect declaration could not be added to an [`EffectDeclarations`] set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclarationError {
    /// An effect with the same name was already declared.
    Duplicate(EffectName),
    /// More than one effect was marked `clock: true`.
    MultipleClocks {
        existing: EffectName,
        duplicate: EffectName,
    },
}

impl fmt::Display for DeclarationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Duplicate(name) => write!(f, "effect `{name}` is declared twice"),
            Self::MultipleClocks {
                existing,
                duplicate,
            } => write!(
                f,
                "multiple clock effects declared: `{existing}` and `{duplicate}` (at most one effect may be the clock)"
            ),
        }
    }
}

impl std::error::Error for DeclarationError {}

/// The effects an embedder declares, by name. Iteration is in name order, so
/// anything derived from a set of declarations is the same on every run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<EffectDeclaration>", into = "Vec<EffectDeclaration>")]
pub struct EffectDeclarations {
    by_name: BTreeMap<EffectName, EffectDeclaration>,
}

impl EffectDeclarations {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn declare(&mut self, declaration: EffectDeclaration) -> Result<(), DeclarationError> {
        if self.by_name.contains_key(&declaration.name) {
            return Err(DeclarationError::Duplicate(declaration.name));
        }
        if declaration.clock
            && let Some(existing) = self.by_name.values().find(|d| d.clock)
        {
            return Err(DeclarationError::MultipleClocks {
                existing: existing.name.clone(),
                duplicate: declaration.name,
            });
        }
        self.by_name.insert(declaration.name.clone(), declaration);
        Ok(())
    }

    pub fn get(&self, namespace: &str, member: &str) -> Option<&EffectDeclaration> {
        self.by_name.get(&EffectName::new(namespace, member))
    }

    /// Whether any effect is declared in `namespace`.
    pub fn has_namespace(&self, namespace: &str) -> bool {
        self.in_namespace(namespace).next().is_some()
    }

    /// The effects declared in `namespace`, in name order.
    pub fn in_namespace(&self, namespace: &str) -> impl Iterator<Item = &EffectDeclaration> {
        let namespace = canonical_agent_id(namespace);
        self.by_name
            .values()
            .filter(move |declaration| declaration.name.namespace == namespace)
    }

    pub fn iter(&self) -> impl Iterator<Item = &EffectDeclaration> {
        self.by_name.values()
    }

    pub fn len(&self) -> usize {
        self.by_name.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }
}

impl TryFrom<Vec<EffectDeclaration>> for EffectDeclarations {
    type Error = DeclarationError;

    fn try_from(list: Vec<EffectDeclaration>) -> Result<Self, Self::Error> {
        let mut declarations = Self::new();
        for declaration in list {
            declarations.declare(declaration)?;
        }
        Ok(declarations)
    }
}

impl From<EffectDeclarations> for Vec<EffectDeclaration> {
    fn from(declarations: EffectDeclarations) -> Self {
        declarations.by_name.into_values().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn declaration(namespace: &str, member: &str) -> EffectDeclaration {
        EffectDeclaration {
            name: EffectName::new(namespace, member),
            imports: EffectImports {
                handed: None,
                call: ImportName::new("effects", &format!("{namespace}.{member}")),
                start: None,
            },
            signature: EffectSignature::default(),
            positional: Vec::new(),
            kind: None,
            clock: false,
            starts_run: None,
        }
    }

    #[test]
    fn a_name_is_written_namespace_slash_member() {
        let name = EffectName::parse("orders.store/get-order").unwrap();
        assert_eq!(name.namespace(), "orders.store");
        assert_eq!(name.member(), "get-order");
        assert_eq!(name.to_string(), "orders.store/get-order");
        for bad in ["", "get-order", "/get-order", "orders/", "a/b/c"] {
            assert_eq!(EffectName::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_namespace_is_canonical_and_a_member_is_as_written() {
        assert_eq!(
            EffectName::new("Object_Model", "create"),
            EffectName::new("object-model", "create")
        );
        assert_ne!(
            EffectName::new("store", "get_order"),
            EffectName::new("store", "get-order")
        );
    }

    #[test]
    fn declarations_are_found_by_either_spelling_of_the_namespace() {
        let mut effects = EffectDeclarations::new();
        effects
            .declare(declaration("object_model", "create"))
            .unwrap();
        assert!(effects.get("object-model", "create").is_some());
        assert!(effects.get("Object_Model", "create").is_some());
        assert!(effects.get("object-model", "delete").is_none());
        assert!(effects.has_namespace("OBJECT_MODEL"));
        assert!(!effects.has_namespace("store"));
    }

    #[test]
    fn declaring_an_effect_twice_is_refused() {
        let mut effects = EffectDeclarations::new();
        effects.declare(declaration("store", "reserve")).unwrap();
        let again = effects
            .declare(declaration("Store", "reserve"))
            .unwrap_err();
        assert_eq!(
            again.to_string(),
            "effect `store/reserve` is declared twice"
        );
        assert_eq!(effects.len(), 1);
    }

    #[test]
    fn iteration_is_in_name_order_whatever_the_order_declared() {
        let mut effects = EffectDeclarations::new();
        assert!(effects.is_empty());
        for (namespace, member) in [("store", "reserve"), ("http", "request"), ("store", "get")] {
            effects.declare(declaration(namespace, member)).unwrap();
        }
        let names: Vec<String> = effects.iter().map(|d| d.name.to_string()).collect();
        assert_eq!(names, ["http/request", "store/get", "store/reserve"]);
        let store: Vec<&str> = effects
            .in_namespace("store")
            .map(|d| d.name.member())
            .collect();
        assert_eq!(store, ["get", "reserve"]);
    }

    #[test]
    fn a_signature_names_its_required_inputs() {
        let signature = EffectSignature {
            inputs: vec![
                EffectInput::new("sku", Some(DataType::String), true),
                EffectInput::new("note", None, false),
            ],
            output: EffectType::object([
                ("reserved", EffectType::boolean()),
                ("count", EffectType::integer()),
            ]),
        };
        let required: Vec<&str> = signature
            .required_inputs()
            .map(|i| i.name.as_str())
            .collect();
        assert_eq!(required, ["sku"]);
        assert_eq!(signature.input("note").unwrap().data_type, None);
        assert!(signature.input("missing").is_none());
    }

    #[test]
    fn declarations_read_from_json_with_defaults() {
        let effects: EffectDeclarations = serde_json::from_value(json!([
            {
                "name": "store/reserve",
                "imports": {
                    "call": {"module": "effects", "name": "store.reserve"},
                    "start": {"module": "effects", "name": "store.reserve.start"}
                },
                "signature": {
                    "inputs": [{"name": "sku", "dataType": "string", "required": true}]
                }
            },
            {
                "name": "runs/start",
                "imports": {"call": {"module": "effects", "name": "runs.start"}},
                "startsRun": {"targetInput": "workflowId", "labelInput": "runLabel"}
            },
            {
                "name": "clock/now",
                "imports": {"call": {"module": "effects", "name": "clock.now"}}
            }
        ]))
        .unwrap();
        let reserve = effects.get("store", "reserve").unwrap();
        assert_eq!(
            reserve.imports.start,
            Some(ImportName::new("effects", "store.reserve.start"))
        );
        let now = effects.get("clock", "now").unwrap();
        assert_eq!(now.imports.start, None);
        assert!(now.signature.inputs.is_empty());
        assert_eq!(now.starts_run, None);
        let start = effects.get("runs", "start").unwrap();
        assert_eq!(start.starts_run.as_ref().unwrap().label_input, "runLabel");

        let written = serde_json::to_value(&effects).unwrap();
        let read_back: EffectDeclarations = serde_json::from_value(written).unwrap();
        assert_eq!(read_back, effects);
    }

    #[test]
    fn json_with_a_bad_name_or_a_duplicate_is_refused() {
        let imports = json!({"call": {"module": "effects", "name": "x"}});
        let bad_name = json!([{"name": "reserve", "imports": imports}]);
        assert!(serde_json::from_value::<EffectDeclarations>(bad_name).is_err());
        let twice = json!([
            {"name": "store/reserve", "imports": imports},
            {"name": "Store/reserve", "imports": imports}
        ]);
        let error = serde_json::from_value::<EffectDeclarations>(twice).unwrap_err();
        assert!(error.to_string().contains("declared twice"), "{error}");
    }

    #[test]
    fn json_with_a_field_the_declaration_does_not_have_is_refused() {
        let imports = json!({"call": {"module": "effects", "name": "x"}});
        let ok = json!([{"name": "store/reserve", "imports": imports}]);
        assert!(serde_json::from_value::<EffectDeclarations>(ok).is_ok());
        // A field that was removed, at the top and nested: it is refused, not ignored.
        for bad in [
            json!([{"name": "store/reserve", "imports": imports, "maySuspend": true}]),
            json!([{"name": "store/reserve", "imports": imports, "operationScoped": true}]),
            json!([{"name": "store/reserve",
                    "imports": {"call": {"module": "effects", "name": "x"}, "sart": null}}]),
            json!([{"name": "store/reserve", "imports": imports,
                    "signature": {"inputs": [{"name": "id", "dataType": "string", "requird": true}]}}]),
        ] {
            let error = serde_json::from_value::<EffectDeclarations>(bad.clone()).unwrap_err();
            assert!(
                error.to_string().contains("unknown field"),
                "{bad}: {error}"
            );
        }
    }

    #[test]
    fn declaring_more_than_one_clock_effect_is_refused() {
        let mut effects = EffectDeclarations::new();
        let mut c1 = declaration("clock", "now");
        c1.clock = true;
        let mut c2 = declaration("time", "now");
        c2.clock = true;
        effects.declare(c1).unwrap();
        let err = effects.declare(c2).unwrap_err();
        assert!(
            matches!(err, DeclarationError::MultipleClocks { .. }),
            "{err:?}"
        );
        assert!(err.to_string().contains("multiple clock effects"), "{err}");

        let imports = json!({"call": {"module": "effects", "name": "x"}});
        let two_clocks = json!([
            {"name": "clock/now", "imports": imports, "clock": true},
            {"name": "time/now", "imports": imports, "clock": true}
        ]);
        let json_err = serde_json::from_value::<EffectDeclarations>(two_clocks).unwrap_err();
        assert!(
            json_err.to_string().contains("multiple clock effects"),
            "{json_err}"
        );
    }

    #[test]
    fn effect_output_and_input_schemas_round_trip_and_reject_unknown_fields() {
        let decls: EffectDeclarations = serde_json::from_value(json!([
            {
                "name": "http/http-request",
                "imports": {"call": {"module": "effects", "name": "http.request"}},
                "signature": {
                    "inputs": [
                        {"name": "url", "dataType": "string", "required": true},
                        {"name": "method", "dataType": "string", "enumValues": ["GET", "POST"]}
                    ],
                    "output": {
                        "type": "object",
                        "fields": {
                            "status_code": {"type": "integer"},
                            "headers": {"type": "object"},
                            "body": {"type": "any"},
                            "success": {"type": "boolean"},
                            "trace_id": {"type": "string", "nullable": true},
                            "tags": {"type": "array", "items": {"type": "string"}}
                        }
                    }
                }
            },
            {
                "name": "wf/delay",
                "imports": {"call": {"module": "effects", "name": "wf.delay"}},
                "signature": {
                    "inputs": [{"name": "durationMs", "dataType": "integer", "required": true}],
                    "output": {"type": "null"}
                }
            }
        ]))
        .unwrap();

        let http = decls.get("http", "http-request").unwrap();
        assert_eq!(http.signature.output.kind, EffectTypeKind::Object);
        let fields = http.signature.output.fields.as_ref().unwrap();
        assert_eq!(fields["status_code"].kind, EffectTypeKind::Integer);
        assert_eq!(fields["body"].kind, EffectTypeKind::Any);
        assert!(fields["trace_id"].nullable);
        assert_eq!(
            http.signature
                .input("method")
                .unwrap()
                .enum_values
                .as_deref(),
            Some(&["GET".to_string(), "POST".to_string()][..])
        );
        assert_eq!(
            decls.get("wf", "delay").unwrap().signature.output.kind,
            EffectTypeKind::Null
        );

        let written = serde_json::to_value(&decls).unwrap();
        let read_back: EffectDeclarations = serde_json::from_value(written).unwrap();
        assert_eq!(read_back, decls);

        let bad_output = json!([{
            "name": "http/get",
            "imports": {"call": {"module": "effects", "name": "x"}},
            "signature": {"output": {"type": "object", "bogus": 1}}
        }]);
        assert!(serde_json::from_value::<EffectDeclarations>(bad_output).is_err());
    }
}

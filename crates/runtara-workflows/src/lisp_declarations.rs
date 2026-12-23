// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What Runtara tells the Runtara Lisp language about the calls a workflow
//! may make: every capability of every agent in the catalog, as
//! `<agent>/<capability>`, and what the engine does itself, under
//! `runtara.core`.
//!
//! The language's analysis checks a workflow's calls against these, and its
//! compiler reads the import each is reached through. They are needed
//! wherever a workflow is checked, the browser included, so nothing here
//! depends on the compiler.

use std::collections::BTreeMap;

use runtara_dsl::agent_meta::{AgentCatalog, CapabilityField, FieldTypeInfo, OutputField};
use runtara_lisp::ast::DataType;
use runtara_lisp::{
    CoreType, EffectDeclaration, EffectDeclarations, EffectImports, EffectInput, EffectName,
    EffectSignature, EffectType, EffectTypeKind, HandedImport, ImportName,
};

/// The namespace of the effects the engine itself answers.
pub const CORE_NAMESPACE: &str = "runtara.core";

/// The prefix of the namespace a child workflow is required under:
/// `[workflow.<id> :as child]`.
pub const WORKFLOW_NAMESPACE_PREFIX: &str = "workflow.";

/// The wasm module every effect's import is in.
pub const EFFECT_MODULE: &str = "runtara_effect";

/// The name, in [`EFFECT_MODULE`], of the one function that answers every
/// agent's call in a workflow that becomes a component
/// ([`component_effect_declarations`]).
pub const AGENT_CALL: &str = "agent";

/// The name, in [`EFFECT_MODULE`], of the one function that answers every
/// call of a workflow published as an agent in a workflow that becomes a
/// component: it runs the published workflow as a child run.
pub const CHILD_RUN_CALL: &str = "child-run";

/// What a call of `capability` starts as a child run, where its agent is a
/// workflow published as one: `workflow:<workflow id>@<version>`, as the
/// run's task service names it. A workflow that becomes a component always
/// calls such an agent this way, whether or not the published version may
/// suspend.
pub fn child_run_binding(capability: &runtara_dsl::agent_meta::CapabilityInfo) -> Option<String> {
    capability
        .workflow_run
        .as_ref()
        .map(|target| format!("workflow:{}@{}", target.workflow_id, target.version))
}

/// One of the engine's own effects.
struct CoreEffect {
    member: &'static str,
    /// Its inputs, which a call gives by position.
    inputs: &'static [&'static str],
    /// Those a call must give.
    required: &'static [&'static str],
    /// The kind of step a call is.
    kind: &'static str,
    may_suspend: bool,
}

const fn core(
    member: &'static str,
    inputs: &'static [&'static str],
    required: &'static [&'static str],
    kind: &'static str,
    may_suspend: bool,
) -> CoreEffect {
    CoreEffect {
        member,
        inputs,
        required,
        kind,
        may_suspend,
    }
}

/// What the engine does itself.
const CORE: &[CoreEffect] = &[
    core("delay", &["durationMs"], &["durationMs"], "Delay", true),
    core("log", &["level", "message"], &["message"], "Log", false),
    core("now", &[], &[], "Journal", false),
    core("rand", &[], &[], "Journal", false),
    core("rand-int", &["n"], &["n"], "Journal", false),
    core("random-uuid", &[], &[], "Journal", false),
    core("set-state", &["patch"], &["patch"], "SetState", false),
    core("get-state", &[], &[], "GetState", false),
    // What a wait's `:on-wait` is given: the request, made and not waited on.
    core("wait-request", &[], &[], "WaitForSignal", false),
    core("wait-for-signal", &[], &[], "WaitForSignal", true),
    core(
        "wait-for-instances",
        &["instanceIds"],
        &["instanceIds"],
        "WaitForInstances",
        true,
    ),
];

fn import_of(effect: &EffectName, overlap: bool) -> EffectImports {
    let name = effect.to_string();
    EffectImports {
        start: overlap.then(|| ImportName::new(EFFECT_MODULE, &format!("{name}!start"))),
        call: ImportName::new(EFFECT_MODULE, &name),
        handed: None,
    }
}

fn data_type(type_name: &str) -> Option<DataType> {
    Some(match type_name {
        "string" => DataType::String,
        "integer" | "int" | "long" => DataType::Integer,
        "number" | "float" | "double" => DataType::Number,
        "boolean" | "bool" => DataType::Boolean,
        "array" => DataType::Array,
        "object" => DataType::Object,
        _ => return None,
    })
}

fn type_kind(type_name: &str) -> EffectTypeKind {
    match type_name {
        "null" | "void" => EffectTypeKind::Null,
        "boolean" | "bool" => EffectTypeKind::Boolean,
        "integer" | "int" | "long" => EffectTypeKind::Integer,
        "number" | "float" | "double" => EffectTypeKind::Number,
        "string" => EffectTypeKind::String,
        "array" => EffectTypeKind::Array,
        "object" => EffectTypeKind::Object,
        _ => EffectTypeKind::Any,
    }
}

fn output_field_to_effect_type(field: &OutputField, depth: usize) -> EffectType {
    if depth > 12 {
        return EffectType::any();
    }
    let kind = type_kind(&field.type_name);
    let fields = if kind == EffectTypeKind::Object {
        field.fields.as_deref().and_then(|fs| {
            (!fs.is_empty()).then(|| {
                fs.iter()
                    .map(|f| (f.name.clone(), output_field_to_effect_type(f, depth + 1)))
                    .collect::<BTreeMap<_, _>>()
            })
        })
    } else {
        None
    };
    let items = if kind == EffectTypeKind::Array {
        field
            .items
            .as_deref()
            .map(|it| Box::new(field_type_to_effect_type(it, depth + 1)))
    } else {
        None
    };
    EffectType {
        kind,
        nullable: field.nullable,
        fields,
        items,
        enum_values: None,
    }
}

fn field_type_to_effect_type(fti: &FieldTypeInfo, depth: usize) -> EffectType {
    if depth > 12 {
        return EffectType::any();
    }
    let kind = type_kind(&fti.type_name);
    let fields = if kind == EffectTypeKind::Object {
        fti.fields.as_deref().and_then(|fs| {
            (!fs.is_empty()).then(|| {
                fs.iter()
                    .map(|f| (f.name.clone(), output_field_to_effect_type(f, depth + 1)))
                    .collect::<BTreeMap<_, _>>()
            })
        })
    } else {
        None
    };
    let items = if kind == EffectTypeKind::Array {
        fti.items
            .as_deref()
            .map(|it| Box::new(field_type_to_effect_type(it, depth + 1)))
    } else {
        None
    };
    EffectType {
        kind,
        nullable: fti.nullable,
        fields,
        items,
        enum_values: None,
    }
}

fn json_schema_to_effect_type(schema: &serde_json::Value, depth: usize) -> Option<EffectType> {
    if depth > 8 {
        return None;
    }
    let obj = schema.as_object()?;
    let mut nullable = false;
    let kind = match obj.get("type") {
        Some(serde_json::Value::String(s)) => type_kind(s),
        Some(serde_json::Value::Array(arr)) => {
            let mut chosen = EffectTypeKind::Any;
            for item in arr {
                if let Some(s) = item.as_str() {
                    if s == "null" {
                        nullable = true;
                    } else if chosen == EffectTypeKind::Any {
                        chosen = type_kind(s);
                    }
                }
            }
            chosen
        }
        _ => {
            if obj.contains_key("properties") {
                EffectTypeKind::Object
            } else if obj.contains_key("items") {
                EffectTypeKind::Array
            } else {
                EffectTypeKind::Any
            }
        }
    };
    let enum_values = obj.get("enum").and_then(|v| v.as_array()).and_then(|arr| {
        let strs: Vec<String> = arr
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect();
        (!strs.is_empty()).then_some(strs)
    });
    // Only treat an object JSON Schema as closed when it declares explicit `properties` and does
    // not explicitly allow arbitrary extra keys via `additionalProperties: true` (or a schema map).
    let allows_extra = matches!(
        obj.get("additionalProperties"),
        Some(serde_json::Value::Bool(true) | serde_json::Value::Object(_))
    );
    let fields = if kind == EffectTypeKind::Object && !allows_extra {
        obj.get("properties")
            .and_then(|p| p.as_object())
            .and_then(|props| {
                (!props.is_empty()).then(|| {
                    props
                        .iter()
                        .map(|(k, v)| {
                            (
                                k.clone(),
                                json_schema_to_effect_type(v, depth + 1)
                                    .unwrap_or_else(EffectType::any),
                            )
                        })
                        .collect::<BTreeMap<_, _>>()
                })
            })
    } else {
        None
    };
    let items = if kind == EffectTypeKind::Array {
        obj.get("items")
            .and_then(|it| json_schema_to_effect_type(it, depth + 1))
            .map(Box::new)
    } else {
        None
    };
    Some(EffectType {
        kind,
        nullable,
        fields,
        items,
        enum_values,
    })
}

fn capability_input_to_effect_input(input: &CapabilityField) -> EffectInput {
    let schema = if let Some(items) = &input.items {
        Some(EffectType::array(field_type_to_effect_type(items, 0)))
    } else {
        input
            .schema
            .as_ref()
            .and_then(|s| json_schema_to_effect_type(s, 0))
    };
    EffectInput {
        name: input.name.clone(),
        data_type: data_type(&input.type_name),
        required: input.required && input.default_value.is_none(),
        enum_values: input.enum_values.clone(),
        schema,
    }
}

fn core_output_type(member: &str) -> EffectType {
    match member {
        "delay" | "log" | "set-state" => EffectType::null(),
        "now" | "rand-int" => EffectType::integer(),
        "rand" => EffectType::number(),
        "random-uuid" => EffectType::string(),
        "get-state" | "wait-request" => EffectType::open_object(),
        _ => EffectType::any(),
    }
}

/// The effects a workflow may call: every capability of every agent in
/// `catalog`, and the engine's own. With `overlap`, an agent's calls may be
/// started ahead of their turn, so that parallel bodies' calls overlap.
///
/// Each effect is an import of its own, which the host of a bare module
/// answers.
pub fn effect_declarations(catalog: &AgentCatalog, overlap: bool) -> EffectDeclarations {
    declarations(catalog, &|effect, _| import_of(effect, overlap))
}

/// [`effect_declarations`] for a workflow that becomes a component, where an
/// agent is a component of its own that the workflow's imports are wired to.
///
/// Every agent's call goes to one function, `runtara_effect.agent`, which the
/// runtime module answers, and a call started ahead of its turn to
/// `runtara_effect.agent!start`. That module is built once and knows no
/// agent, so the call is handed the agent's `invoke` (the import `invoke_of`
/// names for the agent, lowered asynchronously: two strings in and where the
/// result is written, and out the call's state with the subtask to wait on),
/// which the workflow's own module imports.
///
/// A workflow published as an agent is no component of the workflow's: a
/// call of it goes to `runtara_effect.child-run`, which the runtime module
/// answers by running the published workflow as a child run, and is handed
/// nothing. Such a call may suspend the run.
pub fn component_effect_declarations(
    catalog: &AgentCatalog,
    invoke_of: &dyn Fn(&str) -> ImportName,
) -> EffectDeclarations {
    declarations(catalog, &|effect, agent| {
        let child_run = catalog
            .capability(effect.namespace(), effect.member())
            .is_some_and(|capability| capability.workflow_run.is_some());
        let function = if child_run {
            CHILD_RUN_CALL
        } else {
            AGENT_CALL
        };
        EffectImports {
            call: ImportName::new(EFFECT_MODULE, function),
            start: Some(ImportName::new(EFFECT_MODULE, &format!("{function}!start"))),
            handed: (!child_run).then(|| HandedImport {
                import: invoke_of(agent),
                params: vec![CoreType::I32; 5],
                results: vec![CoreType::I32],
            }),
        }
    })
}

/// Whether a call of `effect` may suspend the run of a workflow that becomes
/// a component: an effect of the engine's that waits, a child workflow's
/// `run`, a capability that says it suspends, and a workflow published as an
/// agent, whose call is a child run. The language does not know: it is
/// Runtara's to say, to the runtime module that answers the call.
pub fn may_suspend(catalog: &AgentCatalog, effect: &EffectName) -> bool {
    let (namespace, member) = (effect.namespace(), effect.member());
    if namespace == CORE_NAMESPACE {
        return CORE
            .iter()
            .any(|core| core.member == member && core.may_suspend);
    }
    if namespace.starts_with(WORKFLOW_NAMESPACE_PREFIX) {
        return member == "run";
    }
    catalog
        .capability(namespace, member)
        .is_some_and(|capability| capability.suspends || capability.workflow_run.is_some())
}

/// The declarations, with `imports_of` giving how an agent's effect is
/// reached: it is told the effect and the agent's id.
fn declarations(
    catalog: &AgentCatalog,
    imports_of: &dyn Fn(&EffectName, &str) -> EffectImports,
) -> EffectDeclarations {
    let mut declarations = EffectDeclarations::new();
    for effect in CORE {
        let name = EffectName::new(CORE_NAMESPACE, effect.member);
        declarations
            .declare(EffectDeclaration {
                // The engine's own effects are answered at once or suspend:
                // none is worth starting ahead.
                imports: import_of(&name, false),
                name,
                signature: EffectSignature {
                    inputs: effect
                        .inputs
                        .iter()
                        .map(|input| EffectInput {
                            name: (*input).to_string(),
                            data_type: None,
                            required: effect.required.contains(input),
                            enum_values: None,
                            schema: None,
                        })
                        .collect(),
                    output: core_output_type(effect.member),
                },
                positional: effect.inputs.iter().map(|p| (*p).to_string()).collect(),
                kind: Some(effect.kind.to_string()),
                clock: effect.member == "now",
                starts_run: None,
            })
            .expect("the engine's effects are declared once each");
    }
    for agent in catalog.agents() {
        for capability in &agent.capabilities {
            let name = EffectName::new(&agent.id, &capability.id);
            let expanded_output = capability.output.expanded();
            // A catalog that lists a capability twice declares it once.
            let _ = declarations.declare(EffectDeclaration {
                imports: imports_of(&name, &agent.id),
                name,
                signature: EffectSignature {
                    inputs: capability
                        .inputs
                        .iter()
                        .map(capability_input_to_effect_input)
                        .collect(),
                    output: field_type_to_effect_type(&expanded_output, 0),
                },
                positional: Vec::new(),
                kind: Some("Agent".to_string()),
                clock: false,
                starts_run: None,
            });
        }
    }
    declarations
}

/// Declare that the workflow in `namespace` (`workflow.<id>`) can be run:
/// its `run`, given one input. A workflow says which children it runs by
/// requiring them, so a check declares each one it requires.
pub fn declare_child_workflow(declarations: &mut EffectDeclarations, namespace: &str) {
    let name = EffectName::new(namespace, "run");
    // A child required twice is declared once.
    let _ = declarations.declare(EffectDeclaration {
        imports: import_of(&name, false),
        name,
        signature: EffectSignature {
            inputs: vec![EffectInput::new("input", None, false)],
            output: EffectType::any(),
        },
        positional: vec!["input".to_string()],
        kind: Some("workflow".to_string()),
        clock: false,
        starts_run: None,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_dsl::agent_meta::{AgentInfo, CapabilityInfo};
    use serde_json::json;

    #[test]
    fn translates_capability_output_and_input_schemas_into_effect_declarations() {
        let mut definitions = BTreeMap::new();
        definitions.insert(
            "LineItem".to_string(),
            FieldTypeInfo {
                type_name: "object".to_string(),
                format: None,
                display_name: None,
                description: None,
                fields: Some(Box::new(vec![OutputField {
                    name: "sku".to_string(),
                    display_name: None,
                    description: None,
                    type_name: "string".to_string(),
                    format: None,
                    example: None,
                    nullable: false,
                    items: None,
                    fields: None,
                    type_ref: None,
                }])),
                items: None,
                nullable: false,
                type_ref: None,
                definitions: None,
            },
        );

        let agent = AgentInfo {
            id: "http".to_string(),
            name: "HTTP".to_string(),
            description: String::new(),
            has_side_effects: true,
            supports_connections: false,
            integration_ids: Vec::new(),
            capabilities: vec![CapabilityInfo {
                id: "request".to_string(),
                name: "Request".to_string(),
                display_name: None,
                description: None,
                summary: None,
                input_type: "object".to_string(),
                inputs: vec![
                    CapabilityField {
                        name: "url".to_string(),
                        display_name: None,
                        description: None,
                        summary: None,
                        type_name: "string".to_string(),
                        format: None,
                        items: None,
                        required: true,
                        default_value: None,
                        example: None,
                        enum_values: None,
                        schema: None,
                    },
                    CapabilityField {
                        name: "method".to_string(),
                        display_name: None,
                        description: None,
                        summary: None,
                        type_name: "string".to_string(),
                        format: None,
                        items: None,
                        required: false,
                        default_value: None,
                        example: None,
                        enum_values: Some(vec!["GET".to_string(), "POST".to_string()]),
                        schema: None,
                    },
                    CapabilityField {
                        name: "options".to_string(),
                        display_name: None,
                        description: None,
                        summary: None,
                        type_name: "object".to_string(),
                        format: None,
                        items: None,
                        required: false,
                        default_value: None,
                        example: None,
                        enum_values: None,
                        schema: Some(json!({
                            "type": "object",
                            "properties": {
                                "retries": {"type": "integer"}
                            }
                        })),
                    },
                ],
                output: FieldTypeInfo {
                    type_name: "object".to_string(),
                    format: None,
                    display_name: None,
                    description: None,
                    fields: Some(Box::new(vec![
                        OutputField {
                            name: "status_code".to_string(),
                            display_name: None,
                            description: None,
                            type_name: "integer".to_string(),
                            format: None,
                            example: None,
                            nullable: false,
                            items: None,
                            fields: None,
                            type_ref: None,
                        },
                        OutputField {
                            name: "headers".to_string(),
                            display_name: None,
                            description: None,
                            type_name: "object".to_string(),
                            format: None,
                            example: None,
                            nullable: false,
                            items: None,
                            fields: None,
                            type_ref: None,
                        },
                        OutputField {
                            name: "body".to_string(),
                            display_name: None,
                            description: None,
                            type_name: "any".to_string(),
                            format: None,
                            example: None,
                            nullable: true,
                            items: None,
                            fields: None,
                            type_ref: None,
                        },
                        OutputField {
                            name: "items".to_string(),
                            display_name: None,
                            description: None,
                            type_name: "array".to_string(),
                            format: None,
                            example: None,
                            nullable: false,
                            items: Some(Box::new(FieldTypeInfo {
                                type_name: "object".to_string(),
                                format: None,
                                display_name: None,
                                description: None,
                                fields: None,
                                items: None,
                                nullable: false,
                                type_ref: Some("LineItem".to_string()),
                                definitions: None,
                            })),
                            fields: None,
                            type_ref: None,
                        },
                    ])),
                    items: None,
                    nullable: false,
                    type_ref: None,
                    definitions: Some(definitions),
                },
                has_side_effects: true,
                is_idempotent: false,
                rate_limited: false,
                suspends: false,
                known_errors: Vec::new(),
                tags: Vec::new(),
                workflow_run: None,
            }],
        };

        let catalog = AgentCatalog::from_agents(vec![agent]);

        let decls = effect_declarations(&catalog, true);
        let req = decls.get("http", "request").expect("http/request declared");
        assert_eq!(
            req.signature
                .input("method")
                .unwrap()
                .enum_values
                .as_deref(),
            Some(&["GET".to_string(), "POST".to_string()][..])
        );
        assert!(
            req.signature
                .input("options")
                .unwrap()
                .schema
                .as_ref()
                .and_then(|s| s.fields.as_ref())
                .is_some_and(
                    |fs| fs.get("retries").map(|f| f.kind) == Some(EffectTypeKind::Integer)
                )
        );
        let out_fields = req.signature.output.fields.as_ref().expect("closed output");
        assert_eq!(out_fields["status_code"].kind, EffectTypeKind::Integer);
        assert_eq!(out_fields["headers"].kind, EffectTypeKind::Object);
        assert!(out_fields["headers"].fields.is_none());
        assert_eq!(out_fields["body"].kind, EffectTypeKind::Any);
        assert!(out_fields["body"].nullable);
        let item_fields = out_fields["items"]
            .items
            .as_ref()
            .and_then(|i| i.fields.as_ref())
            .expect("typeRef expanded");
        assert_eq!(item_fields["sku"].kind, EffectTypeKind::String);

        // Core effect outputs are populated too.
        assert_eq!(
            decls
                .get(CORE_NAMESPACE, "now")
                .unwrap()
                .signature
                .output
                .kind,
            EffectTypeKind::Integer
        );
        assert_eq!(
            decls
                .get(CORE_NAMESPACE, "delay")
                .unwrap()
                .signature
                .output
                .kind,
            EffectTypeKind::Null
        );
    }
}

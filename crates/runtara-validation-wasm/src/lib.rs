// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Browser WASM bindings for shared form/condition validation plus
//! workflow-specific validation compatibility exports.
//!
//! Agent metadata is no longer baked into the WASM bundle. The host page
//! fetches `GET /api/runtime/agents` once at boot and pushes the JSON
//! array into the validator via [`init_agent_catalog`]. Subsequent
//! `validate_*` calls read from the cached catalog. If the host forgets
//! to call `init_agent_catalog` before validating, agent-related
//! validations short-circuit against an empty catalog (every agent
//! reference becomes "unknown agent") so the omission is loud.

use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, RwLock},
};
use wasm_bindgen::prelude::*;

pub mod expression;
mod lisp_bindings;
pub use lisp_bindings::*;

/// Cached snapshot of the agent catalog, populated by the host via
/// [`init_agent_catalog`]. Wrapped in `RwLock` (not `OnceLock`) so a
/// long-running browser session can refresh the catalog if the server
/// reloaded its component dir.
static AGENT_CATALOG: RwLock<Option<Arc<runtara_dsl::agent_meta::AgentCatalog>>> =
    RwLock::new(None);

/// Read the cached catalog, or an empty one if the host hasn't pushed it
/// yet. Returns an `Arc` so the result can be passed to
/// `validate_workflow` without re-cloning the underlying agent list.
fn cached_catalog() -> Arc<runtara_dsl::agent_meta::AgentCatalog> {
    if let Ok(guard) = AGENT_CATALOG.read()
        && let Some(c) = guard.as_ref()
    {
        return c.clone();
    }
    Arc::new(runtara_dsl::agent_meta::AgentCatalog::new())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ValidationResponse {
    success: bool,
    valid: bool,
    errors: Vec<String>,
    warnings: Vec<String>,
    message: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SchemaFieldsValidationError {
    code: String,
    message: String,
    field_name: Option<String>,
    row_indices: Vec<usize>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SchemaFieldsValidationResponse {
    success: bool,
    valid: bool,
    errors: Vec<String>,
    warnings: Vec<String>,
    message: String,
    schema_errors: Vec<SchemaFieldsValidationError>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FormValidationResponse {
    success: bool,
    valid: bool,
    fields: HashMap<String, runtara_dsl::form::FormFieldState>,
    issues: Vec<runtara_dsl::form::FormIssue>,
    message: String,
}

impl FormValidationResponse {
    fn from_analysis(analysis: runtara_dsl::form::FormAnalysis) -> Self {
        Self {
            success: true,
            valid: analysis.valid,
            fields: analysis.fields,
            issues: analysis.issues,
            message: if analysis.valid {
                "Form validation passed".to_string()
            } else {
                "Form validation failed".to_string()
            },
        }
    }

    fn from_issues(issues: Vec<runtara_dsl::form::FormIssue>) -> Self {
        let valid = !issues
            .iter()
            .any(|issue| issue.severity == runtara_dsl::form::FormIssueSeverity::Error);
        Self {
            success: true,
            valid,
            fields: HashMap::new(),
            issues,
            message: if valid {
                "Form definition validation passed".to_string()
            } else {
                "Form definition validation failed".to_string()
            },
        }
    }

    fn parse_error(path: &str, message: impl Into<String>) -> Self {
        Self {
            success: false,
            valid: false,
            fields: HashMap::new(),
            issues: vec![runtara_dsl::form::FormIssue {
                code: "FORM_JSON_INVALID".to_string(),
                path: path.to_string(),
                message: message.into(),
                severity: runtara_dsl::form::FormIssueSeverity::Error,
            }],
            message: "Form validation failed: invalid JSON".to_string(),
        }
    }
}

impl ValidationResponse {
    fn valid(message: impl Into<String>) -> Self {
        Self {
            success: true,
            valid: true,
            errors: Vec::new(),
            warnings: Vec::new(),
            message: message.into(),
        }
    }

    fn invalid(message: impl Into<String>, errors: Vec<String>) -> Self {
        Self {
            success: true,
            valid: false,
            errors,
            warnings: Vec::new(),
            message: message.into(),
        }
    }
}

impl SchemaFieldsValidationResponse {
    fn ok(schema_errors: Vec<SchemaFieldsValidationError>) -> Self {
        let errors = schema_errors
            .iter()
            .map(|error| error.message.clone())
            .collect::<Vec<_>>();
        let valid = errors.is_empty();
        let message = if valid {
            "Schema field validation passed".to_string()
        } else {
            format!(
                "Schema field validation failed with {} error(s)",
                errors.len()
            )
        };

        Self {
            success: true,
            valid,
            errors,
            warnings: Vec::new(),
            message,
            schema_errors,
        }
    }

    fn parse_error(message: String) -> Self {
        Self {
            success: true,
            valid: false,
            errors: vec![message],
            warnings: Vec::new(),
            message: "Schema field validation failed: invalid schema fields JSON".to_string(),
            schema_errors: Vec::new(),
        }
    }
}

impl From<runtara_workflows::SchemaFieldValidationIssue> for SchemaFieldsValidationError {
    fn from(issue: runtara_workflows::SchemaFieldValidationIssue) -> Self {
        Self {
            code: issue.code,
            message: issue.message,
            field_name: issue.field_name,
            row_indices: issue.row_indices,
        }
    }
}

/// Validate workflow start inputs with the same Rust validation path used by
/// backend execution.
#[wasm_bindgen(js_name = validateWorkflowStartInputsJson)]
pub fn validate_workflow_start_inputs_json(input_schema_json: &str, inputs_json: &str) -> String {
    let response = validate_workflow_start_inputs_json_impl(input_schema_json, inputs_json);
    serde_json::to_string(&response).unwrap_or_else(|e| {
        json!({
            "success": false,
            "valid": false,
            "errors": [format!("Failed to serialize validation response: {}", e)],
            "warnings": [],
            "message": "Workflow start input validation failed"
        })
        .to_string()
    })
}

/// Validate editable schema field rows before they are collapsed into schema JSON.
#[wasm_bindgen(js_name = validateSchemaFieldsJson)]
pub fn validate_schema_fields_json(schema_label: &str, schema_fields_json: &str) -> String {
    let response = validate_schema_fields_json_impl(schema_label, schema_fields_json);
    serde_json::to_string(&response).unwrap_or_else(|e| {
        json!({
            "success": false,
            "valid": false,
            "errors": [format!("Failed to serialize schema field validation response: {}", e)],
            "warnings": [],
            "message": "Schema field validation failed",
            "schemaErrors": []
        })
        .to_string()
    })
}

/// Validate a canonical form definition using the shared Rust form engine.
#[wasm_bindgen(js_name = validateFormDefinitionJson)]
pub fn validate_form_definition_json(definition_json: &str) -> String {
    to_json_string(&validate_form_definition_json_impl(definition_json))
}

/// Evaluate conditional field state and validate submitted form data using
/// the shared Rust form engine.
#[wasm_bindgen(js_name = analyzeFormJson)]
pub fn analyze_form_json(definition_json: &str, data_json: &str) -> String {
    to_json_string(&analyze_form_json_impl(definition_json, data_json))
}

/// Normalize an existing workflow flat schema map into the canonical form
/// model. This keeps browser rendering on the same Rust adapter as the server.
#[wasm_bindgen(js_name = normalizeSchemaFieldsFormJson)]
pub fn normalize_schema_fields_form_json(schema_fields_json: &str) -> String {
    match serde_json::from_str::<HashMap<String, runtara_dsl::SchemaField>>(schema_fields_json) {
        Ok(fields) => to_json_string(&json!({
            "success": true,
            "definition": runtara_dsl::form::schema_fields_form_definition(&fields)
        })),
        Err(error) => to_json_string(&json!({
            "success": false,
            "error": format!("Failed to parse workflow schema fields: {error}")
        })),
    }
}

/// Evaluate a client-safe canonical condition against JSON data.
#[wasm_bindgen(js_name = evaluateConditionJson)]
pub fn evaluate_condition_json(condition_json: &str, data_json: &str) -> String {
    let result = (|| {
        let condition = serde_json::from_str::<runtara_dsl::ConditionExpression>(condition_json)
            .map_err(|error| format!("Failed to parse condition: {error}"))?;
        let data = serde_json::from_str::<Value>(data_json)
            .map_err(|error| format!("Failed to parse condition data: {error}"))?;
        runtara_dsl::condition_eval::evaluate_condition(&condition, &data)
            .map_err(|error| error.to_string())
    })();
    match result {
        Ok(value) => to_json_string(&json!({ "success": true, "value": value })),
        Err(error) => to_json_string(&json!({ "success": false, "error": error })),
    }
}

/// Compile a pure expression for the console to evaluate
/// ([`expression`]): `runtime` is the package's `runtara_rt_plain.wasm`,
/// `names_json` the names the caller binds (a JSON array of strings), `form`
/// whether free names are a form's fields. The module's bytes, or a JSON
/// refusal `{"success": false, "reason", "error", "diagnostic"?}` thrown as a
/// string.
#[wasm_bindgen(js_name = compileExpression)]
pub fn compile_expression(
    runtime: &[u8],
    source: &str,
    names_json: &str,
    form: bool,
) -> Result<Vec<u8>, JsValue> {
    let names: Vec<String> = serde_json::from_str(names_json).map_err(|error| {
        JsValue::from_str(&to_json_string(&expression::refusal(
            "invalid",
            format!("names: {error}"),
            None,
        )))
    })?;
    expression::compile(runtime, source, &names, form)
        .map_err(|refusal| JsValue::from_str(&to_json_string(&refusal)))
}

/// Return the runtime variables a workflow may read, as
/// `{"variables": [{"name", "description"}]}`: the DSL's
/// `PUBLIC_RUNTIME_VARIABLES`, which the editor's built-in variables must cover.
#[wasm_bindgen(js_name = getPublicRuntimeVariablesJson)]
pub fn get_public_runtime_variables_json() -> String {
    let variables: Vec<Value> = runtara_dsl::PUBLIC_RUNTIME_VARIABLES
        .iter()
        .map(|(name, description)| json!({ "name": name, "description": description }))
        .collect();
    to_json_string(&json!({ "variables": variables }))
}

fn init_agent_catalog_into(
    slot: &mut Option<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
    agents_json: &str,
) -> String {
    match runtara_dsl::agent_meta::AgentCatalog::from_json(agents_json) {
        Ok(catalog) => {
            let count = catalog.len();
            *slot = Some(Arc::new(catalog));
            json!({ "success": true, "agentCount": count }).to_string()
        }
        Err(e) => json!({
            "success": false,
            "error": format!("Failed to parse agent catalog JSON: {}", e),
        })
        .to_string(),
    }
}

/// Populate the in-WASM agent catalog from a JSON array of `AgentInfo`s.
/// The host page fetches this once at boot from `GET /api/runtime/agents`
/// and passes the response body in. Returns a small JSON object the host
/// can use to confirm success or surface parse errors.
#[wasm_bindgen(js_name = initAgentCatalog)]
pub fn init_agent_catalog(agents_json: &str) -> String {
    let Ok(mut guard) = AGENT_CATALOG.write() else {
        return json!({ "success": false, "error": "The agent catalog is unavailable" })
            .to_string();
    };
    init_agent_catalog_into(&mut guard, agents_json)
}

fn add_agent_capabilities_into(
    slot: &mut Option<Arc<runtara_dsl::agent_meta::AgentCatalog>>,
    agents_json: &str,
) -> String {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Added {
        Agents(Vec<runtara_dsl::agent_meta::AgentInfo>),
        Answer {
            agents: Vec<runtara_dsl::agent_meta::AgentInfo>,
        },
    }
    let agents = match serde_json::from_str::<Added>(agents_json) {
        Ok(Added::Agents(agents) | Added::Answer { agents }) => agents,
        Err(e) => {
            return json!({
                "success": false,
                "error": format!("Failed to parse agent capabilities JSON: {}", e),
            })
            .to_string();
        }
    };
    let mut catalog = match slot.as_deref() {
        Some(held) => held.clone(),
        None => runtara_dsl::agent_meta::AgentCatalog::partial(Vec::new()),
    };
    catalog.merge(agents);
    let agent_count = catalog.len();
    let capability_count: usize = catalog.agents().iter().map(|a| a.capabilities.len()).sum();
    let complete = !catalog.is_partial();
    *slot = Some(Arc::new(catalog));
    json!({
        "success": true,
        "agentCount": agent_count,
        "capabilityCount": capability_count,
        "complete": complete,
    })
    .to_string()
}

/// Merge agents and capabilities into the in-WASM catalog, creating it if
/// there is none. Takes a JSON array of `AgentInfo`s, each with the
/// capabilities to add (an agent's other capabilities stay as loaded), or an
/// object whose `agents` is one: the answer of
/// `POST /api/runtime/capabilities/schemas` as it is.
///
/// A catalog made here is partial: an agent or capability it does not hold
/// is not known yet rather than missing, so validation reports no unknown
/// agent or capability and checks nothing of a step that uses one. A
/// catalog pushed whole by [`init_agent_catalog`] stays complete.
#[wasm_bindgen(js_name = addAgentCapabilities)]
pub fn add_agent_capabilities(agents_json: &str) -> String {
    let Ok(mut guard) = AGENT_CATALOG.write() else {
        return json!({ "success": false, "error": "The agent catalog is unavailable" })
            .to_string();
    };
    add_agent_capabilities_into(&mut guard, agents_json)
}

/// True when the in-WASM catalog is complete (pushed whole by
/// [`init_agent_catalog`]); false when it is partial (made by
/// [`add_agent_capabilities`]) or there is none.
#[wasm_bindgen(js_name = agentCatalogComplete)]
pub fn agent_catalog_complete() -> bool {
    AGENT_CATALOG
        .read()
        .map(|g| g.as_deref().is_some_and(|c| !c.is_partial()))
        .unwrap_or(false)
}

/// True if the host has pushed a catalog via [`init_agent_catalog`].
/// Useful for the frontend to gate the workflow editor until the catalog
/// has loaded.
#[wasm_bindgen(js_name = agentCatalogLoaded)]
pub fn agent_catalog_loaded() -> bool {
    AGENT_CATALOG.read().map(|g| g.is_some()).unwrap_or(false)
}

pub(crate) fn get_agents_json_with_catalog(
    catalog: &runtara_dsl::agent_meta::AgentCatalog,
) -> String {
    to_json_string(&json!({
        "agents": catalog.agents()
    }))
}

/// Return the cached agent metadata as JSON. Returns an empty list if the
/// host hasn't pushed a catalog yet.
#[wasm_bindgen(js_name = getAgentsJson)]
pub fn get_agents_json() -> String {
    get_agents_json_with_catalog(&cached_catalog())
}

pub(crate) fn get_agent_json_with_catalog(
    catalog: &runtara_dsl::agent_meta::AgentCatalog,
    agent_id: &str,
) -> String {
    let agent = catalog
        .agents()
        .iter()
        .find(|a| a.id.eq_ignore_ascii_case(agent_id))
        .cloned();
    to_json_string(&agent)
}

/// Return cached metadata for one agent.
#[wasm_bindgen(js_name = getAgentJson)]
pub fn get_agent_json(agent_id: &str) -> String {
    get_agent_json_with_catalog(&cached_catalog(), agent_id)
}

pub(crate) fn get_capability_schema_json_with_catalog(
    catalog: &runtara_dsl::agent_meta::AgentCatalog,
    agent_id: &str,
    capability_id: &str,
) -> String {
    let capability = catalog
        .agents()
        .iter()
        .find(|agent| agent.id.eq_ignore_ascii_case(agent_id))
        .and_then(|agent| {
            agent
                .capabilities
                .iter()
                .find(|capability| capability.id.eq_ignore_ascii_case(capability_id))
                .cloned()
        });
    to_json_string(&capability)
}

/// Return cached capability metadata for one agent capability.
#[wasm_bindgen(js_name = getCapabilitySchemaJson)]
pub fn get_capability_schema_json(agent_id: &str, capability_id: &str) -> String {
    get_capability_schema_json_with_catalog(&cached_catalog(), agent_id, capability_id)
}

fn parse_form_definition(
    definition_json: &str,
) -> Result<runtara_dsl::form::FormDefinition, FormValidationResponse> {
    serde_json::from_str(definition_json).map_err(|error| {
        FormValidationResponse::parse_error(
            "definition",
            format!("Failed to parse form definition JSON: {error}"),
        )
    })
}

fn validate_form_definition_json_impl(definition_json: &str) -> FormValidationResponse {
    let definition = match parse_form_definition(definition_json) {
        Ok(definition) => definition,
        Err(response) => return response,
    };
    FormValidationResponse::from_issues(runtara_dsl::form::validate_form_definition(&definition))
}

fn analyze_form_json_impl(definition_json: &str, data_json: &str) -> FormValidationResponse {
    let definition = match parse_form_definition(definition_json) {
        Ok(definition) => definition,
        Err(response) => return response,
    };
    let data = match serde_json::from_str(data_json) {
        Ok(data) => data,
        Err(error) => {
            return FormValidationResponse::parse_error(
                "data",
                format!("Failed to parse form data JSON: {error}"),
            );
        }
    };
    FormValidationResponse::from_analysis(runtara_dsl::form::analyze_form(&definition, &data))
}

fn validate_schema_fields_json_impl(
    schema_label: &str,
    schema_fields_json: &str,
) -> SchemaFieldsValidationResponse {
    let fields = match serde_json::from_str::<Vec<runtara_workflows::EditableSchemaField>>(
        schema_fields_json,
    ) {
        Ok(fields) => fields,
        Err(e) => {
            return SchemaFieldsValidationResponse::parse_error(format!(
                "Failed to parse schema fields JSON: {}",
                e
            ));
        }
    };

    let label = match schema_label.trim() {
        "" => "Schema",
        label => label,
    };
    let schema_errors = runtara_workflows::validate_schema_fields(label, &fields)
        .into_iter()
        .map(SchemaFieldsValidationError::from)
        .collect();

    SchemaFieldsValidationResponse::ok(schema_errors)
}

fn validate_workflow_start_inputs_json_impl(
    input_schema_json: &str,
    inputs_json: &str,
) -> ValidationResponse {
    let input_schema = match serde_json::from_str::<Value>(input_schema_json) {
        Ok(value) => value,
        Err(e) => {
            return ValidationResponse::invalid(
                "Workflow start input validation failed: invalid input schema JSON",
                vec![format!("Failed to parse input schema JSON: {}", e)],
            );
        }
    };

    let inputs = match serde_json::from_str::<Value>(inputs_json) {
        Ok(value) => value,
        Err(e) => {
            return ValidationResponse::invalid(
                "Workflow start input validation failed: invalid inputs JSON",
                vec![format!("Failed to parse inputs JSON: {}", e)],
            );
        }
    };

    match runtara_workflows::input_validation::validate_workflow_start_inputs(inputs, &input_schema)
    {
        Ok(_) => ValidationResponse::valid("Workflow start input validation passed"),
        Err(e) => {
            ValidationResponse::invalid("Workflow start input validation failed", vec![e.message])
        }
    }
}

fn to_json_string<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_else(|e| {
        json!({
            "success": false,
            "error": format!("Failed to serialize response: {}", e)
        })
        .to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_runtime_variables_are_the_dsls() {
        let value: Value = serde_json::from_str(&get_public_runtime_variables_json()).unwrap();
        let names: Vec<&str> = value["variables"]
            .as_array()
            .unwrap()
            .iter()
            .map(|variable| variable["name"].as_str().unwrap())
            .collect();
        let dsl: Vec<&str> = runtara_dsl::PUBLIC_RUNTIME_VARIABLES
            .iter()
            .map(|(name, _)| *name)
            .collect();
        assert_eq!(names, dsl);
        assert!(value["variables"][0]["description"].is_string());
    }

    const FORM_DEFINITION_JSON: &str = r#"{
        "schemaVersion": 1,
        "allowUnknownFields": false,
        "fields": {
            "auth_mode": {"type": "string", "required": true},
            "token": {
                "type": "string",
                "required": true,
                "access": "write",
                "secret": true,
                "control": {"kind": "password"},
                "conditions": {
                    "visible": {
                        "type": "operation",
                        "op": "EQ",
                        "arguments": [
                            {"valueType": "reference", "value": "auth_mode"},
                            {"valueType": "immediate", "value": "bearer"}
                        ]
                    }
                }
            }
        }
    }"#;

    #[test]
    fn validates_workflow_start_inputs_with_backend_validator() {
        let response = validate_workflow_start_inputs_json_impl(
            r#"{"name":{"type":"string","required":true}}"#,
            r#"{"data":{"name":"Runtara"},"variables":{}}"#,
        );

        assert!(response.success);
        assert!(response.valid);
        assert!(response.errors.is_empty());
    }

    #[test]
    fn validates_form_definition_with_shared_engine() {
        let response: Value =
            serde_json::from_str(&validate_form_definition_json(FORM_DEFINITION_JSON)).unwrap();

        assert_eq!(response["success"], true);
        assert_eq!(response["valid"], true);
        assert_eq!(response["issues"], json!([]));
    }

    #[test]
    fn form_analysis_matches_native_shared_engine() {
        let definition: runtara_dsl::form::FormDefinition =
            serde_json::from_str(FORM_DEFINITION_JSON).unwrap();
        let data = json!({"auth_mode": "bearer"});
        let native = runtara_dsl::form::analyze_form(&definition, &data);
        let wasm: Value =
            serde_json::from_str(&analyze_form_json(FORM_DEFINITION_JSON, &data.to_string()))
                .unwrap();

        assert_eq!(wasm["success"], true);
        assert_eq!(wasm["valid"], native.valid);
        assert_eq!(
            wasm["fields"],
            serde_json::to_value(&native.fields).unwrap()
        );
        assert_eq!(
            wasm["issues"],
            serde_json::to_value(&native.issues).unwrap()
        );
        assert_eq!(wasm["fields"]["token"]["visible"], true);
        assert_eq!(wasm["fields"]["token"]["required"], true);
    }

    #[test]
    fn representative_form_and_condition_corpus_matches_native_engine() {
        let form_fixtures = [
            (
                "mcp-bearer",
                FORM_DEFINITION_JSON,
                json!({"auth_mode": "bearer"}),
            ),
            (
                "conditional-private-key",
                r#"{
                    "fields": {
                        "auth_mode": {"type":"string","required":true},
                        "password": {
                            "type":"string","access":"write","secret":true,
                            "conditions":{"visible":{"type":"operation","op":"EQ","arguments":[
                                {"valueType":"reference","value":"auth_mode"},
                                {"valueType":"immediate","value":"password"}
                            ]}}
                        },
                        "private_key": {
                            "type":"string","access":"write","secret":true,
                            "conditions":{
                                "visible":{"type":"operation","op":"EQ","arguments":[
                                    {"valueType":"reference","value":"auth_mode"},
                                    {"valueType":"immediate","value":"private_key"}
                                ]},
                                "required":{"type":"operation","op":"EQ","arguments":[
                                    {"valueType":"reference","value":"auth_mode"},
                                    {"valueType":"immediate","value":"private_key"}
                                ]}
                            }
                        }
                    }
                }"#,
                json!({"auth_mode": "private_key"}),
            ),
            (
                "quickbooks-managed-field",
                r#"{
                    "fields": {
                        "client_id":{"type":"string","required":true},
                        "client_secret":{"type":"string","access":"write","secret":true,"required":true},
                        "realm_id":{"type":"string","access":"read"}
                    }
                }"#,
                json!({"client_id":"client","client_secret":"secret","realm_id":"realm"}),
            ),
            (
                "report-filter-visibility",
                r#"{
                    "fields": {
                        "region":{"type":"string"},
                        "account":{"type":"string","conditions":{"visible":{
                            "type":"operation","op":"EQ","arguments":[
                                {"valueType":"reference","value":"region"},
                                {"valueType":"immediate","value":"eu"}
                            ]
                        }}}
                    }
                }"#,
                json!({"region":"eu"}),
            ),
            (
                "workflow-conditional-input",
                r#"{
                    "fields": {
                        "mode":{"type":"string"},
                        "endpoint":{"type":"string","conditions":{"enabled":{
                            "type":"operation","op":"NE","arguments":[
                                {"valueType":"reference","value":"mode"},
                                {"valueType":"immediate","value":"automatic"}
                            ]
                        }}}
                    }
                }"#,
                json!({"mode":"manual"}),
            ),
        ];

        for (name, definition_json, data) in form_fixtures {
            let definition: runtara_dsl::form::FormDefinition =
                serde_json::from_str(definition_json).unwrap_or_else(|error| {
                    panic!("{name}: fixture definition must deserialize: {error}")
                });
            let native = runtara_dsl::form::analyze_form(&definition, &data);
            let wasm: Value =
                serde_json::from_str(&analyze_form_json(definition_json, &data.to_string()))
                    .unwrap();
            assert_eq!(wasm["success"], true, "{name}");
            assert_eq!(wasm["valid"], native.valid, "{name}");
            assert_eq!(
                wasm["fields"],
                serde_json::to_value(native.fields).unwrap(),
                "{name}"
            );
            assert_eq!(
                wasm["issues"],
                serde_json::to_value(native.issues).unwrap(),
                "{name}"
            );
        }

        let row_action = json!({
            "type":"operation",
            "op":"AND",
            "arguments":[
                {"type":"operation","op":"EQ","arguments":[
                    {"valueType":"reference","value":"status"},
                    {"valueType":"immediate","value":"ready"}
                ]},
                {"type":"operation","op":"GT","arguments":[
                    {"valueType":"reference","value":"amount"},
                    {"valueType":"immediate","value":0}
                ]}
            ]
        });
        let row = json!({"status":"ready","amount":12});
        let condition: runtara_dsl::ConditionExpression =
            serde_json::from_value(row_action.clone()).unwrap();
        let native = runtara_dsl::condition_eval::evaluate_condition(&condition, &row).unwrap();
        let wasm: Value = serde_json::from_str(&evaluate_condition_json(
            &row_action.to_string(),
            &row.to_string(),
        ))
        .unwrap();
        assert_eq!(wasm, json!({"success": true, "value": native}));
    }

    #[test]
    fn normalizes_workflow_schema_fields_with_shared_rust_adapter() {
        let response: Value = serde_json::from_str(&normalize_schema_fields_form_json(
            r#"{
                "mode":{"type":"string","required":true},
                "token":{"type":"string","visibleWhen":{"field":"mode","equals":"secure"}}
            }"#,
        ))
        .unwrap();
        assert_eq!(response["success"], true);
        assert_eq!(
            response["definition"]["fields"]["mode"]["access"],
            "read_write"
        );
        assert_eq!(
            response["definition"]["fields"]["token"]["conditions"]["visible"]["op"],
            "EQ"
        );
    }

    #[test]
    fn evaluates_canonical_conditions_with_shared_rust_engine() {
        let condition = json!({
            "type": "operation",
            "op": "EQ",
            "arguments": [
                {"valueType": "reference", "value": "status"},
                {"valueType": "immediate", "value": "ready"}
            ]
        });
        let response: Value = serde_json::from_str(&evaluate_condition_json(
            &condition.to_string(),
            r#"{"status":"ready"}"#,
        ))
        .unwrap();
        assert_eq!(response, json!({"success": true, "value": true}));
    }

    #[test]
    fn form_json_parse_failures_are_structured() {
        let response: Value =
            serde_json::from_str(&analyze_form_json(FORM_DEFINITION_JSON, "not-json")).unwrap();

        assert_eq!(response["success"], false);
        assert_eq!(response["valid"], false);
        assert_eq!(response["issues"][0]["code"], "FORM_JSON_INVALID");
        assert_eq!(response["issues"][0]["path"], "data");
    }

    #[test]
    fn validates_editable_schema_fields_with_shared_validator() {
        let response = validate_schema_fields_json_impl(
            "Input schema",
            r#"[
                {"name":"email","type":"string"},
                {"name":" email ","type":"string"}
            ]"#,
        );

        assert!(response.success);
        assert!(!response.valid);
        assert_eq!(response.errors.len(), 1);
        assert_eq!(response.schema_errors.len(), 1);
        assert_eq!(response.schema_errors[0].code, "E008");
        assert_eq!(
            response.schema_errors[0].field_name.as_deref(),
            Some("email")
        );
        assert_eq!(response.schema_errors[0].row_indices, vec![0, 1]);
    }

    #[test]
    fn rejects_invalid_editable_schema_fields_json() {
        let response = validate_schema_fields_json_impl("Input schema", r#"{"name":"email"}"#);

        assert!(response.success);
        assert!(!response.valid);
        assert!(response.schema_errors.is_empty());
        assert!(
            response
                .errors
                .iter()
                .any(|error| error.contains("Failed to parse schema fields JSON")),
            "{:?}",
            response.errors
        );
    }

    #[test]
    fn rejects_invalid_workflow_start_inputs_with_backend_validator() {
        let response = validate_workflow_start_inputs_json_impl(
            r#"{"count":{"type":"integer","required":true}}"#,
            r#"{"data":{"count":"not-a-number"},"variables":{}}"#,
        );

        assert!(response.success);
        assert!(!response.valid);
        assert!(response.message.contains("failed"));
        assert!(response.errors.iter().any(|error| error.contains("count")));
    }

    #[test]
    fn validates_state_schema_fields_with_shared_validator() {
        let response = validate_schema_fields_json_impl(
            "State schema",
            r#"[
                {"name":"stage","type":"string"},
                {"name":"stage","type":"string"}
            ]"#,
        );

        assert!(!response.valid);
        assert_eq!(response.schema_errors.len(), 1);
        assert_eq!(response.schema_errors[0].code, "E008");
        assert!(
            response.schema_errors[0]
                .message
                .starts_with("[E008] State schema field name 'stage'"),
            "{}",
            response.schema_errors[0].message
        );
    }

    /// A minimal `AgentInfo[]` JSON, mirroring the shape the runtime
    /// `GET /api/runtime/agents` returns. Used to seed the in-WASM catalog
    /// for tests that exercise the agent-lookup helpers.
    const SAMPLE_CATALOG_JSON: &str = r#"[
        {
            "id": "http",
            "name": "HTTP",
            "description": "HTTP requests",
            "hasSideEffects": true,
            "supportsConnections": true,
            "integrationIds": ["http_bearer", "http_basic"],
            "capabilities": [
                {
                    "id": "http-request",
                    "name": "HTTP Request",
                    "inputType": "HttpRequestInput",
                    "inputs": [
                        {"name": "url", "type": "string", "required": true}
                    ],
                    "output": {"type": "HttpResponse"},
                    "hasSideEffects": true,
                    "isIdempotent": false,
                    "rateLimited": false
                }
            ]
        }
    ]"#;

    /// Smoke-test the global `AGENT_CATALOG` wasm_bindgen facade end-to-end.
    /// Every other catalog test operates on a local `AgentCatalog` so tests
    /// run in parallel without contending on a process-wide lock.
    #[test]
    fn init_then_returns_pushed_agent_metadata() {
        let init_resp: Value = serde_json::from_str(&init_agent_catalog(SAMPLE_CATALOG_JSON))
            .expect("init response is JSON");
        assert_eq!(init_resp["success"], true);
        assert_eq!(init_resp["agentCount"], 1);
        assert!(agent_catalog_loaded());
        assert!(agent_catalog_complete());

        let value: Value = serde_json::from_str(&get_agents_json()).unwrap();
        let agents = value["agents"].as_array().unwrap();
        let http = agents
            .iter()
            .find(|agent| agent["id"] == "http")
            .expect("http agent should be present after init");
        assert!(!http["capabilities"].as_array().unwrap().is_empty());
        assert!(
            http["integrationIds"]
                .as_array()
                .unwrap()
                .iter()
                .any(|id| id == "http_bearer")
        );
    }

    #[test]
    fn returns_pushed_capability_metadata() {
        let mut slot = None;
        let init_resp: Value =
            serde_json::from_str(&init_agent_catalog_into(&mut slot, SAMPLE_CATALOG_JSON))
                .expect("init response is JSON");
        assert_eq!(init_resp["success"], true);
        let catalog = slot.as_deref().expect("catalog initialized");

        let value: Value = serde_json::from_str(&get_capability_schema_json_with_catalog(
            catalog,
            "http",
            "http-request",
        ))
        .unwrap();
        assert_eq!(value["id"], "http-request");
        assert!(value["inputs"].is_array());
    }

    /// A Lisp workflow calling `http/http-request` (missing its required `url`)
    /// and a second agent/capability.
    fn lisp_with(agent_id: &str, capability_id: &str) -> String {
        format!(
            r#"(ns workflow.catalog-test
  (:require [runtara.core :as wf]
            [http :as http]
            [{agent_id} :as other]))

(def config {{:name "catalog-test"}})

(defn run [data]
  (let [a ^{{:id "fetch" :connection "conn"}} (http/http-request {{}})
        b ^{{:id "other"}} (other/{capability_id} {{}})]
    {{:a a :b b}}))"#
        )
    }

    fn lisp_diags(catalog: &runtara_dsl::agent_meta::AgentCatalog, source: &str) -> Vec<Value> {
        let resp: Value = serde_json::from_str(&validate_lisp_workflow_json_with_catalog(
            source, None, None, catalog,
        ))
        .unwrap();
        resp["diagnostics"].as_array().cloned().unwrap_or_default()
    }

    fn unknown_codes(diags: &[Value]) -> Vec<String> {
        diags
            .iter()
            .filter(|d| matches!(d["code"].as_str(), Some("E020" | "E021")))
            .map(|d| d["message"].as_str().unwrap_or("").to_string())
            .collect()
    }

    fn misses_url(diags: &[Value]) -> bool {
        diags.iter().any(|d| {
            d["code"].as_str() == Some("E022")
                && d["message"].as_str().unwrap_or("").contains("url")
        })
    }

    /// A catalog pushed whole reports an agent or capability it does not
    /// have, as the server does.
    #[test]
    fn a_complete_catalog_reports_unknown_agents_and_capabilities() {
        let mut slot = None;
        init_agent_catalog_into(&mut slot, SAMPLE_CATALOG_JSON);
        let catalog = slot.as_deref().expect("catalog initialized");
        assert!(!catalog.is_partial());

        let diags = lisp_diags(catalog, &lisp_with("xero", "create-invoice"));
        assert!(!unknown_codes(&diags).is_empty(), "{diags:?}");
        assert!(unknown_codes(&diags).iter().any(|m| m.contains("xero")));
        assert!(misses_url(&diags), "{diags:?}");

        let diags = lisp_diags(catalog, &lisp_with("http", "not-loaded"));
        assert!(!unknown_codes(&diags).is_empty(), "{diags:?}");
        assert!(
            unknown_codes(&diags)
                .iter()
                .any(|m| m.contains("not-loaded"))
        );
    }

    /// A catalog made of the capabilities a workflow uses treats the others
    /// as not loaded yet: no unknown agent or capability, and nothing checked
    /// of the steps using them; the loaded ones are checked as before.
    #[test]
    fn a_partial_catalog_treats_what_it_does_not_hold_as_unknown_yet() {
        let mut slot = None;
        let answer = format!(r#"{{"agents": {SAMPLE_CATALOG_JSON}, "notFound": []}}"#);
        let added: Value =
            serde_json::from_str(&add_agent_capabilities_into(&mut slot, &answer)).unwrap();
        assert_eq!(added["success"], true, "{added}");
        assert_eq!(added["agentCount"], 1);
        assert_eq!(added["capabilityCount"], 1);
        assert_eq!(added["complete"], false);
        assert!(slot.as_deref().is_some_and(|c| c.is_partial()));

        let catalog = slot.as_deref().expect("partial catalog created");
        for (agent, capability) in [("xero", "create-invoice"), ("http", "not-loaded")] {
            let diags = lisp_diags(catalog, &lisp_with(agent, capability));
            assert!(unknown_codes(&diags).is_empty(), "{diags:?}");
            assert!(misses_url(&diags), "{diags:?}");
        }

        // Loading a capability later checks it from then on.
        let more = r#"[{
            "id": "xero", "name": "Xero", "description": "",
            "hasSideEffects": true, "supportsConnections": false, "integrationIds": [],
            "capabilities": [{
                "id": "create-invoice", "name": "create_invoice", "inputType": "In",
                "inputs": [{"name": "contact", "type": "string", "required": true}],
                "output": {"type": "object"},
                "hasSideEffects": true, "isIdempotent": false, "rateLimited": false
            }]
        }]"#;
        let added: Value =
            serde_json::from_str(&add_agent_capabilities_into(&mut slot, more)).unwrap();
        assert_eq!(added["agentCount"], 2);
        let catalog = slot.as_deref().expect("updated catalog");
        let diags = lisp_diags(catalog, &lisp_with("xero", "create-invoice"));
        assert!(
            diags
                .iter()
                .any(|d| d["message"].as_str().unwrap_or("").contains("contact")),
            "{diags:?}"
        );
        let capability: Value = serde_json::from_str(&get_capability_schema_json_with_catalog(
            catalog,
            "xero",
            "create-invoice",
        ))
        .unwrap();
        assert_eq!(capability["id"], "create-invoice");
        assert_eq!(
            serde_json::from_str::<Value>(&get_capability_schema_json_with_catalog(
                catalog, "xero", "other"
            ))
            .unwrap(),
            Value::Null
        );
    }

    /// Capabilities added to a complete catalog join it, and it stays
    /// complete.
    #[test]
    fn capabilities_added_to_a_complete_catalog_keep_it_complete() {
        let mut slot = None;
        init_agent_catalog_into(&mut slot, SAMPLE_CATALOG_JSON);
        let more = r#"[{
            "id": "http", "name": "HTTP", "description": "HTTP requests",
            "hasSideEffects": true, "supportsConnections": true, "integrationIds": ["http_bearer"],
            "capabilities": [{
                "id": "graphql", "name": "graphql", "inputType": "In", "inputs": [],
                "output": {"type": "object"},
                "hasSideEffects": true, "isIdempotent": false, "rateLimited": false
            }]
        }]"#;
        let added: Value =
            serde_json::from_str(&add_agent_capabilities_into(&mut slot, more)).unwrap();
        assert_eq!(added["complete"], true, "{added}");
        assert_eq!(added["capabilityCount"], 2);
        let catalog = slot.as_deref().expect("complete catalog");
        assert!(!catalog.is_partial());
        let diags = lisp_diags(catalog, &lisp_with("http", "not-loaded"));
        assert!(!unknown_codes(&diags).is_empty(), "{diags:?}");
    }

    #[test]
    fn add_agent_capabilities_with_invalid_json_reports_error() {
        let mut slot = None;
        let resp: Value =
            serde_json::from_str(&add_agent_capabilities_into(&mut slot, "{")).unwrap();
        assert_eq!(resp["success"], false);
    }

    #[test]
    fn init_with_invalid_json_reports_error() {
        let mut slot = None;
        let resp: Value = serde_json::from_str(&init_agent_catalog_into(&mut slot, "not-json"))
            .expect("init returns JSON even on parse failure");
        assert_eq!(resp["success"], false);
        assert!(
            resp["error"]
                .as_str()
                .unwrap()
                .contains("Failed to parse agent catalog JSON")
        );
    }
}

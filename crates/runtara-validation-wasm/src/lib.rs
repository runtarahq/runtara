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
    /// Per error, the Split/While/WaitForSignal step ids whose bodies hold
    /// it (empty: root graph), so same-named steps in different bodies can
    /// be told apart.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    error_graph_paths: Vec<Vec<String>>,
    /// Per warning, as `error_graph_paths`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warning_graph_paths: Vec<Vec<String>>,
    message: String,
}

#[derive(Serialize)]
struct StepTypeInfo {
    id: String,
    name: String,
    description: String,
    category: String,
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
    fn ok(errors: Vec<String>, warnings: Vec<String>) -> Self {
        let valid = errors.is_empty();
        let message = if valid {
            "Graph validation passed".to_string()
        } else {
            format!("Graph validation failed with {} error(s)", errors.len())
        };

        Self {
            success: true,
            valid,
            errors,
            warnings,
            error_graph_paths: Vec::new(),
            warning_graph_paths: Vec::new(),
            message,
        }
    }

    fn parse_error(message: String) -> Self {
        Self {
            success: true,
            valid: false,
            errors: vec![message],
            warnings: Vec::new(),
            error_graph_paths: Vec::new(),
            warning_graph_paths: Vec::new(),
            message: "Graph validation failed: invalid workflow format".to_string(),
        }
    }

    fn valid(message: impl Into<String>) -> Self {
        Self {
            success: true,
            valid: true,
            errors: Vec::new(),
            warnings: Vec::new(),
            error_graph_paths: Vec::new(),
            warning_graph_paths: Vec::new(),
            message: message.into(),
        }
    }

    fn invalid(message: impl Into<String>, errors: Vec<String>) -> Self {
        Self {
            success: true,
            valid: false,
            errors,
            warnings: Vec::new(),
            error_graph_paths: Vec::new(),
            warning_graph_paths: Vec::new(),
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

/// Validate an execution graph JSON string with the same Rust validation path
/// used by the backend.
#[wasm_bindgen(js_name = validateExecutionGraphJson)]
pub fn validate_execution_graph_json(execution_graph_json: &str) -> String {
    let response = validate_execution_graph_json_impl(execution_graph_json);
    serde_json::to_string(&response).unwrap_or_else(|e| {
        json!({
            "success": false,
            "valid": false,
            "errors": [format!("Failed to serialize validation response: {}", e)],
            "warnings": [],
            "message": "Validation failed"
        })
        .to_string()
    })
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

/// Return statically compiled workflow step type metadata.
#[wasm_bindgen(js_name = getStepTypesJson)]
pub fn get_step_types_json() -> String {
    to_json_string(&json!({
        "step_types": step_types()
    }))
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

/// Return the JSON Schema metadata for a statically compiled workflow step type.
#[wasm_bindgen(js_name = getStepTypeSchemaJson)]
pub fn get_step_type_schema_json(step_type: &str) -> String {
    to_json_string(&runtara_dsl::spec::dsl_schema::get_step_type_schema(
        step_type,
    ))
}

/// Populate the in-WASM agent catalog from a JSON array of `AgentInfo`s.
/// The host page fetches this once at boot from `GET /api/runtime/agents`
/// and passes the response body in. Returns a small JSON object the host
/// can use to confirm success or surface parse errors.
#[wasm_bindgen(js_name = initAgentCatalog)]
pub fn init_agent_catalog(agents_json: &str) -> String {
    match runtara_dsl::agent_meta::AgentCatalog::from_json(agents_json) {
        Ok(catalog) => {
            let count = catalog.len();
            if let Ok(mut guard) = AGENT_CATALOG.write() {
                *guard = Some(Arc::new(catalog));
            }
            json!({ "success": true, "agentCount": count }).to_string()
        }
        Err(e) => json!({
            "success": false,
            "error": format!("Failed to parse agent catalog JSON: {}", e),
        })
        .to_string(),
    }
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
    let Ok(mut guard) = AGENT_CATALOG.write() else {
        return json!({ "success": false, "error": "The agent catalog is unavailable" })
            .to_string();
    };
    let mut catalog = match guard.as_deref() {
        Some(held) => held.clone(),
        None => runtara_dsl::agent_meta::AgentCatalog::partial(Vec::new()),
    };
    catalog.merge(agents);
    let agent_count = catalog.len();
    let capability_count: usize = catalog.agents().iter().map(|a| a.capabilities.len()).sum();
    let complete = !catalog.is_partial();
    *guard = Some(Arc::new(catalog));
    json!({
        "success": true,
        "agentCount": agent_count,
        "capabilityCount": capability_count,
        "complete": complete,
    })
    .to_string()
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

/// Return the cached agent metadata as JSON. Returns an empty list if the
/// host hasn't pushed a catalog yet.
#[wasm_bindgen(js_name = getAgentsJson)]
pub fn get_agents_json() -> String {
    to_json_string(&json!({
        "agents": cached_catalog().agents()
    }))
}

/// Return cached metadata for one agent.
#[wasm_bindgen(js_name = getAgentJson)]
pub fn get_agent_json(agent_id: &str) -> String {
    let catalog = cached_catalog();
    let agent = catalog
        .agents()
        .iter()
        .find(|a| a.id.eq_ignore_ascii_case(agent_id))
        .cloned();
    to_json_string(&agent)
}

/// Return cached capability metadata for one agent capability.
#[wasm_bindgen(js_name = getCapabilitySchemaJson)]
pub fn get_capability_schema_json(agent_id: &str, capability_id: &str) -> String {
    let catalog = cached_catalog();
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

fn validate_execution_graph_json_impl(execution_graph_json: &str) -> ValidationResponse {
    let graph = match serde_json::from_str::<Value>(execution_graph_json) {
        Ok(value) if value.is_object() => value,
        Ok(_) => {
            return ValidationResponse::parse_error(
                "Invalid graph format: graph must be a JSON object".to_string(),
            );
        }
        Err(e) => {
            return ValidationResponse::parse_error(format!("Failed to parse graph JSON: {}", e));
        }
    };

    let workflow = match serde_json::from_value::<runtara_dsl::Workflow>(json!({
        "executionGraph": graph
    })) {
        Ok(workflow) => workflow,
        Err(e) => {
            return ValidationResponse::parse_error(format!("Failed to parse graph: {}", e));
        }
    };

    let catalog = cached_catalog();
    let mut validation_result =
        runtara_workflows::validation::validate_workflow(&workflow.execution_graph, &catalog);
    // Dropped keys name their own path, so they sit at the root graph.
    validation_result
        .warnings
        .extend(runtara_workflows::ignored_fields::raw_definition_warnings(
            &graph,
        ));
    let errors = validation_result
        .errors
        .iter()
        .map(ToString::to_string)
        .collect();
    let warnings = validation_result
        .warnings
        .iter()
        .map(ToString::to_string)
        .collect();
    let error_graph_paths = (0..validation_result.errors.len())
        .map(|index| validation_result.error_graph_path(index).to_vec())
        .collect::<Vec<_>>();
    let warning_graph_paths = (0..validation_result.warnings.len())
        .map(|index| validation_result.warning_graph_path(index).to_vec())
        .collect::<Vec<_>>();

    let mut response = ValidationResponse::ok(errors, warnings);
    // Only worth sending when some finding sits in a nested body.
    if error_graph_paths
        .iter()
        .chain(&warning_graph_paths)
        .any(|path| !path.is_empty())
    {
        response.error_graph_paths = error_graph_paths;
        response.warning_graph_paths = warning_graph_paths;
    }
    response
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

fn step_types() -> Vec<StepTypeInfo> {
    let mut step_types = vec![StepTypeInfo {
        id: "Start".to_string(),
        name: "Start".to_string(),
        description: "Entry point - receives workflow inputs".to_string(),
        category: "control".to_string(),
    }];

    for meta in runtara_dsl::agent_meta::get_all_step_types() {
        step_types.push(StepTypeInfo {
            id: meta.id.to_string(),
            name: meta.display_name.to_string(),
            description: meta.description.to_string(),
            category: meta.category.to_string(),
        });
    }

    step_types.sort_by(|a, b| a.id.cmp(&b.id));
    step_types
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // Tests replace the process-global catalog. Serialize those mutations so
    // parallel test execution cannot make validation depend on test order.
    pub(crate) static CATALOG_TEST_LOCK: Mutex<()> = Mutex::new(());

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
    fn audit_07_browser_validator_reports_root_and_on_wait_identity_errors() {
        for nested in [false, true] {
            let bad = json!({"entryPoint":"finish", "steps":{"finish":{"id":"wrong","stepType":"Finish"}}});
            let graph = if nested {
                json!({"entryPoint":"wait", "steps":{"wait":{"id":"wait","stepType":"WaitForSignal","onWait":bad}}})
            } else {
                bad
            };
            let response = validate_execution_graph_json_impl(&graph.to_string());
            assert!(response.success);
            assert!(!response.valid);
            let message = response
                .errors
                .iter()
                .find(|error| error.contains("[E130]"))
                .expect("identity validation must reach the browser");
            assert!(message.contains("finish"));
            assert!(message.contains("wrong"));
            assert!(message.contains(if nested {
                "/steps/wait/onWait"
            } else {
                "<root>"
            }));
        }
    }

    #[test]
    fn browser_validator_rejects_an_on_wait_step_sharing_a_checkpointing_id() {
        let call = json!({"id":"call","stepType":"Agent","agentId":"testkit","capabilityId":"random-double","inputMapping":{}});
        let response = validate_execution_graph_json_impl(&json!({"entryPoint":"wait", "steps":{
            "wait":{"id":"wait","stepType":"WaitForSignal","onWait":{"entryPoint":"call","steps":{"call":call.clone()}}},
            "call":call
        },"executionPlan":[{"fromStep":"wait","toStep":"call"}]}).to_string());
        assert!(response.success);
        assert!(!response.valid);
        assert!(
            response.errors.iter().any(|error| error.contains("[E152]")),
            "{:?}",
            response.errors
        );
    }

    #[test]
    fn audit_07_browser_validator_accepts_matching_scoped_ids() {
        let finish = json!({"id":"finish","stepType":"Finish"});
        let response = validate_execution_graph_json_impl(&json!({"entryPoint":"wait", "steps":{
            "wait":{"id":"wait","stepType":"WaitForSignal","onWait":{"entryPoint":"finish","steps":{"finish":finish.clone()}}},
            "finish":finish
        },"executionPlan":[{"fromStep":"wait","toStep":"finish"}]}).to_string());
        assert!(response.success);
        assert!(response.valid, "{:?}", response.errors);
    }

    fn timeout_graph() -> Value {
        json!({"entryPoint":"call", "steps":{
            "call":{"id":"call","stepType":"Agent","agentId":"http","capabilityId":"http-request",
                "inputMapping":{"url":{"valueType":"immediate","value":"https://fixture.invalid"}}},
            "embed":{"id":"embed","stepType":"EmbedWorkflow","childWorkflowId":"child","childVersion":"latest"},
            "finish":{"id":"finish","stepType":"Finish"}},
            "executionPlan":[{"fromStep":"call","toStep":"embed"},{"fromStep":"embed","toStep":"finish"}]})
    }

    #[test]
    fn browser_validator_accepts_cooperative_agent_and_embed_timeouts() {
        let _guard = CATALOG_TEST_LOCK.lock().unwrap();
        let init: Value = serde_json::from_str(&init_agent_catalog(SAMPLE_CATALOG_JSON)).unwrap();
        assert_eq!(init["success"], true);
        for budget in [None, Some(0), Some(1), Some(u64::MAX)] {
            let mut graph = timeout_graph();
            if let Some(budget) = budget {
                for step in ["call", "embed"] {
                    graph["steps"][step]["timeout"] = budget.into();
                }
            }
            let result: Value =
                serde_json::from_str(&validate_execution_graph_json(&graph.to_string())).unwrap();
            assert_eq!(result["success"], true, "{budget:?}: {result}");
            assert_eq!(result["valid"], true, "{budget:?}: {result}");
        }
    }

    #[test]
    fn browser_validator_rejects_malformed_cooperative_timeouts() {
        let _guard = CATALOG_TEST_LOCK.lock().unwrap();
        let init: Value = serde_json::from_str(&init_agent_catalog(SAMPLE_CATALOG_JSON)).unwrap();
        assert_eq!(init["success"], true);
        for step in ["call", "embed"] {
            for invalid in ["-1", "1.5", "18446744073709551616", "\"1000\""] {
                let mut graph = timeout_graph();
                graph["steps"][step]["timeout"] = serde_json::from_str(invalid).unwrap();
                let result: Value =
                    serde_json::from_str(&validate_execution_graph_json(&graph.to_string()))
                        .unwrap();
                assert_eq!(result["success"], true, "{step}/{invalid}: {result}");
                assert_eq!(result["valid"], false, "{step}/{invalid}: {result}");
                assert!(
                    result["errors"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|error| error
                            .as_str()
                            .is_some_and(|message| message.contains("expected u64"))),
                    "{step}/{invalid}: {result}"
                );
            }
        }
    }

    #[test]
    fn reports_the_body_of_each_finding_for_shared_step_ids() {
        // Splits a and b both hold an `iter_finish`; only b's is unwired.
        let split = |id: &str, wired: bool| {
            json!({
                "id": id,
                "stepType": "Split",
                "config": { "value": { "valueType": "reference", "value": "data.rows" } },
                "subgraph": {
                    "entryPoint": "log",
                    "steps": {
                        "log": { "id": "log", "stepType": "Log", "message": "x" },
                        "iter_finish": { "id": "iter_finish", "stepType": "Finish" }
                    },
                    "executionPlan": if wired {
                        json!([{ "fromStep": "log", "toStep": "iter_finish", "label": "next" }])
                    } else {
                        json!([])
                    }
                }
            })
        };
        let graph = json!({
            "name": "paths",
            "entryPoint": "a",
            "inputSchema": { "rows": { "type": "array" } },
            "steps": {
                "a": split("a", true),
                "b": split("b", false),
                "finish": { "id": "finish", "stepType": "Finish" }
            },
            "executionPlan": [
                { "fromStep": "a", "toStep": "b", "label": "next" },
                { "fromStep": "b", "toStep": "finish", "label": "next" }
            ]
        });

        let result: Value =
            serde_json::from_str(&validate_execution_graph_json(&graph.to_string())).unwrap();

        let errors = result["errors"].as_array().unwrap();
        let paths = result["errorGraphPaths"].as_array().unwrap();
        assert_eq!(errors.len(), paths.len(), "{result}");
        let unreachable = errors
            .iter()
            .position(|error| error.as_str().is_some_and(|m| m.starts_with("[E003]")))
            .expect("E003 for b's iter_finish");
        assert_eq!(paths[unreachable], json!(["b"]), "{result}");
    }

    #[test]
    fn validates_empty_graph_with_backend_validator() {
        let response = validate_execution_graph_json_impl("{}");

        assert!(response.success);
        assert!(!response.valid);
        assert!(!response.errors.is_empty());
    }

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
    fn surfaces_template_reference_warnings_from_backend_validator() {
        let response = validate_execution_graph_json_impl(
            r#"{
                "steps": {
                    "finish": {
                        "stepType": "Finish",
                        "id": "finish",
                        "inputMapping": {
                            "summary": {
                                "valueType": "template",
                                "value": "{{ steps.missing_archive.outputs.file }}"
                            }
                        }
                    }
                },
                "entryPoint": "finish"
            }"#,
        );

        assert!(response.success);
        assert!(response.valid);
        assert!(response.errors.is_empty());
        assert!(
            response.warnings.iter().any(|warning| {
                warning.contains("[W052]") && warning.contains("missing_archive")
            }),
            "{:?}",
            response.warnings
        );
    }

    #[test]
    fn surfaces_ignored_field_warnings() {
        let response = validate_execution_graph_json_impl(
            r#"{
                "inputSchema": {"name": {"type": "string", "requird": true}},
                "steps": {"finish": {"stepType": "Finish", "id": "finish"}},
                "entryPoint": "finish"
            }"#,
        );

        assert!(response.valid, "{:?}", response.errors);
        assert!(
            response
                .warnings
                .iter()
                .any(|warning| warning.contains("[W086] 'inputSchema.name.requird'")),
            "{:?}",
            response.warnings
        );
    }

    #[test]
    fn surfaces_state_schema_warnings_from_backend_validator() {
        let response = validate_execution_graph_json_impl(
            r#"{
                "steps": {
                    "finish": { "stepType": "Finish", "id": "finish" }
                },
                "entryPoint": "finish",
                "stateSchema": {
                    "amount": { "type": "number", "label": "Amount", "format": "currency" },
                    "stage": { "type": "string", "label": "Stage", "required": true }
                }
            }"#,
        );

        assert!(response.success);
        assert!(response.valid);
        assert!(response.errors.is_empty());
        assert_eq!(
            response
                .warnings
                .iter()
                .filter(|warning| warning.contains("[W081]"))
                .count(),
            1,
            "{:?}",
            response.warnings
        );
        assert!(
            response
                .warnings
                .iter()
                .any(|warning| warning.contains("[W081]") && warning.contains("'stage'")),
            "{:?}",
            response.warnings
        );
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

    #[test]
    fn rejects_finish_output_without_name_from_backend_validator() {
        let response = validate_execution_graph_json_impl(
            r#"{
                "steps": {
                    "finish": {
                        "stepType": "Finish",
                        "id": "finish",
                        "inputMapping": {
                            "": {
                                "valueType": "reference",
                                "value": "data.orderId"
                            }
                        }
                    }
                },
                "entryPoint": "finish"
            }"#,
        );

        assert!(response.success);
        assert!(!response.valid);
        assert!(
            response.errors.iter().any(|error| {
                error.contains("[E117]") && error.contains("has an output with no name")
            }),
            "{:?}",
            response.errors
        );
    }

    #[test]
    fn rejects_finish_output_without_source_from_backend_validator() {
        let response = validate_execution_graph_json_impl(
            r#"{
                "steps": {
                    "finish": {
                        "stepType": "Finish",
                        "id": "finish",
                        "inputMapping": {
                            "orderId": {
                                "valueType": "reference",
                                "value": " "
                            }
                        }
                    }
                },
                "entryPoint": "finish"
            }"#,
        );

        assert!(response.success);
        assert!(!response.valid);
        assert!(
            response
                .errors
                .iter()
                .any(|error| { error.contains("[E118]") && error.contains("orderId") }),
            "{:?}",
            response.errors
        );
    }

    #[test]
    fn rejects_finish_output_without_immediate_source_from_backend_validator() {
        let response = validate_execution_graph_json_impl(
            r#"{
                "steps": {
                    "finish": {
                        "stepType": "Finish",
                        "id": "finish",
                        "inputMapping": {
                            "status": {
                                "valueType": "immediate",
                                "value": ""
                            }
                        }
                    }
                },
                "entryPoint": "finish"
            }"#,
        );

        assert!(response.success);
        assert!(!response.valid);
        assert!(
            response
                .errors
                .iter()
                .any(|error| { error.contains("[E118]") && error.contains("status") }),
            "{:?}",
            response.errors
        );
    }

    #[test]
    fn rejects_connection_required_agent_without_connection_id() {
        let _guard = CATALOG_TEST_LOCK.lock().unwrap();
        let init_response: Value =
            serde_json::from_str(&init_agent_catalog(OBJECT_MODEL_CATALOG_JSON)).unwrap();
        assert_eq!(init_response["success"], true);

        let response = validate_execution_graph_json_impl(
            r#"{
                "steps": {
                    "query": {
                        "stepType": "Agent",
                        "id": "query",
                        "agentId": "object_model",
                        "capabilityId": "query-instances",
                        "inputMapping": {
                            "schema_name": {
                                "valueType": "immediate",
                                "value": "Product"
                            }
                        }
                    }
                },
                "entryPoint": "query"
            }"#,
        );

        assert!(response.success);
        assert!(!response.valid);
        assert!(
            response.errors.iter().any(|error| {
                error.contains("[E026]") && error.contains("requires connection_id")
            }),
            "{:?}",
            response.errors
        );
    }

    /// The browser catalog keeps `suspends`, so the single-graph
    /// operation-scoped rules run in the editor exactly as on save.
    #[test]
    fn runs_operation_scoped_rules_against_the_pushed_catalog() {
        let _guard = CATALOG_TEST_LOCK.lock().unwrap();
        let catalog = r#"[{
            "id": "control", "name": "Control", "description": "Coordinate runs",
            "hasSideEffects": true, "supportsConnections": false, "integrationIds": [],
            "capabilities": [
                {"id": "get", "name": "Get", "inputType": "GetInput", "inputs": [],
                 "output": {"type": "object"}, "hasSideEffects": false,
                 "isIdempotent": true, "rateLimited": false}
            ]
        }, {
            "id": "waiter", "name": "Waiter", "description": "Long-polls",
            "hasSideEffects": false, "supportsConnections": false, "integrationIds": [],
            "capabilities": [
                {"id": "pause", "name": "Pause", "inputType": "PauseInput", "inputs": [],
                 "output": {"type": "object"}, "hasSideEffects": false,
                 "isIdempotent": true, "rateLimited": false, "suspends": true}
            ]
        }]"#;
        let init_response: Value = serde_json::from_str(&init_agent_catalog(catalog)).unwrap();
        assert_eq!(init_response["success"], true);
        let pause: Value = serde_json::from_str(&get_capability_schema_json("waiter", "pause"))
            .expect("capability JSON");
        assert_eq!(pause["suspends"], true);

        let response = validate_execution_graph_json_impl(
            r#"{
                "steps": {
                    "pause": {"stepType": "Agent", "id": "pause", "agentId": "waiter",
                        "capabilityId": "pause", "maxRetries": 0},
                    "signal": {"stepType": "WaitForSignal", "id": "signal", "onWait": {
                        "entryPoint": "get",
                        "steps": {"get": {"stepType": "Agent", "id": "get",
                            "agentId": "control", "capabilityId": "get"}}}}
                },
                "entryPoint": "pause",
                "executionPlan": [{"fromStep": "pause", "toStep": "signal"}]
            }"#,
        );
        assert!(response.success);
        assert!(!response.valid);
        for code in ["[E029]", "[E132]"] {
            assert!(
                response.errors.iter().any(|error| error.starts_with(code)),
                "{code}: {:?}",
                response.errors
            );
        }
    }

    #[test]
    fn returns_static_step_type_metadata() {
        let value: Value = serde_json::from_str(&get_step_types_json()).unwrap();
        let step_types = value["step_types"].as_array().unwrap();

        assert!(step_types.iter().any(|step| step["id"] == "Start"));
        assert!(step_types.iter().any(|step| step["id"] == "Agent"));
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

    const OBJECT_MODEL_CATALOG_JSON: &str = r#"[
        {
            "id": "object-model",
            "name": "Object Model",
            "description": "Query typed business objects",
            "hasSideEffects": false,
            "supportsConnections": true,
            "integrationIds": ["postgres"],
            "capabilities": [
                {
                    "id": "query-instances",
                    "name": "Query Instances",
                    "inputType": "QueryInstancesInput",
                    "inputs": [
                        {"name": "schema_name", "type": "string", "required": true}
                    ],
                    "output": {"type": "QueryInstancesOutput"},
                    "hasSideEffects": false,
                    "isIdempotent": true,
                    "rateLimited": false
                }
            ]
        }
    ]"#;

    #[test]
    fn init_then_returns_pushed_agent_metadata() {
        let _guard = CATALOG_TEST_LOCK.lock().unwrap();
        let init_resp: Value = serde_json::from_str(&init_agent_catalog(SAMPLE_CATALOG_JSON))
            .expect("init response is JSON");
        assert_eq!(init_resp["success"], true);
        assert_eq!(init_resp["agentCount"], 1);
        assert!(agent_catalog_loaded());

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
        let _guard = CATALOG_TEST_LOCK.lock().unwrap();
        let init_resp: Value = serde_json::from_str(&init_agent_catalog(SAMPLE_CATALOG_JSON))
            .expect("init response is JSON");
        assert_eq!(init_resp["success"], true);

        let value: Value =
            serde_json::from_str(&get_capability_schema_json("http", "http-request")).unwrap();
        assert_eq!(value["id"], "http-request");
        assert!(value["inputs"].is_array());
    }

    fn clear_agent_catalog() {
        *AGENT_CATALOG.write().unwrap() = None;
    }

    /// Two steps: one of `http`'s `http-request` without its required `url`,
    /// and one of an agent named `agent_id` and capability `capability_id`.
    fn graph_with(agent_id: &str, capability_id: &str) -> String {
        json!({
            "steps": {
                "fetch": {
                    "stepType": "Agent",
                    "id": "fetch",
                    "agentId": "http",
                    "capabilityId": "http-request",
                    "connectionId": "conn",
                    "inputMapping": {}
                },
                "other": {
                    "stepType": "Agent",
                    "id": "other",
                    "agentId": agent_id,
                    "capabilityId": capability_id,
                    "inputMapping": {}
                }
            },
            "entryPoint": "fetch",
            "executionPlan": [{"fromStep": "fetch", "toStep": "other"}]
        })
        .to_string()
    }

    fn unknown(response: &ValidationResponse) -> Vec<&String> {
        response
            .errors
            .iter()
            .filter(|e| e.contains("[E020]") || e.contains("[E021]"))
            .collect()
    }

    fn misses_url(response: &ValidationResponse) -> bool {
        response
            .errors
            .iter()
            .any(|e| e.contains("fetch") && e.contains("url"))
    }

    /// A catalog pushed whole reports an agent or capability it does not
    /// have, as the server does.
    #[test]
    fn a_complete_catalog_reports_unknown_agents_and_capabilities() {
        let _guard = CATALOG_TEST_LOCK.lock().unwrap();
        init_agent_catalog(SAMPLE_CATALOG_JSON);
        assert!(agent_catalog_complete());

        let response = validate_execution_graph_json_impl(&graph_with("xero", "create-invoice"));
        assert_eq!(unknown(&response).len(), 1, "{:?}", response.errors);
        assert!(unknown(&response)[0].contains("xero"));
        assert!(misses_url(&response), "{:?}", response.errors);

        let response = validate_execution_graph_json_impl(&graph_with("http", "not-loaded"));
        assert_eq!(unknown(&response).len(), 1, "{:?}", response.errors);
        assert!(unknown(&response)[0].contains("not-loaded"));
    }

    /// A catalog made of the capabilities a workflow uses treats the others
    /// as not loaded yet: no unknown agent or capability, and nothing checked
    /// of the steps using them; the loaded ones are checked as before.
    #[test]
    fn a_partial_catalog_treats_what_it_does_not_hold_as_unknown_yet() {
        let _guard = CATALOG_TEST_LOCK.lock().unwrap();
        clear_agent_catalog();
        assert!(!agent_catalog_loaded());
        // The answer of POST /api/runtime/capabilities/schemas, as it is.
        let answer = format!(r#"{{"agents": {SAMPLE_CATALOG_JSON}, "notFound": []}}"#);
        let added: Value = serde_json::from_str(&add_agent_capabilities(&answer)).unwrap();
        assert_eq!(added["success"], true, "{added}");
        assert_eq!(added["agentCount"], 1);
        assert_eq!(added["capabilityCount"], 1);
        assert_eq!(added["complete"], false);
        assert!(agent_catalog_loaded());
        assert!(!agent_catalog_complete());

        for (agent, capability) in [("xero", "create-invoice"), ("http", "not-loaded")] {
            let response = validate_execution_graph_json_impl(&graph_with(agent, capability));
            assert!(unknown(&response).is_empty(), "{:?}", response.errors);
            assert!(misses_url(&response), "{:?}", response.errors);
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
        let added: Value = serde_json::from_str(&add_agent_capabilities(more)).unwrap();
        assert_eq!(added["agentCount"], 2);
        let response = validate_execution_graph_json_impl(&graph_with("xero", "create-invoice"));
        assert!(
            response
                .errors
                .iter()
                .any(|e| e.contains("other") && e.contains("contact")),
            "{:?}",
            response.errors
        );
        let capability: Value =
            serde_json::from_str(&get_capability_schema_json("xero", "create-invoice")).unwrap();
        assert_eq!(capability["id"], "create-invoice");
        assert_eq!(
            serde_json::from_str::<Value>(&get_capability_schema_json("xero", "other")).unwrap(),
            Value::Null
        );
        clear_agent_catalog();
    }

    /// Capabilities added to a complete catalog join it, and it stays
    /// complete.
    #[test]
    fn capabilities_added_to_a_complete_catalog_keep_it_complete() {
        let _guard = CATALOG_TEST_LOCK.lock().unwrap();
        init_agent_catalog(SAMPLE_CATALOG_JSON);
        let more = r#"[{
            "id": "http", "name": "HTTP", "description": "HTTP requests",
            "hasSideEffects": true, "supportsConnections": true, "integrationIds": ["http_bearer"],
            "capabilities": [{
                "id": "graphql", "name": "graphql", "inputType": "In", "inputs": [],
                "output": {"type": "object"},
                "hasSideEffects": true, "isIdempotent": false, "rateLimited": false
            }]
        }]"#;
        let added: Value = serde_json::from_str(&add_agent_capabilities(more)).unwrap();
        assert_eq!(added["complete"], true, "{added}");
        assert_eq!(added["capabilityCount"], 2);
        assert!(agent_catalog_complete());
        let response = validate_execution_graph_json_impl(&graph_with("http", "not-loaded"));
        assert_eq!(unknown(&response).len(), 1, "{:?}", response.errors);
    }

    #[test]
    fn add_agent_capabilities_with_invalid_json_reports_error() {
        let _guard = CATALOG_TEST_LOCK.lock().unwrap();
        let resp: Value = serde_json::from_str(&add_agent_capabilities("{")).unwrap();
        assert_eq!(resp["success"], false);
    }

    #[test]
    fn init_with_invalid_json_reports_error() {
        let _guard = CATALOG_TEST_LOCK.lock().unwrap();
        let resp: Value = serde_json::from_str(&init_agent_catalog("not-json"))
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

//! Odoo integration agent — WebAssembly component.
//!
//! Any Odoo model through Odoo's External JSON-2 API (Odoo 19 and later):
//! each capability is one `POST /json/2/<model>/<method>` with the method's
//! arguments named in a JSON body. Odoo has no static spec of its models
//! (they are each database's, as its installed modules make them), so the
//! capabilities are the ORM's generic methods, and `call-method` any public
//! method of a model (a business action such as `action_confirm`).
//!
//! Routing model: `runtara-http` invokes the typed outbound host service.
//! The connection (`odoo_api_key`) names the instance and its database; seal
//! attaches the API key. Ordinary component instances never receive secrets.
#![allow(clippy::result_large_err)]

pub use runtara_agent_kit::{AgentError, RawConnection};
use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::time::Duration;

const INTEGRATION: &str = "odoo";

// ============================================================================
// Shared helpers
// ============================================================================

fn require_connection(connection: Option<&RawConnection>) -> Result<&RawConnection, AgentError> {
    connection.ok_or_else(|| {
        AgentError::permanent("ODOO_MISSING_CONNECTION", "An Odoo connection is required")
            .with_attr("integration", INTEGRATION)
    })
}

/// A model's technical name (`res.partner`): what Odoo names models.
fn check_model(model: &str) -> Result<(), AgentError> {
    let valid = !model.is_empty()
        && model.len() <= 128
        && model
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'.')
        && !model.starts_with('.')
        && !model.ends_with('.')
        && !model.contains("..");
    if valid {
        Ok(())
    } else {
        Err(AgentError::permanent(
            "ODOO_INVALID_MODEL",
            format!("`{model}` is no Odoo model name"),
        )
        .with_attr("integration", INTEGRATION))
    }
}

/// A public method's name (`action_confirm`): Odoo refuses private ones
/// (`_…`) from outside anyway.
fn check_method(method: &str) -> Result<(), AgentError> {
    let valid = !method.is_empty()
        && method.len() <= 128
        && !method.starts_with('_')
        && method
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if valid {
        Ok(())
    } else {
        Err(AgentError::permanent(
            "ODOO_INVALID_METHOD",
            format!("`{method}` is no public Odoo method name"),
        )
        .with_attr("integration", INTEGRATION))
    }
}

/// The body of a call: `arguments`, with `ids` and `context` when given.
fn body(ids: Option<&[i64]>, context: Option<&Value>, arguments: Map<String, Value>) -> Value {
    let mut body = arguments;
    if let Some(ids) = ids {
        body.insert("ids".into(), json!(ids));
    }
    if let Some(context) = context.filter(|context| !context.is_null()) {
        body.insert("context".into(), context.clone());
    }
    Value::Object(body)
}

/// Calls `method` of `model` with `body`: its return value.
async fn call(
    connection: &RawConnection,
    model: &str,
    method: &str,
    body: Value,
) -> Result<Value, AgentError> {
    check_model(model)?;
    check_method(method)?;
    let path = format!("/{model}/{method}");
    let bytes = serde_json::to_vec(&body).map_err(|e| {
        AgentError::permanent("ODOO_SERIALIZATION_ERROR", e.to_string())
            .with_attr("integration", INTEGRATION)
    })?;
    let response = runtara_http::HttpClient::with_timeout(Duration::from_secs(60))
        .request("POST", &path)
        .header("Content-Type", "application/json; charset=utf-8")
        .connection_id(&connection.connection_id)
        .body_bytes(&bytes)
        .call_agent_async()
        .await
        .map_err(|e| {
            AgentError::transient("ODOO_NETWORK_ERROR", format!("Odoo {model}.{method}: {e}"))
                .with_attr("integration", INTEGRATION)
        })?;
    if (200..300).contains(&response.status) {
        return serde_json::from_slice(&response.body).map_err(|e| {
            AgentError::permanent(
                "ODOO_RESPONSE_PARSE_ERROR",
                format!("Odoo {model}.{method} answered no JSON: {e}"),
            )
            .with_attr("integration", INTEGRATION)
        });
    }
    let error: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
    Err(odoo_error(
        response.status,
        error["name"].as_str().unwrap_or_default(),
        error["message"].as_str().unwrap_or_default(),
        response
            .headers
            .get("retry-after")
            .and_then(|value| value.parse::<u64>().ok()),
    )
    .with_attr("model", model)
    .with_attr("method", method))
}

/// What Odoo's error (its status, and the exception's `name` and `message`)
/// means to a workflow.
fn odoo_error(status: u16, name: &str, message: &str, retry_after_s: Option<u64>) -> AgentError {
    let message = truncate(if message.is_empty() { name } else { message }, 512);
    let exception = name.rsplit('.').next().unwrap_or_default();
    let error = match (status, exception) {
        (401, _) => AgentError::permanent(
            "ODOO_INVALID_API_KEY",
            format!("Odoo refused the API key (it may have expired): {message}"),
        ),
        (403, _) | (_, "AccessError") | (_, "AccessDenied") => {
            AgentError::permanent("ODOO_ACCESS_DENIED", message)
        }
        (_, "MissingError") => AgentError::permanent("ODOO_RECORD_NOT_FOUND", message),
        (_, "ValidationError") | (_, "UserError") | (_, "RedirectWarning") => {
            AgentError::permanent("ODOO_VALIDATION_ERROR", message)
        }
        (404, _) => AgentError::permanent("ODOO_NOT_FOUND", message),
        (429, _) => {
            let error = AgentError::transient("ODOO_RATE_LIMITED", message);
            match retry_after_s {
                Some(seconds) => error.with_retry_after_ms(seconds * 1000),
                None => error,
            }
        }
        (500..=599, _) => AgentError::transient("ODOO_SERVER_ERROR", message),
        _ => AgentError::permanent("ODOO_REQUEST_FAILED", message),
    };
    error
        .with_attr("integration", INTEGRATION)
        .with_attr("status_code", status.to_string())
        .with_attr("odoo_exception", name)
}

fn truncate(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

fn ids_of(value: Value) -> Vec<i64> {
    match value {
        Value::Array(ids) => ids.iter().filter_map(Value::as_i64).collect(),
        Value::Number(id) => id.as_i64().into_iter().collect(),
        _ => Vec::new(),
    }
}

// ============================================================================
// Search and read
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Odoo Search Read Input")]
pub struct SearchReadInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Model",
        description = "The model's technical name",
        example = "res.partner"
    )]
    pub model: String,

    #[field(
        display_name = "Domain",
        description = "Which records: an Odoo domain, a list of [field, operator, value] conditions",
        example = r#"[["is_company", "=", true]]"#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<Value>,

    #[field(
        display_name = "Fields",
        description = "The fields to read; all readable fields when empty",
        example = r#"["name", "email"]"#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<String>>,

    #[field(
        display_name = "Limit",
        description = "At most this many records",
        example = "80"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,

    #[field(
        display_name = "Offset",
        description = "Records to skip first",
        example = "0"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,

    #[field(
        display_name = "Order",
        description = "Sort order, as Odoo writes it",
        example = "name asc"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<String>,

    #[field(
        display_name = "Context",
        description = "Odoo context, such as the language",
        example = r#"{"lang": "en_US"}"#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Value>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Odoo Records")]
pub struct RecordsOutput {
    #[field(
        display_name = "Records",
        description = "The records, each with its id and the fields read"
    )]
    pub records: Vec<Value>,
}

#[capability(
    id = "search-read",
    module = "odoo",
    display_name = "Search and Read Records",
    description = "Find records of a model by a domain and read their fields"
)]
pub async fn search_read(input: SearchReadInput) -> Result<RecordsOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    let mut arguments = Map::new();
    arguments.insert("domain".into(), input.domain.unwrap_or_else(|| json!([])));
    if let Some(fields) = input.fields {
        arguments.insert("fields".into(), json!(fields));
    }
    for (name, value) in [("limit", input.limit), ("offset", input.offset)] {
        if let Some(value) = value {
            arguments.insert(name.into(), json!(value));
        }
    }
    if let Some(order) = input.order {
        arguments.insert("order".into(), json!(order));
    }
    let records = call(
        connection,
        &input.model,
        "search_read",
        body(None, input.context.as_ref(), arguments),
    )
    .await?;
    Ok(RecordsOutput {
        records: records.as_array().cloned().unwrap_or_default(),
    })
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Odoo Search Count Input")]
pub struct SearchCountInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Model",
        description = "The model's technical name",
        example = "sale.order"
    )]
    pub model: String,

    #[field(
        display_name = "Domain",
        description = "Which records: an Odoo domain",
        example = r#"[["state", "=", "sale"]]"#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<Value>,

    #[field(display_name = "Context", description = "Odoo context")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Value>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Odoo Count")]
pub struct CountOutput {
    #[field(display_name = "Count", description = "How many records match")]
    pub count: u64,
}

#[capability(
    id = "search-count",
    module = "odoo",
    display_name = "Count Records",
    description = "Count the records of a model a domain matches"
)]
pub async fn search_count(input: SearchCountInput) -> Result<CountOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    let mut arguments = Map::new();
    arguments.insert("domain".into(), input.domain.unwrap_or_else(|| json!([])));
    let count = call(
        connection,
        &input.model,
        "search_count",
        body(None, input.context.as_ref(), arguments),
    )
    .await?;
    Ok(CountOutput {
        count: count.as_u64().unwrap_or(0),
    })
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Odoo Read Input")]
pub struct ReadInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Model",
        description = "The model's technical name",
        example = "res.partner"
    )]
    pub model: String,

    #[field(
        display_name = "IDs",
        description = "The records' ids",
        example = "[7, 8]"
    )]
    pub ids: Vec<i64>,

    #[field(
        display_name = "Fields",
        description = "The fields to read; all readable fields when empty",
        example = r#"["name", "email"]"#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<String>>,

    #[field(display_name = "Context", description = "Odoo context")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Value>,
}

#[capability(
    id = "read",
    summary = "Read the details of chosen records in your Odoo.",
    module = "odoo",
    display_name = "Read Records",
    description = "Read the fields of records by their ids"
)]
pub async fn read(input: ReadInput) -> Result<RecordsOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    let mut arguments = Map::new();
    if let Some(fields) = input.fields {
        arguments.insert("fields".into(), json!(fields));
    }
    let records = call(
        connection,
        &input.model,
        "read",
        body(Some(&input.ids), input.context.as_ref(), arguments),
    )
    .await?;
    Ok(RecordsOutput {
        records: records.as_array().cloned().unwrap_or_default(),
    })
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Odoo Fields Input")]
pub struct FieldsGetInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Model",
        description = "The model's technical name",
        example = "res.partner"
    )]
    pub model: String,

    #[field(
        display_name = "Attributes",
        description = "What to tell of each field; all when empty",
        example = r#"["string", "type", "required"]"#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attributes: Option<Vec<String>>,

    #[field(display_name = "Context", description = "Odoo context")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Value>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Odoo Fields")]
pub struct FieldsOutput {
    #[field(
        display_name = "Fields",
        description = "Each field of the model by name, with its attributes"
    )]
    pub fields: Value,
}

#[capability(
    id = "fields-get",
    module = "odoo",
    display_name = "Describe a Model",
    description = "The fields of a model, as this database has them"
)]
pub async fn fields_get(input: FieldsGetInput) -> Result<FieldsOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    let mut arguments = Map::new();
    if let Some(attributes) = input.attributes {
        arguments.insert("attributes".into(), json!(attributes));
    }
    let fields = call(
        connection,
        &input.model,
        "fields_get",
        body(None, input.context.as_ref(), arguments),
    )
    .await?;
    Ok(FieldsOutput { fields })
}

// ============================================================================
// Create, write, delete
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Odoo Create Input")]
pub struct CreateInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Model",
        description = "The model's technical name",
        example = "res.partner"
    )]
    pub model: String,

    #[field(
        display_name = "Records",
        description = "The records to create, each the values of its fields",
        example = r#"[{"name": "Acme", "is_company": true}]"#
    )]
    pub records: Vec<Value>,

    #[field(display_name = "Context", description = "Odoo context")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Value>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Odoo Created")]
pub struct CreatedOutput {
    #[field(
        display_name = "IDs",
        description = "The new records' ids, in the order given"
    )]
    pub ids: Vec<i64>,
}

#[capability(
    id = "create",
    module = "odoo",
    display_name = "Create Records",
    description = "Create records of a model",
    side_effects = true
)]
pub async fn create(input: CreateInput) -> Result<CreatedOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    let mut arguments = Map::new();
    arguments.insert("vals_list".into(), json!(input.records));
    let ids = call(
        connection,
        &input.model,
        "create",
        body(None, input.context.as_ref(), arguments),
    )
    .await?;
    Ok(CreatedOutput { ids: ids_of(ids) })
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Odoo Write Input")]
pub struct WriteInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Model",
        description = "The model's technical name",
        example = "res.partner"
    )]
    pub model: String,

    #[field(
        display_name = "IDs",
        description = "The records to change",
        example = "[7]"
    )]
    pub ids: Vec<i64>,

    #[field(
        display_name = "Values",
        description = "The fields to set, and their values, on every record",
        example = r#"{"phone": "+1 555 0100"}"#
    )]
    pub values: Value,

    #[field(display_name = "Context", description = "Odoo context")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Value>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Odoo Done")]
pub struct DoneOutput {
    #[field(display_name = "Done", description = "Whether Odoo did it")]
    pub done: bool,
}

#[capability(
    id = "write",
    module = "odoo",
    display_name = "Update Records",
    description = "Set fields of records",
    side_effects = true
)]
pub async fn write(input: WriteInput) -> Result<DoneOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    let mut arguments = Map::new();
    arguments.insert("vals".into(), input.values);
    let done = call(
        connection,
        &input.model,
        "write",
        body(Some(&input.ids), input.context.as_ref(), arguments),
    )
    .await?;
    Ok(DoneOutput {
        done: done.as_bool().unwrap_or(false),
    })
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Odoo Delete Input")]
pub struct UnlinkInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Model",
        description = "The model's technical name",
        example = "res.partner"
    )]
    pub model: String,

    #[field(
        display_name = "IDs",
        description = "The records to delete",
        example = "[7]"
    )]
    pub ids: Vec<i64>,

    #[field(display_name = "Context", description = "Odoo context")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Value>,
}

#[capability(
    id = "unlink",
    summary = "Delete chosen records from your Odoo.",
    module = "odoo",
    display_name = "Delete Records",
    description = "Delete records by their ids",
    side_effects = true
)]
pub async fn unlink(input: UnlinkInput) -> Result<DoneOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    let done = call(
        connection,
        &input.model,
        "unlink",
        body(Some(&input.ids), input.context.as_ref(), Map::new()),
    )
    .await?;
    Ok(DoneOutput {
        done: done.as_bool().unwrap_or(false),
    })
}

// ============================================================================
// Any method
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Odoo Call Method Input")]
pub struct CallMethodInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Model",
        description = "The model's technical name",
        example = "sale.order"
    )]
    pub model: String,

    #[field(
        display_name = "Method",
        description = "A public method of the model",
        example = "action_confirm"
    )]
    pub method: String,

    #[field(
        display_name = "IDs",
        description = "The records the method is called on; none for a model method",
        example = "[42]"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<i64>>,

    #[field(
        display_name = "Arguments",
        description = "The method's arguments, by name",
        example = r#"{}"#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Map<String, Value>>,

    #[field(display_name = "Context", description = "Odoo context")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Value>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Odoo Result")]
pub struct CallMethodOutput {
    #[field(display_name = "Result", description = "What the method returned")]
    pub result: Value,
}

#[capability(
    id = "call-method",
    summary = "Run a business action in Odoo, such as confirming an order.",
    module = "odoo",
    display_name = "Call a Method",
    description = "Call a public method of a model, such as a business action (action_confirm)",
    side_effects = true
)]
pub async fn call_method(input: CallMethodInput) -> Result<CallMethodOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    let result = call(
        connection,
        &input.model,
        &input.method,
        body(
            input.ids.as_deref(),
            input.context.as_ref(),
            input.arguments.unwrap_or_default(),
        ),
    )
    .await?;
    Ok(CallMethodOutput { result })
}

// ============================================================================
// AgentInfo assembler (host-only; the wasm binary doesn't need it)
// ============================================================================

#[cfg(not(target_arch = "wasm32"))]
pub fn agent_info() -> runtara_dsl::agent_meta::AgentInfo {
    use runtara_dsl::agent_meta::{
        AgentInfo, CapabilityMeta, InputTypeMeta, OutputTypeMeta, capability_to_api_with_types,
    };
    use std::collections::HashMap;

    let caps: &[&'static CapabilityMeta] = &[
        &__CAPABILITY_META_SEARCH_READ,
        &__CAPABILITY_META_SEARCH_COUNT,
        &__CAPABILITY_META_READ,
        &__CAPABILITY_META_FIELDS_GET,
        &__CAPABILITY_META_CREATE,
        &__CAPABILITY_META_WRITE,
        &__CAPABILITY_META_UNLINK,
        &__CAPABILITY_META_CALL_METHOD,
    ];
    let input_types: HashMap<&'static str, &'static InputTypeMeta> = [
        (
            "SearchReadInput",
            &__INPUT_META_SearchReadInput as &InputTypeMeta,
        ),
        ("SearchCountInput", &__INPUT_META_SearchCountInput),
        ("ReadInput", &__INPUT_META_ReadInput),
        ("FieldsGetInput", &__INPUT_META_FieldsGetInput),
        ("CreateInput", &__INPUT_META_CreateInput),
        ("WriteInput", &__INPUT_META_WriteInput),
        ("UnlinkInput", &__INPUT_META_UnlinkInput),
        ("CallMethodInput", &__INPUT_META_CallMethodInput),
    ]
    .into_iter()
    .collect();
    let output_types: HashMap<&'static str, &'static OutputTypeMeta> = [
        (
            "RecordsOutput",
            &__OUTPUT_META_RecordsOutput as &OutputTypeMeta,
        ),
        ("CountOutput", &__OUTPUT_META_CountOutput),
        ("FieldsOutput", &__OUTPUT_META_FieldsOutput),
        ("CreatedOutput", &__OUTPUT_META_CreatedOutput),
        ("DoneOutput", &__OUTPUT_META_DoneOutput),
        ("CallMethodOutput", &__OUTPUT_META_CallMethodOutput),
    ]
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
        id: "odoo".into(),
        name: "Odoo".into(),
        description: "Odoo 19+: any model through the External JSON-2 API: search, read, create, \
                      update, delete, describe, and call a model's methods"
            .into(),
        has_side_effects: true,
        supports_connections: true,
        integration_ids: vec!["odoo_api_key".to_string()],
        capabilities,
    }
}

// ============================================================================
// Wasm component plumbing
// ============================================================================

runtara_agent_macro::agent_component!(
    agent = "odoo",
    capabilities = [
        search_read,
        search_count,
        read,
        fields_get,
        create,
        write,
        unlink,
        call_method,
    ],
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_and_methods_are_checked_before_they_reach_the_path() {
        for model in ["res.partner", "sale.order.line", "x_custom_model"] {
            assert!(check_model(model).is_ok(), "{model}");
        }
        for model in [
            "",
            "Res.Partner",
            "res/partner",
            "../x",
            "res..partner",
            ".res",
        ] {
            assert!(check_model(model).is_err(), "{model}");
        }
        for method in ["search_read", "action_confirm"] {
            assert!(check_method(method).is_ok(), "{method}");
        }
        for method in ["", "_private", "read/../x", "Read"] {
            assert!(check_method(method).is_err(), "{method}");
        }
    }

    #[test]
    fn odoos_errors_mean_what_a_workflow_can_act_on() {
        let code = |status, name| odoo_error(status, name, "m", None).code;
        assert_eq!(
            code(401, "werkzeug.exceptions.Unauthorized"),
            "ODOO_INVALID_API_KEY"
        );
        assert_eq!(
            code(404, "odoo.exceptions.MissingError"),
            "ODOO_RECORD_NOT_FOUND"
        );
        assert_eq!(
            code(422, "odoo.exceptions.ValidationError"),
            "ODOO_VALIDATION_ERROR"
        );
        assert_eq!(
            code(403, "odoo.exceptions.AccessError"),
            "ODOO_ACCESS_DENIED"
        );
        assert_eq!(code(404, "werkzeug.exceptions.NotFound"), "ODOO_NOT_FOUND");
        assert_eq!(code(503, ""), "ODOO_SERVER_ERROR");
        assert_eq!(odoo_error(503, "", "m", None).category, "transient");
        assert_eq!(
            odoo_error(422, "odoo.exceptions.UserError", "m", None).category,
            "permanent"
        );
    }

    #[test]
    fn a_call_names_its_arguments() {
        let mut arguments = Map::new();
        arguments.insert("fields".into(), json!(["name"]));
        assert_eq!(
            body(Some(&[1, 2]), Some(&json!({"lang": "fr_FR"})), arguments),
            json!({"fields": ["name"], "ids": [1, 2], "context": {"lang": "fr_FR"}})
        );
        assert_eq!(body(None, None, Map::new()), json!({}));
    }

    #[test]
    fn the_capabilities_are_the_orms() {
        let ids: Vec<String> = agent_info()
            .capabilities
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(
            ids,
            [
                "search-read",
                "search-count",
                "read",
                "fields-get",
                "create",
                "write",
                "unlink",
                "call-method"
            ]
        );
    }
}

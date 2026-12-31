//! ERPNext (Frappe Framework) integration agent — WebAssembly component.
//!
//! Any DocType of an ERPNext or Frappe site through its REST API:
//! `/api/resource/<DocType>` to list, read, create, update and delete
//! documents, and `/api/method/<dotted.path>` for whitelisted methods (the
//! submit and cancel of a document, and ERPNext's own such as
//! `make_sales_invoice`). DocTypes are each site's (custom ones included),
//! so the capabilities take the DocType by name, as Odoo's take a model.
//!
//! Routing model: `runtara-http` invokes the typed outbound host service.
//! The connection (`erpnext_api_key`) names the site; seal attaches the API
//! key and secret. Ordinary component instances never receive secrets.
#![allow(clippy::result_large_err)]

pub use runtara_agent_kit::{AgentError, RawConnection};
use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::time::Duration;

const INTEGRATION: &str = "erpnext";

// ============================================================================
// Shared helpers
// ============================================================================

fn require_connection(connection: Option<&RawConnection>) -> Result<&RawConnection, AgentError> {
    connection.ok_or_else(|| {
        AgentError::permanent(
            "ERPNEXT_MISSING_CONNECTION",
            "An ERPNext connection is required",
        )
        .with_attr("integration", INTEGRATION)
    })
}

/// `text` as one path segment: everything but unreserved characters
/// percent-encoded, so a DocType's spaces and a name's slashes stay in it.
fn segment(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A DocType's name (`Sales Order`): letters, digits, spaces, `_` and `-`.
fn check_doctype(doctype: &str) -> Result<(), AgentError> {
    let valid = !doctype.trim().is_empty()
        && doctype.len() <= 140
        && doctype
            .chars()
            .all(|c| c.is_alphanumeric() || c == ' ' || c == '_' || c == '-');
    if valid {
        Ok(())
    } else {
        Err(AgentError::permanent(
            "ERPNEXT_INVALID_DOCTYPE",
            format!("`{doctype}` is no DocType name"),
        )
        .with_attr("integration", INTEGRATION))
    }
}

/// A whitelisted method's dotted path (`frappe.client.get_count`).
fn check_method(method: &str) -> Result<(), AgentError> {
    let valid = !method.is_empty()
        && method.len() <= 256
        && method.split('.').all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        });
    if valid {
        Ok(())
    } else {
        Err(AgentError::permanent(
            "ERPNEXT_INVALID_METHOD",
            format!("`{method}` is no dotted method path"),
        )
        .with_attr("integration", INTEGRATION))
    }
}

/// Sends a request to the site: its JSON answer.
async fn send(
    connection: &RawConnection,
    method: &str,
    path: &str,
    query: &[(&str, String)],
    body: Option<&Value>,
) -> Result<Value, AgentError> {
    let mut request = runtara_http::HttpClient::with_timeout(Duration::from_secs(60))
        .request(method, path)
        .header("Accept", "application/json")
        .connection_id(&connection.connection_id);
    for (name, value) in query {
        request = request.query(name, value);
    }
    if let Some(body) = body {
        let bytes = serde_json::to_vec(body).map_err(|e| {
            AgentError::permanent("ERPNEXT_SERIALIZATION_ERROR", e.to_string())
                .with_attr("integration", INTEGRATION)
        })?;
        request = request
            .header("Content-Type", "application/json")
            .body_bytes(&bytes);
    }
    let response = request.call_agent_async().await.map_err(|e| {
        AgentError::transient(
            "ERPNEXT_NETWORK_ERROR",
            format!("ERPNext {method} {path}: {e}"),
        )
        .with_attr("integration", INTEGRATION)
    })?;
    let answer: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
    if (200..300).contains(&response.status) {
        return Ok(answer);
    }
    Err(erpnext_error(
        response.status,
        &answer,
        response
            .headers
            .get("retry-after")
            .and_then(|value| value.parse::<u64>().ok()),
    )
    .with_attr("path", path))
}

/// The first message the site gave a person (`_server_messages`, a JSON
/// string of JSON strings), else its exception.
fn server_message(answer: &Value) -> Option<String> {
    let messages: Vec<String> = answer["_server_messages"]
        .as_str()
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or_default();
    messages
        .iter()
        .filter_map(|message| serde_json::from_str::<Value>(message).ok())
        .find_map(|message| message["message"].as_str().map(plain))
        .or_else(|| answer["exception"].as_str().map(str::to_owned))
        .or_else(|| answer["message"].as_str().map(str::to_owned))
}

/// `html` as plain text: the site's messages link the documents they name.
fn plain(html: &str) -> String {
    let mut text = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            c if !in_tag => text.push(c),
            _ => {}
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What the site's error (its status and `exc_type`) means to a workflow.
fn erpnext_error(status: u16, answer: &Value, retry_after_s: Option<u64>) -> AgentError {
    let exception = answer["exc_type"].as_str().unwrap_or_default();
    let message = truncate(
        &server_message(answer).unwrap_or_else(|| {
            if exception.is_empty() {
                format!("HTTP {status}")
            } else {
                exception.to_owned()
            }
        }),
        512,
    );
    let error = match (status, exception) {
        (401, _) | (_, "AuthenticationError") => AgentError::permanent(
            "ERPNEXT_INVALID_CREDENTIALS",
            format!("ERPNext refused the API key and secret: {message}"),
        ),
        (403, _) | (_, "PermissionError") => {
            AgentError::permanent("ERPNEXT_PERMISSION_DENIED", message)
        }
        (404, _) | (_, "DoesNotExistError") => AgentError::permanent("ERPNEXT_NOT_FOUND", message),
        (409, _) | (_, "DuplicateEntryError") => {
            AgentError::permanent("ERPNEXT_DUPLICATE", message)
        }
        (429, _) => {
            let error = AgentError::transient("ERPNEXT_RATE_LIMITED", message);
            match retry_after_s {
                Some(seconds) => error.with_retry_after_ms(seconds * 1000),
                None => error,
            }
        }
        (500..=599, _) => AgentError::transient("ERPNEXT_SERVER_ERROR", message),
        // 417 and the rest: the site refused what was asked (a mandatory
        // field, a closed fiscal year, a link to a submitted document).
        _ => AgentError::permanent("ERPNEXT_VALIDATION_ERROR", message),
    };
    error
        .with_attr("integration", INTEGRATION)
        .with_attr("status_code", status.to_string())
        .with_attr("exc_type", exception)
}

fn truncate(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

fn resource(doctype: &str) -> String {
    format!("/api/resource/{}", segment(doctype))
}

fn document(doctype: &str, name: &str) -> String {
    format!("/api/resource/{}/{}", segment(doctype), segment(name))
}

// ============================================================================
// List and read
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "ERPNext List Documents Input")]
pub struct ListDocumentsInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "DocType",
        description = "The DocType's name",
        example = "Sales Order"
    )]
    pub doctype: String,

    #[field(
        display_name = "Filters",
        description = "Which documents: [field, operator, value] conditions, all of which must hold",
        example = r#"[["customer", "=", "Acme"], ["docstatus", "=", 1]]"#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filters: Option<Value>,

    #[field(
        display_name = "Or Filters",
        description = "Conditions of which at least one must hold",
        example = r#"[["status", "=", "To Bill"], ["status", "=", "To Deliver and Bill"]]"#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub or_filters: Option<Value>,

    #[field(
        display_name = "Fields",
        description = "The fields to read; only `name` when empty",
        example = r#"["name", "customer", "grand_total", "status"]"#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<String>>,

    #[field(
        display_name = "Order By",
        description = "Sort order",
        example = "creation desc"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_by: Option<String>,

    #[field(
        display_name = "Limit",
        description = "At most this many documents (20 when empty)",
        example = "100"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,

    #[field(
        display_name = "Offset",
        description = "Documents to skip first",
        example = "0"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "ERPNext Documents")]
pub struct DocumentsOutput {
    #[field(
        display_name = "Documents",
        description = "The documents, with the fields read"
    )]
    pub documents: Vec<Value>,
}

/// The query of a list request.
fn list_query(input: &ListDocumentsInput) -> Vec<(&'static str, String)> {
    let mut query = Vec::new();
    for (name, value) in [
        ("filters", &input.filters),
        ("or_filters", &input.or_filters),
    ] {
        if let Some(value) = value.as_ref().filter(|value| !value.is_null()) {
            query.push((name, value.to_string()));
        }
    }
    if let Some(fields) = &input.fields {
        query.push(("fields", json!(fields).to_string()));
    }
    if let Some(order_by) = &input.order_by {
        query.push(("order_by", order_by.clone()));
    }
    if let Some(limit) = input.limit {
        query.push(("limit_page_length", limit.to_string()));
    }
    if let Some(offset) = input.offset {
        query.push(("limit_start", offset.to_string()));
    }
    query
}

#[capability(
    id = "list-documents",
    module = "erpnext",
    display_name = "List Documents",
    description = "Find documents of a DocType by filters and read their fields"
)]
pub async fn list_documents(input: ListDocumentsInput) -> Result<DocumentsOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_doctype(&input.doctype)?;
    let answer = send(
        connection,
        "GET",
        &resource(&input.doctype),
        &list_query(&input),
        None,
    )
    .await?;
    Ok(DocumentsOutput {
        documents: answer["data"].as_array().cloned().unwrap_or_default(),
    })
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "ERPNext Document Input")]
pub struct DocumentInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "DocType",
        description = "The DocType's name",
        example = "Sales Order"
    )]
    pub doctype: String,

    #[field(
        display_name = "Name",
        description = "The document's name",
        example = "SAL-ORD-2026-00001"
    )]
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "ERPNext Document")]
pub struct DocumentOutput {
    #[field(
        display_name = "Document",
        description = "The document, with its child tables"
    )]
    pub document: Value,
}

#[capability(
    id = "get-document",
    module = "erpnext",
    display_name = "Get a Document",
    description = "Read a document by its name, child tables included"
)]
pub async fn get_document(input: DocumentInput) -> Result<DocumentOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_doctype(&input.doctype)?;
    let answer = send(
        connection,
        "GET",
        &document(&input.doctype, &input.name),
        &[],
        None,
    )
    .await?;
    Ok(DocumentOutput {
        document: answer["data"].clone(),
    })
}

// ============================================================================
// Create, update, delete
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "ERPNext Create Document Input")]
pub struct CreateDocumentInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "DocType",
        description = "The DocType's name",
        example = "Sales Order"
    )]
    pub doctype: String,

    #[field(
        display_name = "Document",
        description = "The document's fields, child tables as lists of rows",
        example = r#"{"customer": "Acme", "delivery_date": "2026-12-31", "items": [{"item_code": "WIDGET", "qty": 4}]}"#
    )]
    pub document: Map<String, Value>,

    #[field(
        display_name = "Submit",
        description = "Submit the document as it is created (a submittable DocType's)",
        default = "false"
    )]
    #[serde(default)]
    pub submit: bool,
}

#[capability(
    id = "create-document",
    module = "erpnext",
    display_name = "Create a Document",
    description = "Create a document of a DocType, and submit it if asked",
    side_effects = true
)]
pub async fn create_document(input: CreateDocumentInput) -> Result<DocumentOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_doctype(&input.doctype)?;
    let mut body = input.document;
    if input.submit {
        body.insert("docstatus".into(), json!(1));
    }
    let answer = send(
        connection,
        "POST",
        &resource(&input.doctype),
        &[],
        Some(&Value::Object(body)),
    )
    .await?;
    Ok(DocumentOutput {
        document: answer["data"].clone(),
    })
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "ERPNext Update Document Input")]
pub struct UpdateDocumentInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "DocType",
        description = "The DocType's name",
        example = "Customer"
    )]
    pub doctype: String,

    #[field(
        display_name = "Name",
        description = "The document's name",
        example = "Acme"
    )]
    pub name: String,

    #[field(
        display_name = "Values",
        description = "The fields to set; others are left as they are",
        example = r#"{"customer_group": "Commercial"}"#
    )]
    pub values: Map<String, Value>,
}

#[capability(
    id = "update-document",
    module = "erpnext",
    display_name = "Update a Document",
    description = "Set fields of a document",
    side_effects = true
)]
pub async fn update_document(input: UpdateDocumentInput) -> Result<DocumentOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_doctype(&input.doctype)?;
    let answer = send(
        connection,
        "PUT",
        &document(&input.doctype, &input.name),
        &[],
        Some(&Value::Object(input.values)),
    )
    .await?;
    Ok(DocumentOutput {
        document: answer["data"].clone(),
    })
}

#[capability(
    id = "submit-document",
    module = "erpnext",
    display_name = "Submit a Document",
    description = "Submit a draft document (an order, an invoice, a payment)",
    side_effects = true
)]
pub async fn submit_document(input: DocumentInput) -> Result<DocumentOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_doctype(&input.doctype)?;
    let answer = send(
        connection,
        "PUT",
        &document(&input.doctype, &input.name),
        &[],
        Some(&json!({"docstatus": 1})),
    )
    .await?;
    Ok(DocumentOutput {
        document: answer["data"].clone(),
    })
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "ERPNext Done")]
pub struct DoneOutput {
    #[field(display_name = "Done", description = "Whether the site did it")]
    pub done: bool,
}

#[capability(
    id = "cancel-document",
    module = "erpnext",
    display_name = "Cancel a Document",
    description = "Cancel a submitted document",
    side_effects = true
)]
pub async fn cancel_document(input: DocumentInput) -> Result<DoneOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_doctype(&input.doctype)?;
    send(
        connection,
        "POST",
        "/api/method/frappe.client.cancel",
        &[],
        Some(&json!({"doctype": input.doctype, "name": input.name})),
    )
    .await?;
    Ok(DoneOutput { done: true })
}

#[capability(
    id = "delete-document",
    module = "erpnext",
    display_name = "Delete a Document",
    description = "Delete a draft or cancelled document",
    side_effects = true
)]
pub async fn delete_document(input: DocumentInput) -> Result<DoneOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_doctype(&input.doctype)?;
    send(
        connection,
        "DELETE",
        &document(&input.doctype, &input.name),
        &[],
        None,
    )
    .await?;
    Ok(DoneOutput { done: true })
}

// ============================================================================
// Any whitelisted method
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "ERPNext Call Method Input")]
pub struct CallMethodInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Method",
        description = "A whitelisted method's dotted path",
        example = "erpnext.selling.doctype.sales_order.sales_order.make_sales_invoice"
    )]
    pub method: String,

    #[field(
        display_name = "Arguments",
        description = "The method's arguments, by name",
        example = r#"{"source_name": "SAL-ORD-2026-00001"}"#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Map<String, Value>>,

    #[field(
        display_name = "Read Only",
        description = "Call with GET, for a method that changes nothing",
        default = "false"
    )]
    #[serde(default)]
    pub read_only: bool,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "ERPNext Result")]
pub struct CallMethodOutput {
    #[field(display_name = "Result", description = "What the method returned")]
    pub result: Value,
}

#[capability(
    id = "call-method",
    module = "erpnext",
    display_name = "Call a Method",
    description = "Call a whitelisted method, such as making an invoice from an order",
    side_effects = true
)]
pub async fn call_method(input: CallMethodInput) -> Result<CallMethodOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_method(&input.method)?;
    let path = format!("/api/method/{}", input.method);
    let arguments = input.arguments.unwrap_or_default();
    let answer = if input.read_only {
        let query: Vec<(&str, String)> = arguments
            .iter()
            .map(|(name, value)| {
                let value = match value {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                (name.as_str(), value)
            })
            .collect();
        send(connection, "GET", &path, &query, None).await?
    } else {
        send(
            connection,
            "POST",
            &path,
            &[],
            Some(&Value::Object(arguments)),
        )
        .await?
    };
    Ok(CallMethodOutput {
        result: answer.get("message").cloned().unwrap_or(answer),
    })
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
        &__CAPABILITY_META_LIST_DOCUMENTS,
        &__CAPABILITY_META_GET_DOCUMENT,
        &__CAPABILITY_META_CREATE_DOCUMENT,
        &__CAPABILITY_META_UPDATE_DOCUMENT,
        &__CAPABILITY_META_SUBMIT_DOCUMENT,
        &__CAPABILITY_META_CANCEL_DOCUMENT,
        &__CAPABILITY_META_DELETE_DOCUMENT,
        &__CAPABILITY_META_CALL_METHOD,
    ];
    let input_types: HashMap<&'static str, &'static InputTypeMeta> = [
        (
            "ListDocumentsInput",
            &__INPUT_META_ListDocumentsInput as &InputTypeMeta,
        ),
        ("DocumentInput", &__INPUT_META_DocumentInput),
        ("CreateDocumentInput", &__INPUT_META_CreateDocumentInput),
        ("UpdateDocumentInput", &__INPUT_META_UpdateDocumentInput),
        ("CallMethodInput", &__INPUT_META_CallMethodInput),
    ]
    .into_iter()
    .collect();
    let output_types: HashMap<&'static str, &'static OutputTypeMeta> = [
        (
            "DocumentsOutput",
            &__OUTPUT_META_DocumentsOutput as &OutputTypeMeta,
        ),
        ("DocumentOutput", &__OUTPUT_META_DocumentOutput),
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
        id: "erpnext".into(),
        name: "ERPNext".into(),
        description: "ERPNext and Frappe sites: any DocType — list, read, create, update, submit, \
                      cancel and delete documents — and whitelisted methods"
            .into(),
        has_side_effects: true,
        supports_connections: true,
        integration_ids: vec!["erpnext_api_key".to_string()],
        capabilities,
    }
}

// ============================================================================
// Wasm component plumbing
// ============================================================================

runtara_agent_macro::agent_component!(
    agent = "erpnext",
    capabilities = [
        list_documents,
        get_document,
        create_document,
        update_document,
        submit_document,
        cancel_document,
        delete_document,
        call_method,
    ],
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_doctype_and_a_name_stay_one_path_segment_each() {
        assert_eq!(resource("Sales Order"), "/api/resource/Sales%20Order");
        assert_eq!(document("Item", "A/B 1"), "/api/resource/Item/A%2FB%201");
        assert!(check_doctype("Sales Order").is_ok());
        assert!(check_doctype("../x").is_err());
        assert!(check_method("frappe.client.get_count").is_ok());
        for method in ["", "frappe..client", "frappe/client", "a.b?c"] {
            assert!(check_method(method).is_err(), "{method}");
        }
    }

    #[test]
    fn the_sites_errors_mean_what_a_workflow_can_act_on() {
        let refused = json!({
            "exc_type": "FiscalYearError",
            "_server_messages": "[\"{\\\"message\\\": \\\"Date 2026-12-14 is not in any active Fiscal Year\\\"}\"]",
        });
        let error = erpnext_error(417, &refused, None);
        assert_eq!(error.code, "ERPNEXT_VALIDATION_ERROR");
        assert_eq!(
            error.message,
            "Date 2026-12-14 is not in any active Fiscal Year"
        );
        let code = |status, exc: &str| erpnext_error(status, &json!({"exc_type": exc}), None).code;
        assert_eq!(
            code(401, "AuthenticationError"),
            "ERPNEXT_INVALID_CREDENTIALS"
        );
        assert_eq!(code(404, "DoesNotExistError"), "ERPNEXT_NOT_FOUND");
        assert_eq!(code(403, "PermissionError"), "ERPNEXT_PERMISSION_DENIED");
        assert_eq!(code(409, "DuplicateEntryError"), "ERPNEXT_DUPLICATE");
        assert_eq!(erpnext_error(502, &Value::Null, None).category, "transient");
    }

    #[test]
    fn a_message_is_plain_text() {
        assert_eq!(
            plain(r#"Cannot cancel because <a href="/x">SO-1</a> is linked with <b>SI-1</b> "#),
            "Cannot cancel because SO-1 is linked with SI-1"
        );
    }

    #[test]
    fn a_list_asks_for_what_it_is_given() {
        let input = ListDocumentsInput {
            _connection: None,
            doctype: "Sales Order".into(),
            filters: Some(json!([["docstatus", "=", 1]])),
            or_filters: None,
            fields: Some(vec!["name".into(), "status".into()]),
            order_by: Some("creation desc".into()),
            limit: Some(5),
            offset: None,
        };
        assert_eq!(
            list_query(&input),
            [
                ("filters", r#"[["docstatus","=",1]]"#.to_owned()),
                ("fields", r#"["name","status"]"#.to_owned()),
                ("order_by", "creation desc".to_owned()),
                ("limit_page_length", "5".to_owned()),
            ]
        );
    }

    #[test]
    fn the_capabilities_are_the_documents() {
        let ids: Vec<String> = agent_info()
            .capabilities
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(
            ids,
            [
                "list-documents",
                "get-document",
                "create-document",
                "update-document",
                "submit-document",
                "cancel-document",
                "delete-document",
                "call-method"
            ]
        );
    }
}

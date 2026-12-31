//! EspoCRM integration agent — WebAssembly component.
//!
//! Any entity type's records through EspoCRM's REST API (`/api/v1`): the
//! standard ones (Account, Contact, Lead, Opportunity, Case, Task) and each
//! instance's own. Its spec is generated per instance, so the capabilities
//! take the entity type by name, as ERPNext's take a DocType; and records'
//! links (an account's contacts) and stream notes.
//!
//! Routing model: `runtara-http` invokes the typed outbound host service.
//! The connection (`espocrm_api_key`) names the instance; seal attaches the
//! API user's key. Ordinary component instances never receive secrets.
#![allow(clippy::result_large_err)]

pub use runtara_agent_kit::{AgentError, RawConnection};
use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::time::Duration;

const INTEGRATION: &str = "espocrm";

// ============================================================================
// Shared helpers
// ============================================================================

fn require_connection(connection: Option<&RawConnection>) -> Result<&RawConnection, AgentError> {
    connection.ok_or_else(|| {
        AgentError::permanent(
            "ESPOCRM_MISSING_CONNECTION",
            "An EspoCRM connection is required",
        )
        .with_attr("integration", INTEGRATION)
    })
}

/// An entity type's (`Contact`, `COrder`) or a link's (`contacts`) name: a
/// letter, then letters and digits.
fn check_name(what: &str, name: &str) -> Result<(), AgentError> {
    let valid = name.len() <= 100
        && name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name.bytes().all(|b| b.is_ascii_alphanumeric());
    if valid {
        Ok(())
    } else {
        Err(
            AgentError::permanent("ESPOCRM_INVALID_INPUT", format!("`{name}` is no {what}"))
                .with_attr("integration", INTEGRATION),
        )
    }
}

/// A record's id: letters and digits (17 of them, as EspoCRM makes them).
fn check_id(id: &str) -> Result<(), AgentError> {
    let valid = !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric());
    if valid {
        Ok(())
    } else {
        Err(
            AgentError::permanent("ESPOCRM_INVALID_INPUT", format!("`{id}` is no record id"))
                .with_attr("integration", INTEGRATION),
        )
    }
}

fn record_path(entity_type: &str, id: &str) -> Result<String, AgentError> {
    check_name("entity type", entity_type)?;
    check_id(id)?;
    Ok(format!("/api/v1/{entity_type}/{id}"))
}

fn link_path(entity_type: &str, id: &str, link: &str) -> Result<String, AgentError> {
    check_name("link", link)?;
    Ok(format!("{}/{link}", record_path(entity_type, id)?))
}

/// Sends a request to the instance: its JSON answer.
async fn send(
    connection: &RawConnection,
    method: &str,
    path: &str,
    query: &[(&str, String)],
    headers: &[(&str, &str)],
    body: Option<&Value>,
) -> Result<Value, AgentError> {
    let mut request = runtara_http::HttpClient::with_timeout(Duration::from_secs(60))
        .request(method, path)
        .header("Accept", "application/json")
        .connection_id(&connection.connection_id);
    for (name, value) in query {
        request = request.query(name, value);
    }
    for (name, value) in headers {
        request = request.header(name, value);
    }
    if let Some(body) = body {
        let bytes = serde_json::to_vec(body).map_err(|e| {
            AgentError::permanent("ESPOCRM_SERIALIZATION_ERROR", e.to_string())
                .with_attr("integration", INTEGRATION)
        })?;
        request = request
            .header("Content-Type", "application/json")
            .body_bytes(&bytes);
    }
    let response = request.call_agent_async().await.map_err(|e| {
        AgentError::transient(
            "ESPOCRM_NETWORK_ERROR",
            format!("EspoCRM {method} {path}: {e}"),
        )
        .with_attr("integration", INTEGRATION)
    })?;
    let answer: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
    if (200..300).contains(&response.status) {
        return Ok(answer);
    }
    let header = |name: &str| {
        response
            .headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    };
    Err(espocrm_error(
        response.status,
        header("x-status-reason"),
        &answer,
        header("retry-after").and_then(|value| value.parse::<u64>().ok()),
    )
    .with_attr("path", path))
}

/// What the instance's error means to a workflow. It says why in the
/// `X-Status-Reason` header; a duplicate (409) answers the records it
/// matches.
fn espocrm_error(
    status: u16,
    reason: Option<&str>,
    answer: &Value,
    retry_after_s: Option<u64>,
) -> AgentError {
    let message = truncate(
        reason
            .filter(|reason| !reason.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("HTTP {status}"))
            .as_str(),
        512,
    );
    let error = match status {
        401 => AgentError::permanent(
            "ESPOCRM_INVALID_CREDENTIALS",
            format!("EspoCRM refused the API key: {message}"),
        ),
        403 => AgentError::permanent("ESPOCRM_PERMISSION_DENIED", message),
        404 => AgentError::permanent("ESPOCRM_NOT_FOUND", message),
        409 => {
            let duplicates: Vec<&str> = answer
                .as_array()
                .map(|records| records.iter().filter_map(|r| r["id"].as_str()).collect())
                .unwrap_or_default();
            AgentError::permanent(
                "ESPOCRM_DUPLICATE",
                format!("EspoCRM found duplicates: {}", duplicates.join(", ")),
            )
            .with_attr("duplicate_ids", duplicates.join(","))
        }
        429 => {
            let error = AgentError::transient("ESPOCRM_RATE_LIMITED", message);
            match retry_after_s {
                Some(seconds) => error.with_retry_after_ms(seconds * 1000),
                None => error,
            }
        }
        500..=599 => AgentError::transient("ESPOCRM_SERVER_ERROR", message),
        _ => AgentError::permanent("ESPOCRM_VALIDATION_ERROR", message),
    };
    error
        .with_attr("integration", INTEGRATION)
        .with_attr("status_code", status.to_string())
}

fn truncate(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

// ============================================================================
// List and read
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "EspoCRM List Records Input")]
pub struct ListRecordsInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Entity Type",
        description = "The entity type's name: Account, Contact, Lead, Opportunity, Case, Task, or one of the instance's own",
        example = "Contact"
    )]
    pub entity_type: String,

    #[field(
        display_name = "Conditions",
        description = "Which records: conditions, each {type, attribute, value}, all of which must hold (type: equals, notEquals, like, contains, greaterThan, lessThan, in, isNull, isTrue, before, after, …; or and/or with value a list of conditions)",
        example = r#"[{"type": "equals", "attribute": "emailAddress", "value": "ada@example.com"}]"#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conditions: Option<Vec<Value>>,

    #[field(
        display_name = "Select",
        description = "The fields to read; the list's own when empty",
        example = r#"["id", "name", "emailAddress"]"#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub select: Option<Vec<String>>,

    #[field(
        display_name = "Order By",
        description = "The field to sort by",
        example = "createdAt"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_by: Option<String>,

    #[field(
        display_name = "Descending",
        description = "Sort from the highest or latest",
        default = "false"
    )]
    #[serde(default)]
    pub descending: bool,

    #[field(
        display_name = "Max Size",
        description = "At most this many records (20 when empty, 200 at most)",
        example = "50"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_size: Option<u64>,

    #[field(
        display_name = "Offset",
        description = "Records to skip first",
        example = "0"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "EspoCRM Records")]
pub struct RecordsOutput {
    #[field(display_name = "Records", description = "The records found")]
    pub records: Vec<Value>,

    #[field(
        display_name = "Total",
        description = "How many records the conditions find, on every page"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<i64>,
}

/// The search of a list, as EspoCRM's `searchParams` takes it.
fn search_params(input: &ListRecordsInput) -> Value {
    let mut search = Map::new();
    if let Some(conditions) = input.conditions.as_ref().filter(|w| !w.is_empty()) {
        search.insert("where".into(), json!(conditions));
    }
    if let Some(select) = input.select.as_ref().filter(|s| !s.is_empty()) {
        search.insert("select".into(), json!(select));
    }
    if let Some(order_by) = input.order_by.as_ref().filter(|o| !o.trim().is_empty()) {
        search.insert("orderBy".into(), json!(order_by));
        search.insert(
            "order".into(),
            json!(if input.descending { "desc" } else { "asc" }),
        );
    }
    if let Some(max_size) = input.max_size {
        search.insert("maxSize".into(), json!(max_size.clamp(1, 200)));
    }
    if let Some(offset) = input.offset {
        search.insert("offset".into(), json!(offset));
    }
    Value::Object(search)
}

fn records_output(answer: &Value) -> RecordsOutput {
    RecordsOutput {
        records: answer["list"].as_array().cloned().unwrap_or_default(),
        // -1 or absent when the instance does not count.
        total: answer["total"].as_i64().filter(|total| *total >= 0),
    }
}

#[capability(
    id = "list-records",
    module = "espocrm",
    display_name = "List Records",
    summary = "Find records in your EspoCRM by the conditions you choose.",
    description = "Find an entity type's records by conditions"
)]
pub async fn list_records(input: ListRecordsInput) -> Result<RecordsOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_name("entity type", &input.entity_type)?;
    let answer = send(
        connection,
        "GET",
        &format!("/api/v1/{}", input.entity_type),
        &[("searchParams", search_params(&input).to_string())],
        &[],
        None,
    )
    .await?;
    Ok(records_output(&answer))
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "EspoCRM Record Input")]
pub struct RecordInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Entity Type",
        description = "The entity type's name",
        example = "Contact"
    )]
    pub entity_type: String,

    #[field(display_name = "ID", description = "The record's id")]
    pub id: String,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "EspoCRM Record")]
pub struct RecordOutput {
    #[field(display_name = "Record", description = "The record")]
    pub record: Value,
}

#[capability(
    id = "get-record",
    summary = "Get one record from your EspoCRM by its reference.",
    module = "espocrm",
    display_name = "Get a Record",
    description = "Read a record by its id"
)]
pub async fn get_record(input: RecordInput) -> Result<RecordOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    let path = record_path(&input.entity_type, &input.id)?;
    let record = send(connection, "GET", &path, &[], &[], None).await?;
    Ok(RecordOutput { record })
}

// ============================================================================
// Create, update, delete
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "EspoCRM Create Record Input")]
pub struct CreateRecordInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Entity Type",
        description = "The entity type's name",
        example = "Contact"
    )]
    pub entity_type: String,

    #[field(
        display_name = "Record",
        description = "The record's fields; a link as its id (accountId) or ids (teamsIds)",
        example = r#"{"firstName": "Ada", "lastName": "Lovelace", "emailAddress": "ada@example.com"}"#
    )]
    pub record: Map<String, Value>,

    #[field(
        display_name = "Skip Duplicate Check",
        description = "Create it even if EspoCRM finds a record like it (otherwise refused as ESPOCRM_DUPLICATE, with their ids)",
        default = "false"
    )]
    #[serde(default)]
    pub skip_duplicate_check: bool,
}

#[capability(
    id = "create-record",
    module = "espocrm",
    display_name = "Create a Record",
    summary = "Add a new record, such as a contact or account, to your EspoCRM.",
    description = "Create a record of an entity type",
    side_effects = true
)]
pub async fn create_record(input: CreateRecordInput) -> Result<RecordOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_name("entity type", &input.entity_type)?;
    let headers: &[(&str, &str)] = if input.skip_duplicate_check {
        &[("X-Skip-Duplicate-Check", "true")]
    } else {
        &[]
    };
    let record = send(
        connection,
        "POST",
        &format!("/api/v1/{}", input.entity_type),
        &[],
        headers,
        Some(&Value::Object(input.record)),
    )
    .await?;
    Ok(RecordOutput { record })
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "EspoCRM Update Record Input")]
pub struct UpdateRecordInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Entity Type",
        description = "The entity type's name",
        example = "Opportunity"
    )]
    pub entity_type: String,

    #[field(display_name = "ID", description = "The record's id")]
    pub id: String,

    #[field(
        display_name = "Values",
        description = "The fields to set; others are left as they are",
        example = r#"{"stage": "Closed Won"}"#
    )]
    pub values: Map<String, Value>,
}

#[capability(
    id = "update-record",
    module = "espocrm",
    display_name = "Update a Record",
    description = "Set fields of a record",
    side_effects = true
)]
pub async fn update_record(input: UpdateRecordInput) -> Result<RecordOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    let path = record_path(&input.entity_type, &input.id)?;
    let record = send(
        connection,
        "PUT",
        &path,
        &[],
        &[],
        Some(&Value::Object(input.values)),
    )
    .await?;
    Ok(RecordOutput { record })
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "EspoCRM Done")]
pub struct DoneOutput {
    #[field(display_name = "Done", description = "Whether the instance did it")]
    pub done: bool,
}

#[capability(
    id = "delete-record",
    module = "espocrm",
    display_name = "Delete a Record",
    description = "Delete a record",
    side_effects = true
)]
pub async fn delete_record(input: RecordInput) -> Result<DoneOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    let path = record_path(&input.entity_type, &input.id)?;
    send(connection, "DELETE", &path, &[], &[], None).await?;
    Ok(DoneOutput { done: true })
}

// ============================================================================
// Links
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "EspoCRM List Related Input")]
pub struct ListRelatedInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Entity Type",
        description = "The record's entity type",
        example = "Account"
    )]
    pub entity_type: String,

    #[field(display_name = "ID", description = "The record's id")]
    pub id: String,

    #[field(
        display_name = "Link",
        description = "The link's name",
        example = "contacts"
    )]
    pub link: String,

    #[field(
        display_name = "Select",
        description = "The fields to read of each related record",
        example = r#"["id", "name"]"#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub select: Option<Vec<String>>,

    #[field(
        display_name = "Max Size",
        description = "At most this many records (20 when empty, 200 at most)"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_size: Option<u64>,

    #[field(display_name = "Offset", description = "Records to skip first")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
}

#[capability(
    id = "list-related",
    module = "espocrm",
    display_name = "List Related Records",
    description = "Read the records a record is linked to, as an account's contacts"
)]
pub async fn list_related(input: ListRelatedInput) -> Result<RecordsOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    let path = link_path(&input.entity_type, &input.id, &input.link)?;
    let mut search = Map::new();
    if let Some(select) = input.select.as_ref().filter(|s| !s.is_empty()) {
        search.insert("select".into(), json!(select));
    }
    if let Some(max_size) = input.max_size {
        search.insert("maxSize".into(), json!(max_size.clamp(1, 200)));
    }
    if let Some(offset) = input.offset {
        search.insert("offset".into(), json!(offset));
    }
    let answer = send(
        connection,
        "GET",
        &path,
        &[("searchParams", Value::Object(search).to_string())],
        &[],
        None,
    )
    .await?;
    Ok(records_output(&answer))
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "EspoCRM Link Input")]
pub struct LinkInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Entity Type",
        description = "The record's entity type",
        example = "Account"
    )]
    pub entity_type: String,

    #[field(display_name = "ID", description = "The record's id")]
    pub id: String,

    #[field(
        display_name = "Link",
        description = "The link's name",
        example = "contacts"
    )]
    pub link: String,

    #[field(
        display_name = "Related ID",
        description = "The id of the record to link or unlink"
    )]
    pub related_id: String,
}

#[capability(
    id = "link-records",
    module = "espocrm",
    display_name = "Link Records",
    description = "Link a record to another, as a contact to an account",
    side_effects = true
)]
pub async fn link_records(input: LinkInput) -> Result<DoneOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    let path = link_path(&input.entity_type, &input.id, &input.link)?;
    check_id(&input.related_id)?;
    send(
        connection,
        "POST",
        &path,
        &[],
        &[],
        Some(&json!({"id": input.related_id})),
    )
    .await?;
    Ok(DoneOutput { done: true })
}

#[capability(
    id = "unlink-records",
    module = "espocrm",
    display_name = "Unlink Records",
    description = "Remove the link between two records",
    side_effects = true
)]
pub async fn unlink_records(input: LinkInput) -> Result<DoneOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    let path = link_path(&input.entity_type, &input.id, &input.link)?;
    check_id(&input.related_id)?;
    send(
        connection,
        "DELETE",
        &path,
        &[],
        &[],
        Some(&json!({"id": input.related_id})),
    )
    .await?;
    Ok(DoneOutput { done: true })
}

// ============================================================================
// Stream
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "EspoCRM Post Note Input")]
pub struct PostNoteInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Entity Type",
        description = "The record's entity type",
        example = "Account"
    )]
    pub entity_type: String,

    #[field(display_name = "ID", description = "The record's id")]
    pub id: String,

    #[field(
        display_name = "Post",
        description = "The note's text, in Markdown",
        example = "Order #42 shipped"
    )]
    pub post: String,

    #[field(
        display_name = "Internal",
        description = "Hide the note from portal users",
        default = "false"
    )]
    #[serde(default)]
    pub internal: bool,
}

#[capability(
    id = "post-note",
    module = "espocrm",
    display_name = "Post a Note",
    description = "Post a note to a record's stream",
    side_effects = true
)]
pub async fn post_note(input: PostNoteInput) -> Result<RecordOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_name("entity type", &input.entity_type)?;
    check_id(&input.id)?;
    let record = send(
        connection,
        "POST",
        "/api/v1/Note",
        &[],
        &[],
        Some(&json!({
            "type": "Post",
            "parentType": input.entity_type,
            "parentId": input.id,
            "post": input.post,
            "isInternal": input.internal,
        })),
    )
    .await?;
    Ok(RecordOutput { record })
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
        &__CAPABILITY_META_LIST_RECORDS,
        &__CAPABILITY_META_GET_RECORD,
        &__CAPABILITY_META_CREATE_RECORD,
        &__CAPABILITY_META_UPDATE_RECORD,
        &__CAPABILITY_META_DELETE_RECORD,
        &__CAPABILITY_META_LIST_RELATED,
        &__CAPABILITY_META_LINK_RECORDS,
        &__CAPABILITY_META_UNLINK_RECORDS,
        &__CAPABILITY_META_POST_NOTE,
    ];
    let input_types: HashMap<&'static str, &'static InputTypeMeta> = [
        (
            "ListRecordsInput",
            &__INPUT_META_ListRecordsInput as &InputTypeMeta,
        ),
        ("RecordInput", &__INPUT_META_RecordInput),
        ("CreateRecordInput", &__INPUT_META_CreateRecordInput),
        ("UpdateRecordInput", &__INPUT_META_UpdateRecordInput),
        ("ListRelatedInput", &__INPUT_META_ListRelatedInput),
        ("LinkInput", &__INPUT_META_LinkInput),
        ("PostNoteInput", &__INPUT_META_PostNoteInput),
    ]
    .into_iter()
    .collect();
    let output_types: HashMap<&'static str, &'static OutputTypeMeta> = [
        (
            "RecordsOutput",
            &__OUTPUT_META_RecordsOutput as &OutputTypeMeta,
        ),
        ("RecordOutput", &__OUTPUT_META_RecordOutput),
        ("DoneOutput", &__OUTPUT_META_DoneOutput),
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
        id: "espocrm".into(),
        name: "EspoCRM".into(),
        description: "EspoCRM: any entity type's records — accounts, contacts, leads, \
                      opportunities, cases and the instance's own — their links and stream notes"
            .into(),
        has_side_effects: true,
        supports_connections: true,
        integration_ids: vec!["espocrm_api_key".to_string()],
        capabilities,
    }
}

// ============================================================================
// Wasm component plumbing
// ============================================================================

runtara_agent_macro::agent_component!(
    agent = "espocrm",
    capabilities = [
        list_records,
        get_record,
        create_record,
        update_record,
        delete_record,
        list_related,
        link_records,
        unlink_records,
        post_note,
    ],
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_ids_are_what_a_path_may_hold() {
        assert_eq!(
            link_path("Account", "315aab2085a023add", "contacts").unwrap(),
            "/api/v1/Account/315aab2085a023add/contacts"
        );
        for (entity, id, link) in [
            ("../Admin", "a1", "x"),
            ("Account", "a/b", "x"),
            ("Account", "", "x"),
            ("Account", "a1", "contacts?x=1"),
            ("1Account", "a1", "x"),
        ] {
            assert!(link_path(entity, id, link).is_err(), "{entity} {id} {link}");
        }
    }

    #[test]
    fn a_list_asks_for_what_it_is_given() {
        let input = ListRecordsInput {
            _connection: None,
            entity_type: "Contact".into(),
            conditions: Some(vec![
                json!({"type": "equals", "attribute": "lastName", "value": "Lovelace"}),
            ]),
            select: Some(vec!["id".into(), "name".into()]),
            order_by: Some("createdAt".into()),
            descending: true,
            max_size: Some(1000),
            offset: None,
        };
        assert_eq!(
            search_params(&input),
            json!({
                "where": [{"type": "equals", "attribute": "lastName", "value": "Lovelace"}],
                "select": ["id", "name"],
                "orderBy": "createdAt",
                "order": "desc",
                "maxSize": 200,
            })
        );
        let page = records_output(&json!({"total": -1, "list": [{"id": "a"}]}));
        assert_eq!(page.records.len(), 1);
        assert_eq!(page.total, None);
    }

    #[test]
    fn the_instances_errors_mean_what_a_workflow_can_act_on() {
        let duplicate = espocrm_error(
            409,
            Some("duplicate"),
            &json!([{"id": "315aab2085a023add", "name": "Acme"}]),
            None,
        );
        assert_eq!(duplicate.code, "ESPOCRM_DUPLICATE");
        assert!(duplicate.message.contains("315aab2085a023add"));
        let invalid = espocrm_error(
            400,
            Some("Field validation failure; entityType: Contact, field: lastName, type: required."),
            &Value::Null,
            None,
        );
        assert_eq!(invalid.code, "ESPOCRM_VALIDATION_ERROR");
        assert!(invalid.message.contains("lastName"));
        assert_eq!(
            espocrm_error(401, None, &Value::Null, None).code,
            "ESPOCRM_INVALID_CREDENTIALS"
        );
        assert_eq!(
            espocrm_error(403, Some("No create access."), &Value::Null, None).code,
            "ESPOCRM_PERMISSION_DENIED"
        );
        assert_eq!(
            espocrm_error(404, None, &Value::Null, None).code,
            "ESPOCRM_NOT_FOUND"
        );
        assert_eq!(
            espocrm_error(503, None, &Value::Null, None).category,
            "transient"
        );
    }
}

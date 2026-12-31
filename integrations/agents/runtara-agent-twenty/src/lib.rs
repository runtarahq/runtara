//! Twenty CRM integration agent — WebAssembly component.
//!
//! Any object's records through Twenty's REST API, `/rest/<objects>`: the
//! standard ones (people, companies, opportunities, notes, tasks) and each
//! workspace's own. Twenty's spec is generated per workspace from its
//! objects, so the capabilities take the object by its plural API name, as
//! ERPNext's take a DocType.
//!
//! Routing model: `runtara-http` invokes the typed outbound host service.
//! The connection (`twenty_api_key`) names the server; seal attaches the API
//! key. Ordinary component instances never receive secrets.
#![allow(clippy::result_large_err)]

pub use runtara_agent_kit::{AgentError, RawConnection};
use runtara_agent_macro::{CapabilityInput, CapabilityOutput, capability};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::time::Duration;

const INTEGRATION: &str = "twenty";

// ============================================================================
// Shared helpers
// ============================================================================

fn require_connection(connection: Option<&RawConnection>) -> Result<&RawConnection, AgentError> {
    connection.ok_or_else(|| {
        AgentError::permanent(
            "TWENTY_MISSING_CONNECTION",
            "A Twenty connection is required",
        )
        .with_attr("integration", INTEGRATION)
    })
}

/// An object's plural API name (`people`, `companies`, `petOwners`): a
/// letter, then letters and digits.
fn check_object(object: &str) -> Result<(), AgentError> {
    let valid = object.len() <= 64
        && object.starts_with(|c: char| c.is_ascii_alphabetic())
        && object.bytes().all(|b| b.is_ascii_alphanumeric());
    if valid {
        Ok(())
    } else {
        Err(AgentError::permanent(
            "TWENTY_INVALID_OBJECT",
            format!("`{object}` is no object's API name (people, companies, …)"),
        )
        .with_attr("integration", INTEGRATION))
    }
}

/// A record's id: a UUID.
fn check_id(id: &str) -> Result<(), AgentError> {
    let valid = id.len() == 36
        && id.bytes().enumerate().all(|(at, b)| match at {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        });
    if valid {
        Ok(())
    } else {
        Err(
            AgentError::permanent("TWENTY_INVALID_ID", format!("`{id}` is no record id"))
                .with_attr("integration", INTEGRATION),
        )
    }
}

/// Sends a request to the server: its JSON answer.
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
            AgentError::permanent("TWENTY_SERIALIZATION_ERROR", e.to_string())
                .with_attr("integration", INTEGRATION)
        })?;
        request = request
            .header("Content-Type", "application/json")
            .body_bytes(&bytes);
    }
    let response = request.call_agent_async().await.map_err(|e| {
        AgentError::transient(
            "TWENTY_NETWORK_ERROR",
            format!("Twenty {method} {path}: {e}"),
        )
        .with_attr("integration", INTEGRATION)
    })?;
    let answer: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
    if (200..300).contains(&response.status) {
        return Ok(answer);
    }
    Err(twenty_error(
        response.status,
        &answer,
        response
            .headers
            .get("retry-after")
            .and_then(|value| value.parse::<u64>().ok()),
    )
    .with_attr("path", path))
}

/// What the server's error means to a workflow. It answers
/// `{statusCode, error, messages: [..]}`.
fn twenty_error(status: u16, answer: &Value, retry_after_s: Option<u64>) -> AgentError {
    let messages: Vec<&str> = answer["messages"]
        .as_array()
        .map(|messages| messages.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let message = if messages.is_empty() {
        answer["message"]
            .as_str()
            .or_else(|| answer["error"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("HTTP {status}"))
    } else {
        messages.join("; ")
    };
    let message = truncate(&message, 512);
    let error = match status {
        401 => AgentError::permanent(
            "TWENTY_INVALID_CREDENTIALS",
            format!("Twenty refused the API key: {message}"),
        ),
        403 => AgentError::permanent("TWENTY_PERMISSION_DENIED", message),
        404 => AgentError::permanent("TWENTY_NOT_FOUND", message),
        409 => AgentError::permanent("TWENTY_DUPLICATE", message),
        400 if message.contains("duplicate entry") => {
            AgentError::permanent("TWENTY_DUPLICATE", message)
        }
        429 => {
            let error = AgentError::transient("TWENTY_RATE_LIMITED", message);
            match retry_after_s {
                Some(seconds) => error.with_retry_after_ms(seconds * 1000),
                None => error,
            }
        }
        500..=599 => AgentError::transient("TWENTY_SERVER_ERROR", message),
        _ => AgentError::permanent("TWENTY_VALIDATION_ERROR", message),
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

/// What the server put under `data`, whose one key is named for the
/// operation (`people`, `person`, `createPerson`, `updateCompany`).
fn unwrap_data(answer: &Value) -> Value {
    match &answer["data"] {
        Value::Object(data) if data.len() == 1 => data.values().next().cloned().unwrap_or_default(),
        other => other.clone(),
    }
}

fn depth_query(depth: Option<u8>) -> Vec<(&'static str, String)> {
    depth
        .map(|depth| vec![("depth", depth.min(2).to_string())])
        .unwrap_or_default()
}

// ============================================================================
// List and read
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Twenty List Records Input")]
pub struct ListRecordsInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Object",
        description = "The object's plural API name: people, companies, opportunities, notes, tasks, or one of the workspace's own",
        example = "people"
    )]
    pub object: String,

    #[field(
        display_name = "Filter",
        description = "Which records: field[comparator]:value conditions, comma-separated (all must hold), or and(…)/or(…)/not(…) of them",
        example = r#"emails.primaryEmail[eq]:"ada@example.com""#
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<String>,

    #[field(
        display_name = "Order By",
        description = "field[AscNullsFirst|AscNullsLast|DescNullsFirst|DescNullsLast], comma-separated",
        example = "createdAt[DescNullsLast]"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_by: Option<String>,

    #[field(
        display_name = "Limit",
        description = "At most this many records (60 when empty, 200 at most)",
        example = "100"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,

    #[field(
        display_name = "Starting After",
        description = "The cursor a previous page ended with, for the next page"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starting_after: Option<String>,

    #[field(
        display_name = "Depth",
        description = "Related records to include: 0 none, 1 those linked directly (the default), 2 theirs too",
        example = "1"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<u8>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Twenty Records")]
pub struct RecordsOutput {
    #[field(display_name = "Records", description = "The records found")]
    pub records: Vec<Value>,

    #[field(
        display_name = "Total Count",
        description = "How many records the filter finds, on every page"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_count: Option<u64>,

    #[field(
        display_name = "Has Next Page",
        description = "Whether more records follow this page"
    )]
    pub has_next_page: bool,

    #[field(
        display_name = "End Cursor",
        description = "Where this page ended: the next page's Starting After"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_cursor: Option<String>,
}

/// The query of a list request.
fn list_query(input: &ListRecordsInput) -> Vec<(&'static str, String)> {
    let mut query = Vec::new();
    if let Some(filter) = input.filter.as_ref().filter(|f| !f.trim().is_empty()) {
        query.push(("filter", filter.clone()));
    }
    if let Some(order_by) = input.order_by.as_ref().filter(|o| !o.trim().is_empty()) {
        query.push(("order_by", order_by.clone()));
    }
    if let Some(limit) = input.limit {
        query.push(("limit", limit.clamp(1, 200).to_string()));
    }
    if let Some(after) = input.starting_after.as_ref().filter(|a| !a.is_empty()) {
        query.push(("starting_after", after.clone()));
    }
    query.extend(depth_query(input.depth));
    query
}

fn records_output(answer: &Value) -> RecordsOutput {
    let page = &answer["pageInfo"];
    RecordsOutput {
        records: unwrap_data(answer).as_array().cloned().unwrap_or_default(),
        total_count: answer["totalCount"].as_u64(),
        has_next_page: page["hasNextPage"].as_bool().unwrap_or(false),
        end_cursor: page["endCursor"].as_str().map(str::to_owned),
    }
}

#[capability(
    id = "list-records",
    module = "twenty",
    display_name = "List Records",
    summary = "Find records in your Twenty CRM, a page at a time.",
    description = "Find an object's records by a filter, a page at a time"
)]
pub async fn list_records(input: ListRecordsInput) -> Result<RecordsOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_object(&input.object)?;
    let answer = send(
        connection,
        "GET",
        &format!("/rest/{}", input.object),
        &list_query(&input),
        None,
    )
    .await?;
    Ok(records_output(&answer))
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Twenty Record Input")]
pub struct RecordInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Object",
        description = "The object's plural API name",
        example = "people"
    )]
    pub object: String,

    #[field(display_name = "ID", description = "The record's id")]
    pub id: String,

    #[field(
        display_name = "Depth",
        description = "Related records to include: 0 none, 1 those linked directly (the default), 2 theirs too",
        example = "1"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<u8>,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Twenty Record")]
pub struct RecordOutput {
    #[field(display_name = "Record", description = "The record")]
    pub record: Value,
}

#[capability(
    id = "get-record",
    summary = "Get one record from your Twenty CRM by its reference.",
    module = "twenty",
    display_name = "Get a Record",
    description = "Read a record by its id"
)]
pub async fn get_record(input: RecordInput) -> Result<RecordOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_object(&input.object)?;
    check_id(&input.id)?;
    let answer = send(
        connection,
        "GET",
        &format!("/rest/{}/{}", input.object, input.id),
        &depth_query(input.depth),
        None,
    )
    .await?;
    Ok(RecordOutput {
        record: unwrap_data(&answer),
    })
}

// ============================================================================
// Create, update, delete
// ============================================================================

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Twenty Create Record Input")]
pub struct CreateRecordInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Object",
        description = "The object's plural API name",
        example = "people"
    )]
    pub object: String,

    #[field(
        display_name = "Record",
        description = "The record's fields; composite ones (a name, emails, links, an amount) as objects",
        example = r#"{"name": {"firstName": "Ada", "lastName": "Lovelace"}, "emails": {"primaryEmail": "ada@example.com"}}"#
    )]
    pub record: Map<String, Value>,

    #[field(
        display_name = "Upsert",
        description = "Update the record that has the same value of a unique field (an email, a domain) instead of refusing a duplicate",
        default = "false"
    )]
    #[serde(default)]
    pub upsert: bool,
}

fn upsert_query(upsert: bool) -> Vec<(&'static str, String)> {
    if upsert {
        vec![("upsert", "true".to_owned())]
    } else {
        Vec::new()
    }
}

#[capability(
    id = "create-record",
    module = "twenty",
    display_name = "Create a Record",
    summary = "Add a record to your Twenty CRM, or update the matching one.",
    description = "Create a record of an object, or update the one with the same unique field",
    side_effects = true
)]
pub async fn create_record(input: CreateRecordInput) -> Result<RecordOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_object(&input.object)?;
    let answer = send(
        connection,
        "POST",
        &format!("/rest/{}", input.object),
        &upsert_query(input.upsert),
        Some(&Value::Object(input.record)),
    )
    .await?;
    Ok(RecordOutput {
        record: unwrap_data(&answer),
    })
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Twenty Create Records Input")]
pub struct CreateRecordsInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Object",
        description = "The object's plural API name",
        example = "companies"
    )]
    pub object: String,

    #[field(
        display_name = "Records",
        description = "The records' fields, at most 60",
        example = r#"[{"name": "Acme"}, {"name": "Globex"}]"#
    )]
    pub records: Vec<Map<String, Value>>,

    #[field(
        display_name = "Upsert",
        description = "Update the records that have the same value of a unique field instead of refusing duplicates",
        default = "false"
    )]
    #[serde(default)]
    pub upsert: bool,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Twenty Created Records")]
pub struct CreatedRecordsOutput {
    #[field(display_name = "Records", description = "The records, as created")]
    pub records: Vec<Value>,
}

#[capability(
    id = "create-records",
    summary = "Create several records in your Twenty CRM at once.",
    module = "twenty",
    display_name = "Create Records",
    description = "Create several records of an object in one request",
    side_effects = true
)]
pub async fn create_records(input: CreateRecordsInput) -> Result<CreatedRecordsOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_object(&input.object)?;
    let records: Vec<Value> = input.records.into_iter().map(Value::Object).collect();
    let answer = send(
        connection,
        "POST",
        &format!("/rest/batch/{}", input.object),
        &upsert_query(input.upsert),
        Some(&Value::Array(records)),
    )
    .await?;
    Ok(CreatedRecordsOutput {
        records: unwrap_data(&answer).as_array().cloned().unwrap_or_default(),
    })
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Twenty Update Record Input")]
pub struct UpdateRecordInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Object",
        description = "The object's plural API name",
        example = "opportunities"
    )]
    pub object: String,

    #[field(display_name = "ID", description = "The record's id")]
    pub id: String,

    #[field(
        display_name = "Values",
        description = "The fields to set; others are left as they are",
        example = r#"{"stage": "PROPOSAL"}"#
    )]
    pub values: Map<String, Value>,
}

#[capability(
    id = "update-record",
    module = "twenty",
    display_name = "Update a Record",
    description = "Set fields of a record",
    side_effects = true
)]
pub async fn update_record(input: UpdateRecordInput) -> Result<RecordOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_object(&input.object)?;
    check_id(&input.id)?;
    let answer = send(
        connection,
        "PATCH",
        &format!("/rest/{}/{}", input.object, input.id),
        &[],
        Some(&Value::Object(input.values)),
    )
    .await?;
    Ok(RecordOutput {
        record: unwrap_data(&answer),
    })
}

#[derive(Debug, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Twenty Delete Record Input")]
pub struct DeleteRecordInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Object",
        description = "The object's plural API name",
        example = "people"
    )]
    pub object: String,

    #[field(display_name = "ID", description = "The record's id")]
    pub id: String,
}

#[derive(Debug, Serialize, Deserialize, CapabilityOutput)]
#[capability_output(display_name = "Twenty Deleted")]
pub struct DeletedOutput {
    #[field(display_name = "ID", description = "The deleted record's id")]
    pub id: String,
}

#[capability(
    id = "delete-record",
    module = "twenty",
    display_name = "Delete a Record",
    description = "Delete a record (Twenty keeps it, deleted, until it is destroyed)",
    side_effects = true
)]
pub async fn delete_record(input: DeleteRecordInput) -> Result<DeletedOutput, AgentError> {
    let connection = require_connection(input._connection.as_ref())?;
    check_object(&input.object)?;
    check_id(&input.id)?;
    send(
        connection,
        "DELETE",
        &format!("/rest/{}/{}", input.object, input.id),
        &[],
        None,
    )
    .await?;
    Ok(DeletedOutput { id: input.id })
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
        &__CAPABILITY_META_CREATE_RECORDS,
        &__CAPABILITY_META_UPDATE_RECORD,
        &__CAPABILITY_META_DELETE_RECORD,
    ];
    let input_types: HashMap<&'static str, &'static InputTypeMeta> = [
        (
            "ListRecordsInput",
            &__INPUT_META_ListRecordsInput as &InputTypeMeta,
        ),
        ("RecordInput", &__INPUT_META_RecordInput),
        ("CreateRecordInput", &__INPUT_META_CreateRecordInput),
        ("CreateRecordsInput", &__INPUT_META_CreateRecordsInput),
        ("UpdateRecordInput", &__INPUT_META_UpdateRecordInput),
        ("DeleteRecordInput", &__INPUT_META_DeleteRecordInput),
    ]
    .into_iter()
    .collect();
    let output_types: HashMap<&'static str, &'static OutputTypeMeta> = [
        (
            "RecordsOutput",
            &__OUTPUT_META_RecordsOutput as &OutputTypeMeta,
        ),
        ("RecordOutput", &__OUTPUT_META_RecordOutput),
        ("CreatedRecordsOutput", &__OUTPUT_META_CreatedRecordsOutput),
        ("DeletedOutput", &__OUTPUT_META_DeletedOutput),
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
        id: "twenty".into(),
        name: "Twenty".into(),
        description: "Twenty CRM: any object's records — people, companies, opportunities and \
                      the workspace's own — to list, read, create, upsert, update and delete"
            .into(),
        has_side_effects: true,
        supports_connections: true,
        integration_ids: vec!["twenty_api_key".to_string()],
        capabilities,
    }
}

// ============================================================================
// Wasm component plumbing
// ============================================================================

runtara_agent_macro::agent_component!(
    agent = "twenty",
    capabilities = [
        list_records,
        get_record,
        create_record,
        create_records,
        update_record,
        delete_record,
    ],
);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_object_and_an_id_are_what_a_path_may_hold() {
        for object in ["people", "companies", "petOwners", "x1"] {
            assert!(check_object(object).is_ok(), "{object}");
        }
        for object in ["", "1people", "people/1", "../x", "pe ople", "people?x=1"] {
            assert!(check_object(object).is_err(), "{object}");
        }
        assert!(check_id("fc3d62de-f79a-401d-9ff3-50d4fafc4ddb").is_ok());
        for id in [
            "",
            "fc3d62de",
            "fc3d62de-f79a-401d-9ff3-50d4fafc4dd/",
            "../../x",
        ] {
            assert!(check_id(id).is_err(), "{id}");
        }
    }

    #[test]
    fn a_page_is_its_records_and_where_it_ended() {
        let answer = json!({
            "data": {"people": [{"id": "a"}, {"id": "b"}]},
            "totalCount": 7,
            "pageInfo": {"startCursor": "s", "endCursor": "e", "hasNextPage": true},
        });
        let page = records_output(&answer);
        assert_eq!(page.records.len(), 2);
        assert_eq!(page.total_count, Some(7));
        assert!(page.has_next_page);
        assert_eq!(page.end_cursor.as_deref(), Some("e"));
        assert_eq!(
            unwrap_data(&json!({"data": {"createPerson": {"id": "a"}}})),
            json!({"id": "a"})
        );
    }

    #[test]
    fn a_list_asks_for_what_it_is_given() {
        let input = ListRecordsInput {
            _connection: None,
            object: "people".into(),
            filter: Some(r#"emails.primaryEmail[eq]:"a@b.c""#.into()),
            order_by: Some(" ".into()),
            limit: Some(1000),
            starting_after: Some("cursor".into()),
            depth: Some(0),
        };
        assert_eq!(
            list_query(&input),
            [
                ("filter", r#"emails.primaryEmail[eq]:"a@b.c""#.to_owned()),
                ("limit", "200".to_owned()),
                ("starting_after", "cursor".to_owned()),
                ("depth", "0".to_owned()),
            ]
        );
    }

    #[test]
    fn the_servers_errors_mean_what_a_workflow_can_act_on() {
        let refused = |status, message: &str| {
            twenty_error(
                status,
                &json!({"statusCode": status, "error": "BadRequestException", "messages": [message]}),
                None,
            )
        };
        let duplicate = refused(
            400,
            "A duplicate entry was detected: unique constraint person.IDX_1 was violated",
        );
        assert_eq!(duplicate.code, "TWENTY_DUPLICATE");
        assert_eq!(
            refused(400, "'filter' invalid for 'x'").code,
            "TWENTY_VALIDATION_ERROR"
        );
        assert_eq!(refused(404, "Record not found").code, "TWENTY_NOT_FOUND");
        let unauthenticated = refused(401, "Token invalid.");
        assert_eq!(unauthenticated.code, "TWENTY_INVALID_CREDENTIALS");
        assert_eq!(unauthenticated.category, "permanent");
        assert_eq!(
            twenty_error(429, &Value::Null, Some(30)).category,
            "transient"
        );
        assert_eq!(twenty_error(503, &Value::Null, None).category, "transient");
    }

    #[test]
    fn the_capabilities_are_the_records() {
        let ids: Vec<String> = agent_info()
            .capabilities
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(
            ids,
            [
                "list-records",
                "get-record",
                "create-record",
                "create-records",
                "update-record",
                "delete-record"
            ]
        );
    }
}

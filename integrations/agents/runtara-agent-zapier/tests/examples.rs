// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Response fixture round-trips, capability metadata checks, and request
//! builder verification for the Zapier agent.

use runtara_agent_zapier::{
    AckResponse, AcknowledgeTriggerInboxMessagesInput, ActionRunResult, CreateStoredActionInput,
    CreateTableFieldsInput, CreateTableInput, CreateTableRecordsInput, CreateTriggerInboxInput,
    DeleteStoredActionInput, DeleteTableFieldsInput, DeleteTableInput, DeleteTableRecordsInput,
    DeleteTriggerInboxInput, EnsureTriggerInboxInput, GetActionRunResultInput,
    GetStoredActionInput, GetStoredActionRunInput, GetTableInput, GetTableRecordInput,
    GetTriggerInboxInput, Inbox, LeaseResponse, LeaseTriggerInboxMessagesInput,
    ListStoredActionsInput, ListTableFieldsInput, ListTablesInput, ListTriggerInboxMessagesInput,
    ListTriggerInboxesInput, PaginatedInboxList, PaginatedMessageList, PauseTriggerInboxInput,
    QueryTableRecordsInput, ReleaseResponse, ReleaseTriggerInboxMessagesInput,
    ResumeTriggerInboxInput, RunStoredActionInput, StoredActionRecord,
    StoredActionRecordListResponse, StoredActionResult, StoredActionsCreateResponse,
    StoredActionsRunResponse, UpdateStoredActionInput, UpdateTableFieldsInput, UpdateTableInput,
    UpdateTableRecordsInput, UpdateTriggerInboxInput, V2CreateFieldsResponse,
    V2CreateTableRecordsResponse, V2CreateTableResponse, V2DeleteFieldsResponse,
    V2DeleteTableRecordsResponse, V2DeleteTableResponse, V2GetTableRecordResponse,
    V2GetTableResponse, V2ListTableFieldsResponse, V2ListTablesResponse,
    V2QueryTableRecordsResponse, V2UpdateFieldsResponse, V2UpdateTableRecordsResponse,
    V2UpdateTableResponse,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn fixture(name: &str) -> Value {
    let path = format!("{}/tests/fixtures/{name}.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// Paths present in `original` (and non-null) that disappear after the typed round trip.
fn lost_paths(original: &Value, round_tripped: &Value, at: &str, lost: &mut Vec<String>) {
    match (original, round_tripped) {
        (Value::Object(a), Value::Object(b)) => {
            for (key, value) in a {
                match b.get(key) {
                    Some(other) => lost_paths(value, other, &format!("{at}.{key}"), lost),
                    None if !value.is_null() => lost.push(format!("{at}.{key}")),
                    None => {}
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            assert_eq!(a.len(), b.len(), "{at}: array length changed");
            for (index, (value, other)) in a.iter().zip(b).enumerate() {
                lost_paths(value, other, &format!("{at}[{index}]"), lost);
            }
        }
        _ => {}
    }
}

fn check_value<T: DeserializeOwned + Serialize>(name: &str, original: Value) {
    let typed: T = serde_json::from_value(original.clone())
        .unwrap_or_else(|e| panic!("{name}: does not deserialize: {e}"));
    let round_tripped = serde_json::to_value(&typed).unwrap();
    let mut lost = Vec::new();
    lost_paths(&original, &round_tripped, name, &mut lost);
    assert!(lost.is_empty(), "{name}: fields lost: {lost:?}");
}

fn check_fixture<T: DeserializeOwned + Serialize>(name: &str) {
    check_value::<T>(name, fixture(name));
}

#[test]
fn every_fetched_response_fixture_round_trips() {
    check_fixture::<AckResponse>("acknowledgeTriggerInboxMessages");
    check_fixture::<StoredActionsCreateResponse>("createStoredAction");
    check_fixture::<ActionRunResult>("getActionRunResult");
    check_fixture::<StoredActionRecord>("getStoredAction");
    check_fixture::<StoredActionResult>("getStoredActionRun");
    check_fixture::<LeaseResponse>("leaseTriggerInboxMessages");
    check_fixture::<StoredActionRecordListResponse>("listStoredActions");
    check_fixture::<ReleaseResponse>("releaseTriggerInboxMessages");
    check_fixture::<StoredActionsRunResponse>("runStoredAction");
    check_fixture::<StoredActionRecord>("updateStoredAction");
}

#[test]
fn tables_and_trigger_inbox_responses_round_trip() {
    let table_obj = json!({
        "id": "01J00000000000000000000001",
        "kind": "table",
        "name": "Orders",
        "description": "Order queue",
        "slug": "orders",
        "created_at": "2026-01-01T00:00:00Z",
        "edited_at": "2026-01-01T00:00:00Z",
    });
    let record_obj = json!({
        "id": "01J00000000000000000000002",
        "data": { "f1": "SO-1001", "f2": "open" },
        "created_at": "2026-01-01T00:00:00Z",
        "edited_at": "2026-01-01T00:00:00Z",
    });
    let field_obj = json!({
        "id": 1,
        "name": "Order ID",
        "type": "text",
        "source_field": { "id": 2, "name": "Origin" },
    });

    check_value::<V2ListTablesResponse>(
        "listTables",
        json!({
            "results": [table_obj.clone()],
            "meta": { "count": 1, "limit": 10, "offset": 0 },
            "links": { "next": null, "prev": null },
        }),
    );
    check_value::<V2GetTableResponse>("getTable", json!({ "results": table_obj.clone() }));
    check_value::<V2CreateTableResponse>(
        "createTable",
        json!({
            "results": table_obj.clone(),
            "meta": { "newly_created": true },
        }),
    );
    check_value::<V2UpdateTableResponse>("updateTable", json!({ "results": table_obj }));
    check_value::<V2DeleteTableResponse>("deleteTable", json!({ "results": { "success": true } }));
    check_value::<V2ListTableFieldsResponse>(
        "listTableFields",
        json!({
            "results": [field_obj.clone()],
            "meta": { "count": 1, "limit": 200, "offset": 0 },
        }),
    );
    check_value::<V2CreateFieldsResponse>(
        "createTableFields",
        json!({
            "results": [{
                "field": field_obj.clone(),
                "matched_existing": false,
            }],
        }),
    );
    check_value::<V2UpdateFieldsResponse>(
        "updateTableFields",
        json!({
            "results": [field_obj.clone()],
            "meta": { "did_change": true },
        }),
    );
    check_value::<V2DeleteFieldsResponse>(
        "deleteTableFields",
        json!({
            "results": [field_obj],
            "meta": { "did_change": true },
        }),
    );
    check_value::<V2QueryTableRecordsResponse>(
        "queryTableRecords",
        json!({
            "results": [record_obj.clone()],
            "meta": { "next_cursor": "cur-2" },
            "links": { "next": "https://api.zapier.com/tables/v2/tables/t1/records/query?cursor=cur-2" },
        }),
    );
    check_value::<V2GetTableRecordResponse>(
        "getTableRecord",
        json!({ "results": record_obj.clone() }),
    );
    check_value::<V2CreateTableRecordsResponse>(
        "createTableRecords",
        json!({ "results": [record_obj.clone()] }),
    );
    check_value::<V2UpdateTableRecordsResponse>(
        "updateTableRecords",
        json!({ "results": [record_obj.clone()] }),
    );
    check_value::<V2DeleteTableRecordsResponse>(
        "deleteTableRecords",
        json!({ "results": [record_obj] }),
    );

    let inbox_obj = json!({
        "id": "019320ab-0000-7000-8000-abcdef012345",
        "key": "order-events",
        "status": "active",
        "created_at": "2026-01-01T00:00:00Z",
        "updated_at": "2026-01-01T00:00:00Z",
    });
    check_value::<Inbox>("getTriggerInbox", inbox_obj.clone());
    check_value::<PaginatedInboxList>(
        "listTriggerInboxes",
        json!({
            "results": [inbox_obj],
            "meta": { "count": 1, "limit": 20, "offset": 0 },
            "links": { "next": null, "prev": null },
        }),
    );
    check_value::<PaginatedMessageList>(
        "listTriggerInboxMessages",
        json!({
            "results": [{
                "id": "019320ab-0000-7000-8000-abcdef012399",
                "payload": { "order_id": "SO-1001" },
                "status": "pending",
                "created_at": "2026-01-01T00:00:00Z",
            }],
            "links": { "next": null, "prev": null },
        }),
    );
}

#[test]
fn metadata_lists_every_capability_and_side_effects() {
    let info = runtara_agent_zapier::agent_info();
    assert_eq!(info.integration_ids, ["zapier_client_credentials"]);

    let mut ids: Vec<&str> = info.capabilities.iter().map(|c| c.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        [
            "acknowledge-trigger-inbox-messages",
            "create-stored-action",
            "create-table",
            "create-table-fields",
            "create-table-records",
            "create-trigger-inbox",
            "delete-stored-action",
            "delete-table",
            "delete-table-fields",
            "delete-table-records",
            "delete-trigger-inbox",
            "ensure-trigger-inbox",
            "get-action-run-result",
            "get-stored-action",
            "get-stored-action-run",
            "get-table",
            "get-table-record",
            "get-trigger-inbox",
            "lease-trigger-inbox-messages",
            "list-stored-actions",
            "list-table-fields",
            "list-tables",
            "list-trigger-inbox-messages",
            "list-trigger-inboxes",
            "pause-trigger-inbox",
            "query-table-records",
            "release-trigger-inbox-messages",
            "resume-trigger-inbox",
            "run-stored-action",
            "update-stored-action",
            "update-table",
            "update-table-fields",
            "update-table-records",
            "update-trigger-inbox",
        ]
    );

    // `query-table-records` is a POST read and must not be marked as having side effects;
    // leasing/acking/releasing Trigger Inbox messages mutate lease state and must be writes.
    let mut writes: Vec<&str> = info
        .capabilities
        .iter()
        .filter(|c| c.has_side_effects)
        .map(|c| c.id.as_str())
        .collect();
    writes.sort_unstable();
    assert_eq!(
        writes,
        [
            "acknowledge-trigger-inbox-messages",
            "create-stored-action",
            "create-table",
            "create-table-fields",
            "create-table-records",
            "create-trigger-inbox",
            "delete-stored-action",
            "delete-table",
            "delete-table-fields",
            "delete-table-records",
            "delete-trigger-inbox",
            "ensure-trigger-inbox",
            "lease-trigger-inbox-messages",
            "pause-trigger-inbox",
            "release-trigger-inbox-messages",
            "resume-trigger-inbox",
            "run-stored-action",
            "update-stored-action",
            "update-table",
            "update-table-fields",
            "update-table-records",
            "update-trigger-inbox",
        ]
    );

    for capability in &info.capabilities {
        for input in &capability.inputs {
            assert!(
                !input.name.eq_ignore_ascii_case("Authorization"),
                "{}: exposes Authorization input",
                capability.id
            );
            assert_ne!(
                input.name, "connection_id",
                "{}: exposes platform-reserved connection_id input",
                capability.id
            );
        }
        let texts = std::iter::once(&capability.description)
            .chain(capability.inputs.iter().map(|input| &input.description));
        for text in texts.flatten() {
            for tag in ["<code", "<br", "<li", "<td", "<a "] {
                assert!(!text.contains(tag), "{}: {tag} in {text}", capability.id);
            }
        }
    }
}

#[test]
fn stored_actions_metadata_unwraps_data_envelope_into_typed_inputs() {
    let info = runtara_agent_zapier::agent_info();
    let capability = |id: &str| {
        info.capabilities
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("missing capability {id}"))
    };
    let summary = |id: &str| -> Vec<(&str, Option<&str>, &str, bool)> {
        capability(id)
            .inputs
            .iter()
            .map(|f| {
                (
                    f.name.as_str(),
                    f.display_name.as_deref(),
                    f.type_name.as_str(),
                    f.required,
                )
            })
            .collect()
    };

    assert_eq!(
        summary("create-stored-action"),
        [
            ("action_key", Some("Action Key"), "string", true),
            ("action_type", Some("Action Type"), "string", true),
            (
                "app_connection_id",
                Some("App Connection ID"),
                "string",
                false
            ),
            ("inputs", Some("Inputs"), "object", false),
            ("selected_api", Some("Selected API"), "string", true),
        ]
    );
    assert_eq!(
        summary("run-stored-action"),
        [
            ("stored_action_id", Some("Stored Action ID"), "string", true),
            (
                "Zapier-Reference-Id",
                Some("Zapier Reference ID"),
                "string",
                false
            ),
            ("callback_url", Some("Callback URL"), "string", false),
            ("idempotency_id", Some("Idempotency ID"), "string", false),
            ("inputs", Some("Inputs"), "object", false),
            ("page", Some("Page"), "string", false),
        ]
    );
    assert_eq!(
        summary("update-stored-action"),
        [
            ("stored_action_id", Some("Stored Action ID"), "string", true),
            ("action_key", Some("Action Key"), "string", false),
            ("action_type", Some("Action Type"), "string", false),
            ("inputs", Some("Inputs"), "object", false),
        ]
    );

    // Every unwrapped body field must carry its description from Zapier's spec
    // and never expose an opaque `data` wrapper or platform-reserved `connection_id`.
    for id in [
        "create-stored-action",
        "run-stored-action",
        "update-stored-action",
    ] {
        for field in &capability(id).inputs {
            assert_ne!(field.name, "data", "{id}: must not expose `data` envelope");
            assert_ne!(
                field.name, "connection_id",
                "{id}: must not expose platform-reserved `connection_id`"
            );
            if field.name != "stored_action_id" {
                assert!(
                    field
                        .description
                        .as_deref()
                        .is_some_and(|d| !d.trim().is_empty()),
                    "{id}.{}: expected non-empty description",
                    field.name
                );
            }
        }
    }
}

#[test]
fn stored_actions_requests_build_expected_paths_headers_and_queries() {
    let list: ListStoredActionsInput = serde_json::from_value(json!({})).unwrap();
    let req = list.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("GET", "/actions/v1/stored-actions")
    );

    let create: CreateStoredActionInput = serde_json::from_value(json!({
        "app_connection_id": "019320ab-0000-7000-8000-abcdef012345",
        "selected_api": "SlackCLIAPI@1.0.0",
        "action_key": "send_channel_message",
        "action_type": "write",
        "inputs": { "channel": "#ops" },
    }))
    .unwrap();
    let req = create.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("POST", "/actions/v1/stored-actions")
    );
    assert_eq!(
        req.body_json(),
        Some(json!({
            "data": {
                "connection_id": "019320ab-0000-7000-8000-abcdef012345",
                "selected_api": "SlackCLIAPI@1.0.0",
                "action_key": "send_channel_message",
                "action_type": "write",
                "inputs": { "channel": "#ops" },
            }
        }))
    );

    // Explicit `null` on `app_connection_id` is preserved as `"connection_id": null`
    // for authless Zapier apps, while omitting it leaves `"connection_id"` absent.
    let create_authless: CreateStoredActionInput = serde_json::from_value(json!({
        "app_connection_id": null,
        "selected_api": "FormatterCLIAPI@1.0.0",
        "action_key": "text",
        "action_type": "write",
    }))
    .unwrap();
    assert_eq!(
        create_authless.request().unwrap().body_json(),
        Some(json!({
            "data": {
                "connection_id": null,
                "selected_api": "FormatterCLIAPI@1.0.0",
                "action_key": "text",
                "action_type": "write",
            }
        }))
    );

    let create_omitted_conn: CreateStoredActionInput = serde_json::from_value(json!({
        "selected_api": "FormatterCLIAPI@1.0.0",
        "action_key": "text",
        "action_type": "write",
    }))
    .unwrap();
    assert_eq!(
        create_omitted_conn.request().unwrap().body_json(),
        Some(json!({
            "data": {
                "selected_api": "FormatterCLIAPI@1.0.0",
                "action_key": "text",
                "action_type": "write",
            }
        }))
    );

    let get: GetStoredActionInput =
        serde_json::from_value(json!({ "stored_action_id": "sa/1 2" })).unwrap();
    let req = get.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("GET", "/actions/v1/stored-actions/sa%2F1%202")
    );

    let update: UpdateStoredActionInput = serde_json::from_value(json!({
        "stored_action_id": "sa-1",
        "action_key": "send_channel_message",
        "action_type": "write",
        "inputs": { "channel": "#alerts" },
    }))
    .unwrap();
    let req = update.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("PATCH", "/actions/v1/stored-actions/sa-1")
    );
    assert_eq!(
        req.body_json(),
        Some(json!({
            "data": {
                "action_key": "send_channel_message",
                "action_type": "write",
                "inputs": { "channel": "#alerts" },
            }
        }))
    );

    let delete: DeleteStoredActionInput =
        serde_json::from_value(json!({ "stored_action_id": ".." })).unwrap();
    let req = delete.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("DELETE", "/actions/v1/stored-actions/%2E%2E")
    );

    let run: RunStoredActionInput = serde_json::from_value(json!({
        "stored_action_id": "sa-1",
        "Zapier-Reference-Id": "019320ab-0000-7000-8000-abcdef012345",
        "callback_url": "https://example.com/hooks/zapier",
        "idempotency_id": "019320ab-0000-7000-8000-abcdef012399",
        "inputs": { "text": "hello" },
        "page": "cursor-2",
    }))
    .unwrap();
    let req = run.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("POST", "/actions/v1/stored-actions/sa-1/run")
    );
    assert_eq!(
        req.header_pairs(),
        [(
            "Zapier-Reference-Id".to_string(),
            "019320ab-0000-7000-8000-abcdef012345".to_string()
        )]
    );
    assert_eq!(
        req.body_json(),
        Some(json!({
            "data": {
                "callback_url": "https://example.com/hooks/zapier",
                "idempotency_id": "019320ab-0000-7000-8000-abcdef012399",
                "inputs": { "text": "hello" },
                "page": "cursor-2",
            }
        }))
    );

    let get_run: GetStoredActionRunInput = serde_json::from_value(json!({
        "stored_action_id": "sa-1",
        "run_id": "run-7",
    }))
    .unwrap();
    let req = get_run.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("GET", "/actions/v1/stored-actions/sa-1/runs/run-7")
    );

    let result: GetActionRunResultInput = serde_json::from_value(json!({
        "run_id": "run-7",
        "wait_seconds": 15,
    }))
    .unwrap();
    let req = result.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("GET", "/actions/v2/runs/run-7")
    );
    assert_eq!(
        req.query_pairs(),
        [("wait_seconds".to_string(), "15".to_string())]
    );
}

#[test]
fn tables_requests_build_expected_paths_headers_queries_and_bodies() {
    let list_tables: ListTablesInput =
        serde_json::from_value(json!({ "q": "orders", "limit": 20 })).unwrap();
    let req = list_tables.request().unwrap();
    assert_eq!((req.method(), req.path()), ("GET", "/tables/v2/tables"));
    assert_eq!(
        req.query_pairs(),
        [
            ("q".to_string(), "orders".to_string()),
            ("limit".to_string(), "20".to_string()),
        ]
    );

    let create_table: CreateTableInput = serde_json::from_value(json!({
        "kind": "table",
        "name": "Orders",
        "slug": "orders",
    }))
    .unwrap();
    let req = create_table.request().unwrap();
    assert_eq!((req.method(), req.path()), ("POST", "/tables/v2/tables"));
    assert_eq!(
        req.body_json(),
        Some(json!({ "kind": "table", "name": "Orders", "slug": "orders" }))
    );

    let get_table: GetTableInput = serde_json::from_value(json!({ "table_id": "tbl-1" })).unwrap();
    let req = get_table.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("GET", "/tables/v2/tables/tbl-1")
    );

    let update_table: UpdateTableInput = serde_json::from_value(json!({
        "table_id": "tbl-1",
        "table": { "name": "Orders v2" },
    }))
    .unwrap();
    let req = update_table.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("PATCH", "/tables/v2/tables/tbl-1")
    );

    let delete_table: DeleteTableInput = serde_json::from_value(json!({
        "table_id": "tbl-1",
        "on_conflict": "ignore",
    }))
    .unwrap();
    let req = delete_table.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("DELETE", "/tables/v2/tables/tbl-1")
    );
    assert_eq!(
        req.query_pairs(),
        [("on_conflict".to_string(), "ignore".to_string())]
    );

    let list_fields: ListTableFieldsInput =
        serde_json::from_value(json!({ "table_id": "tbl-1", "limit": 50 })).unwrap();
    let req = list_fields.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("GET", "/tables/v2/tables/tbl-1/fields")
    );

    let create_fields: CreateTableFieldsInput = serde_json::from_value(json!({
        "table_id": "tbl-1",
        "new_fields": [{ "name": "Status", "type": "text" }],
    }))
    .unwrap();
    let req = create_fields.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("POST", "/tables/v2/tables/tbl-1/fields")
    );

    let update_fields: UpdateTableFieldsInput = serde_json::from_value(json!({
        "table_id": "tbl-1",
        "updated_fields": [{ "id": 1, "name": "Order Status" }],
    }))
    .unwrap();
    let req = update_fields.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("PATCH", "/tables/v2/tables/tbl-1/fields")
    );

    let delete_fields: DeleteTableFieldsInput = serde_json::from_value(json!({
        "table_id": "tbl-1",
        "field_ids": [1, 2],
    }))
    .unwrap();
    let req = delete_fields.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("DELETE", "/tables/v2/tables/tbl-1/fields")
    );
    assert_eq!(req.body_json(), Some(json!({ "field_ids": [1, 2] })));

    let query: QueryTableRecordsInput = serde_json::from_value(json!({
        "table_id": "tbl-1",
        "cursor": "cur-1",
        "limit": 100,
        "filters": [{ "key": "f1", "operator": "exact", "value": "open" }],
    }))
    .unwrap();
    let req = query.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("POST", "/tables/v2/tables/tbl-1/records/query")
    );
    assert_eq!(
        req.body_json(),
        Some(json!({
            "filters": [{ "key": "f1", "operator": "exact", "value": "open" }],
            "limit": 100,
        }))
    );

    let get_record: GetTableRecordInput = serde_json::from_value(json!({
        "table_id": "tbl-1",
        "record_id": "rec-1",
        "annotate_linked_source": false,
    }))
    .unwrap();
    let req = get_record.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("GET", "/tables/v2/tables/tbl-1/records/rec-1")
    );

    let create_records: CreateTableRecordsInput = serde_json::from_value(json!({
        "table_id": "tbl-1",
        "Idempotency-Key": "idem-1",
        "new_records": [{ "data": { "f1": "open" } }],
    }))
    .unwrap();
    let req = create_records.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("POST", "/tables/v2/tables/tbl-1/records")
    );
    assert_eq!(
        req.header_pairs(),
        [("Idempotency-Key".to_string(), "idem-1".to_string())]
    );

    let update_records: UpdateTableRecordsInput = serde_json::from_value(json!({
        "table_id": "tbl-1",
        "Idempotency-Key": "idem-2",
        "updated_records": [{ "id": "rec-1", "data": { "f1": "closed" } }],
    }))
    .unwrap();
    let req = update_records.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("PATCH", "/tables/v2/tables/tbl-1/records")
    );

    let delete_records: DeleteTableRecordsInput = serde_json::from_value(json!({
        "table_id": "tbl-1",
        "Idempotency-Key": "idem-3",
        "record_ids": ["rec-1", "rec-2"],
    }))
    .unwrap();
    let req = delete_records.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("DELETE", "/tables/v2/tables/tbl-1/records")
    );
}

#[test]
fn trigger_inbox_requests_build_expected_paths_headers_and_bodies() {
    let list: ListTriggerInboxesInput =
        serde_json::from_value(json!({ "status": "active", "limit": 10 })).unwrap();
    let req = list.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("GET", "/trigger-inbox/v1/inboxes")
    );
    assert_eq!(
        req.query_pairs(),
        [
            ("limit".to_string(), "10".to_string()),
            ("status".to_string(), "active".to_string()),
        ]
    );

    let create: CreateTriggerInboxInput = serde_json::from_value(json!({
        "key": "orders-hook",
        "Zapier-Correlation-Id": "019320ab-0000-7000-8000-abcdef012345",
        "subscription": {
            "app_key": "ZapierWebhookCLIAPI",
            "trigger_key": "catch_hook",
        },
    }))
    .unwrap();
    let req = create.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("POST", "/trigger-inbox/v1/inboxes")
    );
    assert_eq!(
        req.header_pairs(),
        [(
            "Zapier-Correlation-Id".to_string(),
            "019320ab-0000-7000-8000-abcdef012345".to_string()
        )]
    );

    let ensure: EnsureTriggerInboxInput = serde_json::from_value(json!({
        "key": "orders-hook",
        "subscription": {
            "app_key": "ZapierWebhookCLIAPI",
            "trigger_key": "catch_hook",
        },
    }))
    .unwrap();
    let req = ensure.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("PUT", "/trigger-inbox/v1/inboxes")
    );

    let get: GetTriggerInboxInput = serde_json::from_value(json!({ "id": "inb-1" })).unwrap();
    let req = get.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("GET", "/trigger-inbox/v1/inboxes/inb-1")
    );

    let update: UpdateTriggerInboxInput = serde_json::from_value(json!({
        "id": "inb-1",
        "notification_url": null,
    }))
    .unwrap();
    let req = update.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("PATCH", "/trigger-inbox/v1/inboxes/inb-1")
    );

    let pause: PauseTriggerInboxInput = serde_json::from_value(json!({ "id": "inb-1" })).unwrap();
    let req = pause.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("POST", "/trigger-inbox/v1/inboxes/inb-1/pause")
    );

    let resume: ResumeTriggerInboxInput = serde_json::from_value(json!({ "id": "inb-1" })).unwrap();
    let req = resume.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("POST", "/trigger-inbox/v1/inboxes/inb-1/resume")
    );

    let delete: DeleteTriggerInboxInput = serde_json::from_value(json!({ "id": "inb-1" })).unwrap();
    let req = delete.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("DELETE", "/trigger-inbox/v1/inboxes/inb-1")
    );

    let msgs: ListTriggerInboxMessagesInput = serde_json::from_value(json!({
        "inbox_id": "inb-1",
        "cursor": "cur-9",
    }))
    .unwrap();
    let req = msgs.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("GET", "/trigger-inbox/v1/inboxes/inb-1/messages")
    );
    assert_eq!(
        req.query_pairs(),
        [("cursor".to_string(), "cur-9".to_string())]
    );

    let lease: LeaseTriggerInboxMessagesInput = serde_json::from_value(json!({
        "inbox_id": "inb-1",
        "lease_limit": 5,
        "lease_seconds": 120,
    }))
    .unwrap();
    let req = lease.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("POST", "/trigger-inbox/v1/inboxes/inb-1/messages/lease")
    );
    assert_eq!(
        req.body_json(),
        Some(json!({ "lease_limit": 5, "lease_seconds": 120 }))
    );

    let ack: AcknowledgeTriggerInboxMessagesInput = serde_json::from_value(json!({
        "inbox_id": "inb-1",
        "lease_id": "lease-1",
        "message_ids": ["msg-1"],
    }))
    .unwrap();
    let req = ack.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("POST", "/trigger-inbox/v1/inboxes/inb-1/messages/ack")
    );

    let release: ReleaseTriggerInboxMessagesInput = serde_json::from_value(json!({
        "inbox_id": "inb-1",
        "lease_id": "lease-1",
    }))
    .unwrap();
    let req = release.request().unwrap();
    assert_eq!(
        (req.method(), req.path()),
        ("POST", "/trigger-inbox/v1/inboxes/inb-1/messages/release")
    );
}

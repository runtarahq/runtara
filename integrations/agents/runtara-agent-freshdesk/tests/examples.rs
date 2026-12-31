// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Fixture round-trip tests, metadata verification, request builder assertions,
//! and Freshdesk error-envelope mapping tests.

use std::collections::HashMap;

use runtara_agent_freshdesk::{
    AddTicketNoteInput, Agent, Company, CompanySearchResponse, Contact, ContactSearchResponse,
    Conversation, CreateTicketInput, DeleteCompanyInput, DeleteContactInput, DeleteTicketInput,
    GetCurrentAgentInput, GetTicketInput, Group, ListTicketFieldsInput, ReplyToTicketInput,
    SearchCompaniesInput, SearchContactsInput, SearchTicketsInput, Ticket, TicketField,
    TicketSearchResponse, UpdateTicketInput, kit,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn lost_paths(original: &Value, round_tripped: &Value, at: &str, lost: &mut Vec<String>) {
    match (original, round_tripped) {
        (Value::Object(a), Value::Object(b)) => {
            for (key, value) in a {
                let path = format!("{at}.{key}");
                match b.get(key) {
                    Some(other) => lost_paths(value, other, &path, lost),
                    None if !value.is_null() => lost.push(path),
                    None => {}
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if a.len() != b.len() {
                lost.push(format!("{at}: {} items became {}", a.len(), b.len()));
            }
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                lost_paths(x, y, &format!("{at}[{i}]"), lost);
            }
        }
        _ => {}
    }
}

fn changed_values(original: &Value, round_tripped: &Value, at: &str, changed: &mut Vec<String>) {
    match (original, round_tripped) {
        (Value::Object(a), Value::Object(b)) => {
            for (key, value) in a {
                if let Some(other) = b.get(key) {
                    changed_values(value, other, &format!("{at}.{key}"), changed);
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                changed_values(x, y, &format!("{at}[{i}]"), changed);
            }
        }
        (a, b) if a != b => changed.push(format!("{at}: {a} became {b}")),
        _ => {}
    }
}

fn check<T: DeserializeOwned + Serialize>(name: &str, original: &str) {
    let original: Value = serde_json::from_str(original).unwrap();
    let typed: T = serde_json::from_value(original.clone())
        .unwrap_or_else(|e| panic!("{name}: does not decode: {e}"));
    let round_tripped = serde_json::to_value(&typed).unwrap();
    let mut problems = Vec::new();
    lost_paths(&original, &round_tripped, name, &mut problems);
    changed_values(&original, &round_tripped, name, &mut problems);
    assert!(problems.is_empty(), "{name}:\n{}", problems.join("\n"));
}

macro_rules! answers {
    ($($test:ident: $file:literal => $type:ty),* $(,)?) => {
        $(#[test]
        fn $test() {
            check::<$type>($file, include_str!(concat!("fixtures/", $file, ".json")));
        })*
    };
}

answers! {
    list_tickets: "listTickets" => Vec<Ticket>,
    get_ticket: "getTicket" => Ticket,
    create_ticket: "createTicket" => Ticket,
    update_ticket: "updateTicket" => Ticket,
    search_tickets: "searchTickets" => TicketSearchResponse,
    list_ticket_conversations: "listTicketConversations" => Vec<Conversation>,
    reply_to_ticket: "replyToTicket" => Conversation,
    add_ticket_note: "addTicketNote" => Conversation,
    list_contacts: "listContacts" => Vec<Contact>,
    get_contact: "getContact" => Contact,
    create_contact: "createContact" => Contact,
    update_contact: "updateContact" => Contact,
    search_contacts: "searchContacts" => ContactSearchResponse,
    list_companies: "listCompanies" => Vec<Company>,
    get_company: "getCompany" => Company,
    create_company: "createCompany" => Company,
    update_company: "updateCompany" => Company,
    search_companies: "searchCompanies" => CompanySearchResponse,
    list_groups: "listGroups" => Vec<Group>,
    list_ticket_fields: "listTicketFields" => Vec<TicketField>,
    get_current_agent: "getCurrentAgent" => Agent,
}

#[test]
fn metadata_lists_every_operation_and_side_effect_flag() {
    let info = runtara_agent_freshdesk::agent_info();
    assert_eq!(info.id, "freshdesk");
    assert_eq!(info.integration_ids, ["freshdesk_api_key"]);

    let mut ids: Vec<&str> = info.capabilities.iter().map(|c| c.id.as_str()).collect();
    ids.sort_unstable();
    let mut expected = vec![
        "add-ticket-note",
        "create-company",
        "create-contact",
        "create-ticket",
        "delete-company",
        "delete-contact",
        "delete-ticket",
        "get-company",
        "get-contact",
        "get-current-agent",
        "get-ticket",
        "list-companies",
        "list-contacts",
        "list-groups",
        "list-ticket-conversations",
        "list-ticket-fields",
        "list-tickets",
        "reply-to-ticket",
        "search-companies",
        "search-contacts",
        "search-tickets",
        "update-company",
        "update-contact",
        "update-ticket",
    ];
    expected.sort_unstable();
    assert_eq!(ids, expected);

    for capability in &info.capabilities {
        let writes = ["create-", "update-", "delete-", "reply-", "add-"]
            .iter()
            .any(|prefix| capability.id.starts_with(prefix));
        assert_eq!(capability.has_side_effects, writes, "{}", capability.id);
    }
}

fn input<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

#[test]
fn create_and_update_ticket_requests_map_wire_names_and_nullables() {
    let create = input::<CreateTicketInput>(json!({
        "subject": "Order issue",
        "description": "<div>Package arrived damaged.</div>",
        "email": "alice@example.com",
        "status": 2,
        "priority": 3,
        "ticket_type": "Incident",
        "tags": ["shipping"],
        "custom_fields": { "cf_order_id": "ORD-1" },
    }))
    .request()
    .unwrap();
    assert_eq!(create.method(), "POST");
    assert_eq!(create.path(), "/api/v2/tickets");
    assert_eq!(
        create.body_json().unwrap(),
        json!({
            "subject": "Order issue",
            "description": "<div>Package arrived damaged.</div>",
            "email": "alice@example.com",
            "status": 2,
            "priority": 3,
            "type": "Incident",
            "tags": ["shipping"],
            "custom_fields": { "cf_order_id": "ORD-1" },
        })
    );

    assert!(
        serde_json::from_value::<CreateTicketInput>(json!({
            "subject": "Missing status and priority",
            "description": "<div>Required by Freshdesk API v2.</div>",
            "email": "alice@example.com",
        }))
        .is_err()
    );

    let update = input::<UpdateTicketInput>(json!({
        "id": 101,
        "status": 4,
        "responder_id": null,
        "ticket_type": null,
    }))
    .request()
    .unwrap();
    assert_eq!(update.method(), "PUT");
    assert_eq!(update.path(), "/api/v2/tickets/101");
    assert_eq!(
        update.body_json().unwrap(),
        json!({
            "status": 4,
            "responder_id": null,
            "type": null,
        })
    );

    let get_req = input::<GetTicketInput>(json!({
        "id": 101,
        "include": "requester,stats",
    }))
    .request()
    .unwrap();
    assert_eq!(get_req.method(), "GET");
    assert_eq!(get_req.path(), "/api/v2/tickets/101");
    assert_eq!(
        get_req.query_pairs(),
        &[("include".to_string(), "requester,stats".to_string())]
    );
}

#[test]
fn search_queries_auto_quote_unquoted_filters_and_preserve_quoted_ones() {
    let unquoted = input::<SearchTicketsInput>(json!({
        "query": "status:2 AND priority:3",
        "page": 2,
    }))
    .request()
    .unwrap();
    assert_eq!(unquoted.method(), "GET");
    assert_eq!(unquoted.path(), "/api/v2/search/tickets");
    assert_eq!(
        unquoted.query_pairs(),
        &[
            (
                "query".to_string(),
                "\"status:2 AND priority:3\"".to_string()
            ),
            ("page".to_string(), "2".to_string()),
        ]
    );

    let already_quoted = input::<SearchContactsInput>(json!({
        "query": "  \"company_id:5001\"  ",
    }))
    .request()
    .unwrap();
    assert_eq!(already_quoted.path(), "/api/v2/search/contacts");
    assert_eq!(
        already_quoted.query_pairs(),
        &[("query".to_string(), "\"company_id:5001\"".to_string())]
    );

    let company_search = input::<SearchCompaniesInput>(json!({
        "query": "domain:'example.com'",
    }))
    .request()
    .unwrap();
    assert_eq!(company_search.path(), "/api/v2/search/companies");
    assert_eq!(
        company_search.query_pairs(),
        &[("query".to_string(), "\"domain:'example.com'\"".to_string())]
    );
}

#[test]
fn conversations_fields_deletes_and_current_agent_build_expected_requests() {
    let reply = input::<ReplyToTicketInput>(json!({
        "id": 42,
        "body": "<p>Thanks for reaching out.</p>",
        "cc_emails": ["watcher@example.com"],
    }))
    .request()
    .unwrap();
    assert_eq!(reply.method(), "POST");
    assert_eq!(reply.path(), "/api/v2/tickets/42/reply");
    assert_eq!(
        reply.body_json().unwrap(),
        json!({
            "body": "<p>Thanks for reaching out.</p>",
            "cc_emails": ["watcher@example.com"],
        })
    );

    let note = input::<AddTicketNoteInput>(json!({
        "id": 42,
        "body": "<p>Internal note.</p>",
        "private": true,
    }))
    .request()
    .unwrap();
    assert_eq!(note.method(), "POST");
    assert_eq!(note.path(), "/api/v2/tickets/42/notes");
    assert_eq!(
        note.body_json().unwrap(),
        json!({
            "body": "<p>Internal note.</p>",
            "private": true,
        })
    );

    let fields = input::<ListTicketFieldsInput>(json!({
        "field_type": "default_status",
    }))
    .request()
    .unwrap();
    assert_eq!(fields.path(), "/api/v2/ticket_fields");
    assert_eq!(
        fields.query_pairs(),
        &[("type".to_string(), "default_status".to_string())]
    );

    let me = input::<GetCurrentAgentInput>(json!({})).request().unwrap();
    assert_eq!(me.method(), "GET");
    assert_eq!(me.path(), "/api/v2/agents/me");

    assert_eq!(
        input::<DeleteTicketInput>(json!({ "id": 10 }))
            .request()
            .unwrap()
            .path(),
        "/api/v2/tickets/10"
    );
    assert_eq!(
        input::<DeleteContactInput>(json!({ "id": 20 }))
            .request()
            .unwrap()
            .path(),
        "/api/v2/contacts/20"
    );
    assert_eq!(
        input::<DeleteCompanyInput>(json!({ "id": 30 }))
            .request()
            .unwrap()
            .path(),
        "/api/v2/companies/30"
    );
}

fn response(status: u16, headers: &[(&str, &str)], body: &str) -> runtara_http::HttpResponse {
    runtara_http::HttpResponse {
        status,
        headers: headers
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect::<HashMap<_, _>>(),
        body: body.as_bytes().to_vec(),
    }
}

#[test]
fn kit_decodes_204_and_maps_freshdesk_and_proxy_errors() {
    let empty_delete = response(204, &[], "");
    let decoded: Value =
        kit::decode(&empty_delete, "DELETE", "/api/v2/tickets/101", "FRESHDESK").unwrap();
    assert_eq!(decoded, Value::Null);

    // 400 validation envelope with field + code.
    let validation = response(
        400,
        &[("content-type", "application/json")],
        r#"{"description":"Validation failed","errors":[{"field":"email","message":"It should be/is a mandatory field","code":"missing_field"}]}"#,
    );
    let err = kit::decode_error(&validation, "POST", "/api/v2/tickets", "FRESHDESK");
    assert_eq!(err.code, "FRESHDESK_REQUEST_FAILED");
    assert_eq!(err.category, "permanent");
    assert!(err.message.contains("Validation failed"));
    assert!(
        err.message
            .contains("email: It should be/is a mandatory field (missing_field)")
    );
    assert_eq!(err.attributes["error_field"], json!("email"));
    assert_eq!(err.attributes["error_code"], json!("missing_field"));

    // 401 vs 403 separation.
    let unauth = response(
        401,
        &[("content-type", "application/json")],
        r#"{"code":"invalid_credentials","message":"You have to be logged in to perform this action."}"#,
    );
    let err = kit::decode_error(&unauth, "GET", "/api/v2/tickets", "FRESHDESK");
    assert_eq!(err.code, "FRESHDESK_UNAUTHORIZED");
    assert_eq!(err.category, "permanent");
    assert_eq!(err.attributes["error_code"], json!("invalid_credentials"));

    let forbidden = response(
        403,
        &[("content-type", "application/json")],
        r#"{"code":"access_denied","message":"You are not authorized to perform this action."}"#,
    );
    let err = kit::decode_error(&forbidden, "DELETE", "/api/v2/tickets/1", "FRESHDESK");
    assert_eq!(err.code, "FRESHDESK_FORBIDDEN");
    assert_eq!(err.category, "permanent");

    // 404 with empty body omits trailing colon.
    let not_found = response(404, &[], "");
    let err = kit::decode_error(&not_found, "GET", "/api/v2/tickets/999", "FRESHDESK");
    assert_eq!(err.code, "FRESHDESK_NOT_FOUND");
    assert_eq!(err.message, "FRESHDESK HTTP 404 at /api/v2/tickets/999");

    // 409 conflict.
    let conflict = response(
        409,
        &[("content-type", "application/json")],
        r#"{"description":"Validation failed","errors":[{"field":"email","message":"Value already exists","code":"duplicate_value"}]}"#,
    );
    let err = kit::decode_error(&conflict, "POST", "/api/v2/contacts", "FRESHDESK");
    assert_eq!(err.code, "FRESHDESK_CONFLICT");

    // 429 rate limit with Retry-After seconds (and overflow saturation).
    let rate_limited = response(429, &[("Retry-After", "45")], "");
    let err = kit::decode_error(&rate_limited, "GET", "/api/v2/tickets", "FRESHDESK");
    assert_eq!(err.code, "FRESHDESK_RATE_LIMITED");
    assert_eq!(err.category, "transient");
    assert_eq!(err.retry_after_ms, Some(45_000));

    let overflow_retry = response(429, &[("Retry-After", "18446744073709551615")], "");
    let err = kit::decode_error(&overflow_retry, "GET", "/api/v2/tickets", "FRESHDESK");
    assert_eq!(err.retry_after_ms, Some(u64::MAX));

    // 5xx: read is transient upstream error; write is permanent OUTCOME_UNKNOWN.
    let upstream = response(502, &[], "Bad Gateway");
    assert_eq!(
        kit::decode_error(&upstream, "GET", "/api/v2/tickets", "FRESHDESK").code,
        "FRESHDESK_UPSTREAM_ERROR"
    );
    assert_eq!(
        kit::decode_error(&upstream, "GET", "/api/v2/tickets", "FRESHDESK").category,
        "transient"
    );
    let write_5xx = kit::decode_error(&upstream, "POST", "/api/v2/tickets", "FRESHDESK");
    assert_eq!(write_5xx.code, "FRESHDESK_OUTCOME_UNKNOWN");
    assert_eq!(write_5xx.category, "permanent");

    // Network errors: GET retries, POST is OUTCOME_UNKNOWN, HTTP_TOO_LARGE on GET is permanent.
    assert_eq!(
        kit::network_error("GET", "/api/v2/tickets", "FRESHDESK", "timeout").category,
        "transient"
    );
    assert_eq!(
        kit::network_error("POST", "/api/v2/tickets", "FRESHDESK", "timeout").code,
        "FRESHDESK_OUTCOME_UNKNOWN"
    );
    assert_eq!(
        kit::network_error("GET", "/api/v2/tickets", "FRESHDESK", "HTTP_TOO_LARGE").code,
        "FRESHDESK_RESPONSE_TOO_LARGE"
    );

    // Host proxy errors are separated from upstream Freshdesk errors.
    let proxy_missing = response(
        404,
        &[("content-type", "application/json")],
        r#"{"error":"connection missing","code":"CONNECTION_NOT_FOUND"}"#,
    );
    assert_eq!(
        kit::decode_error(&proxy_missing, "GET", "/api/v2/tickets", "FRESHDESK").code,
        "FRESHDESK_MISSING_CONNECTION"
    );
    let proxy_transient_auth = response(
        503,
        &[("content-type", "application/json")],
        r#"{"error":"seal busy","code":"CREDENTIAL_RESOLUTION_FAILED","permanent":false}"#,
    );
    let err = kit::decode_error(
        &proxy_transient_auth,
        "POST",
        "/api/v2/tickets",
        "FRESHDESK",
    );
    assert_eq!(err.code, "FRESHDESK_AUTH_UNAVAILABLE");
    assert_eq!(err.category, "transient");
}

// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The response decoding generated capabilities rely on, with the answers
//! FreshBooks gave a test account.
#![allow(clippy::result_large_err)]

use std::collections::HashMap;

use runtara_agent_freshbooks::{InvoiceResponse, kit};
use serde_json::{Value, json};

fn response(status: u16, body: &str, headers: &[(&str, &str)]) -> runtara_http::HttpResponse {
    runtara_http::HttpResponse {
        status,
        body: body.as_bytes().to_vec(),
        headers: headers
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect::<HashMap<_, _>>(),
    }
}

fn decode<T: serde::de::DeserializeOwned>(
    method: &str,
    response: runtara_http::HttpResponse,
) -> Result<T, kit::AgentError> {
    kit::decode(&response, method, "/invoices/invoices/1", "FRESHBOOKS")
}

fn attr<'a>(err: &'a kit::AgentError, name: &str) -> Option<&'a str> {
    err.attributes.get(name).and_then(Value::as_str)
}

#[test]
fn an_unknown_record_is_not_found() {
    let body = r#"{"response":{"errors":[{"errno":1012,"field":"invoiceid","message":"Invoice not found.","object":"invoice","value":"1"}]}}"#;
    let err = decode::<InvoiceResponse>("GET", response(404, body, &[])).unwrap_err();
    assert_eq!(err.code, "FRESHBOOKS_NOT_FOUND");
    assert_eq!(err.category, "permanent");
    assert!(
        err.message
            .ends_with(": Invoice not found. (field invoiceid, errno 1012)"),
        "{}",
        err.message
    );
    assert_eq!(attr(&err, "errno"), Some("1012"));
    assert_eq!(attr(&err, "field"), Some("invoiceid"));
    assert_eq!(attr(&err, "status_code"), Some("404"));
}

#[test]
fn a_deleted_record_is_not_found_whatever_the_status() {
    let body = r#"{"response":{"errors":[{"errno":1011,"field":"clientid","message":"The resource referred to in the request is deleted.","object":"client","value":"7"}]}}"#;
    let err = decode::<Value>("POST", response(422, body, &[])).unwrap_err();
    assert_eq!(err.code, "FRESHBOOKS_NOT_FOUND");
}

#[test]
fn a_refused_field_is_a_validation_error_naming_it() {
    for (status, body) in [
        // A required field left out.
        (
            422,
            r#"{"response":{"errors":[{"errno":1001,"field":"customerid","message":"'customerid' is a required field.","object":"invoice","value":""}]}}"#,
        ),
        // A value too long.
        (
            413,
            r#"{"response":{"errors":[{"errno":1017,"field":"name","message":"Exceeded maximum length of 15 for field 'name'.","object":"tax","value":"Probe VAT renamed"}]}}"#,
        ),
        // A body FreshBooks cannot read.
        (
            400,
            r#"{"response":{"errors":[{"errno":1005,"field":null,"message":"Expecting value: line 1 column 1 (char 0)","object":null,"value":null}]}}"#,
        ),
    ] {
        let err = decode::<Value>("POST", response(status, body, &[])).unwrap_err();
        assert_eq!(err.code, "FRESHBOOKS_VALIDATION_FAILED", "{status}");
        assert_eq!(err.category, "permanent", "{status}");
        assert!(err.attributes.contains_key("errno"), "{status}");
    }
    let err = decode::<Value>(
        "POST",
        response(
            422,
            r#"{"response":{"errors":[{"errno":1001,"field":"customerid","message":"'customerid' is a required field.","object":"invoice","value":""}]}}"#,
            &[],
        ),
    )
    .unwrap_err();
    assert_eq!(attr(&err, "field"), Some("customerid"));
    assert!(
        err.message.contains("'customerid' is a required field."),
        "{}",
        err.message
    );
}

#[test]
fn every_listed_error_is_in_the_message() {
    let body = json!({"response": {"errors": [
        {"errno": 1001, "field": "amount", "message": "'amount' is a required field."},
        {"errno": 1001, "field": "date", "message": "'date' is a required field."},
    ]}})
    .to_string();
    let err = decode::<Value>("POST", response(422, &body, &[])).unwrap_err();
    assert!(
        err.message.ends_with(
            ": 'amount' is a required field. (field amount, errno 1001); \
             'date' is a required field. (field date, errno 1001)"
        ),
        "{}",
        err.message
    );
}

#[test]
fn errors_in_a_2xx_answer_are_still_errors() {
    let body = r#"{"response":{"errors":[{"errno":1004,"field":"invoiceid","message":"Invalid value '1' for field 'invoiceid'.","object":"payment","value":"1"}]}}"#;
    let err = decode::<Value>("POST", response(200, body, &[])).unwrap_err();
    assert_eq!(err.code, "FRESHBOOKS_VALIDATION_FAILED");
}

#[test]
fn a_method_freshbooks_does_not_take_is_refused() {
    let body = r#"{"response":{"errors":[{"message":"405 Method Not Allowed: The method is not allowed for the requested URL.","errno":405}]}}"#;
    let err = decode::<Value>("DELETE", response(405, body, &[])).unwrap_err();
    assert_eq!(err.code, "FRESHBOOKS_REQUEST_FAILED");
    assert!(
        err.message.contains("405 Method Not Allowed"),
        "{}",
        err.message
    );
}

#[test]
fn a_body_that_is_no_freshbooks_error_is_shown_as_it_is() {
    let err = decode::<Value>("GET", response(502, "<html>Bad gateway</html>", &[])).unwrap_err();
    assert_eq!(err.code, "FRESHBOOKS_UPSTREAM_ERROR");
    assert_eq!(err.category, "transient");
    assert!(
        err.message.contains("<html>Bad gateway</html>"),
        "{}",
        err.message
    );
}

#[test]
fn a_5xx_on_a_write_is_an_unknown_outcome() {
    let err = decode::<Value>("POST", response(500, "{}", &[])).unwrap_err();
    assert_eq!(err.code, "FRESHBOOKS_OUTCOME_UNKNOWN");
    assert_eq!(err.category, "permanent");
}

#[test]
fn a_rate_limited_request_is_retried_after_freshbooks_says() {
    let err = decode::<Value>("POST", response(429, "", &[("Retry-After", "31")])).unwrap_err();
    assert_eq!(err.code, "FRESHBOOKS_RATE_LIMITED");
    assert_eq!(err.category, "transient");
    assert_eq!(err.retry_after_ms, Some(31_000));
}

#[test]
fn retry_after_on_a_success_is_ignored() {
    // FreshBooks sends its rate-limit window's reset as Retry-After on every
    // answer, 200s included.
    let body = include_str!("fixtures/createInvoice.json");
    let invoice: InvoiceResponse =
        decode("POST", response(200, body, &[("retry-after", "31")])).unwrap();
    assert!(invoice.response.is_some());
}

#[test]
fn a_concurrent_change_is_worth_sending_again() {
    let err = decode::<Value>("PUT", response(409, "{}", &[])).unwrap_err();
    assert_eq!(err.code, "FRESHBOOKS_CONFLICT");
    assert_eq!(err.category, "transient");
}

#[test]
fn a_refused_token_names_the_scopes() {
    let err = decode::<Value>("GET", response(403, "{}", &[])).unwrap_err();
    assert_eq!(err.code, "FRESHBOOKS_UNAUTHORIZED");
    assert!(err.message.contains("Scopes"), "{}", err.message);
}

#[test]
fn a_write_whose_answer_cannot_be_read_names_the_record() {
    // The schema types `id` as a number; an answer that breaks it still says
    // which record the write made.
    let body = r#"{"response":{"result":{"invoice":{"id":269111,"amount":"not money"}}}}"#;
    let err = decode::<InvoiceResponse>("POST", response(200, body, &[])).unwrap_err();
    assert_eq!(err.code, "FRESHBOOKS_OUTCOME_UNKNOWN");
    assert_eq!(attr(&err, "id"), Some("269111"));
    let err = decode::<InvoiceResponse>("GET", response(200, body, &[])).unwrap_err();
    assert_eq!(err.code, "FRESHBOOKS_INVALID_RESPONSE");
}

#[test]
fn freshbooks_errors_are_read_from_its_envelope_only() {
    assert!(kit::freshbooks_errors(&json!({"response": {"result": {}}})).is_empty());
    assert!(kit::freshbooks_errors(&json!({"errors": [{"message": "x"}]})).is_empty());
    let errors = kit::freshbooks_errors(&json!({"response": {"errors": [
        {"errno": 1012, "field": "", "message": "Gone."},
    ]}}));
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].field, None);
    assert_eq!(errors[0].to_string(), "Gone. (errno 1012)");
}

#[test]
fn a_connection_without_an_account_sends_nothing_and_says_so() {
    // The host's proxy refuses a connection with no base URL: no account.
    let body = r#"{"error":"CONNECTION_BASE_URL_REQUIRED","message":"Connection 'c' has no base URL","connection_id":"c"}"#;
    for method in ["POST", "GET"] {
        let err = decode::<Value>(method, response(502, body, &[])).unwrap_err();
        assert_eq!(err.code, "FRESHBOOKS_ACCOUNT_REQUIRED", "{method}");
        assert_eq!(err.category, "permanent", "{method}");
        assert!(err.message.contains("Nothing was sent"), "{}", err.message);
    }
}

#[test]
fn a_refused_authorization_sends_nothing() {
    let permanent = r#"{"error":"Credential resolution failed","code":"CREDENTIAL_RESOLUTION_FAILED","permanent":true}"#;
    let err = decode::<Value>("POST", response(401, permanent, &[])).unwrap_err();
    assert_eq!(err.code, "FRESHBOOKS_UNAUTHORIZED");
    assert!(
        err.message.contains("authorize the connection again"),
        "{}",
        err.message
    );
    // No token could be had: nothing was sent, so a write is worth trying again.
    let transient = r#"{"error":"Credential resolution failed","code":"CREDENTIAL_RESOLUTION_FAILED","permanent":false}"#;
    let err = decode::<Value>("POST", response(502, transient, &[])).unwrap_err();
    assert_eq!(err.code, "FRESHBOOKS_AUTH_UNAVAILABLE");
    assert_eq!(err.category, "transient");
}

#[test]
fn an_answer_too_large_to_hand_over_was_still_carried_out() {
    let body = r#"{"error":"Upstream response exceeds byte limit","code":"RESPONSE_TOO_LARGE"}"#;
    let err = decode::<Value>("POST", response(413, body, &[])).unwrap_err();
    assert_eq!(err.code, "FRESHBOOKS_OUTCOME_UNKNOWN");
    let err = decode::<Value>("GET", response(413, body, &[])).unwrap_err();
    assert_eq!(err.code, "FRESHBOOKS_RESPONSE_TOO_LARGE");
    assert!(err.message.contains("per_page"), "{}", err.message);
}

#[test]
fn a_missing_connection_is_named() {
    let body = r#"{"error":"Connection 'c' not found","code":"CONNECTION_NOT_FOUND"}"#;
    let err = decode::<Value>("GET", response(404, body, &[])).unwrap_err();
    assert_eq!(err.code, "FRESHBOOKS_MISSING_CONNECTION");
}

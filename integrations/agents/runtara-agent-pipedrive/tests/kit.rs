// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request builder and response decoding generated capabilities rely on.
#![allow(clippy::result_large_err)]

use runtara_agent_pipedrive::{UpsertDealResponse, kit};
use serde_json::Value;

use runtara_agent_kit::testing::response;

fn decode<T: serde::de::DeserializeOwned>(
    response: runtara_http::HttpResponse,
) -> Result<T, kit::AgentError> {
    kit::decode(&response, "GET", "/api/v2/deals", "PIPEDRIVE")
}

fn assert_not_retried(method: &'static str, path: &str) {
    runtara_agent_kit::testing::assert_not_retried::<kit::Pipedrive>(
        method,
        path,
        "pipedrive_api_token",
        "PIPEDRIVE",
    );
}

fn assert_retried(method: &'static str, path: &str) {
    runtara_agent_kit::testing::assert_retried::<kit::Pipedrive>(
        method,
        path,
        "pipedrive_api_token",
        "PIPEDRIVE",
    );
}

#[test]
fn unlisted_values_and_large_numbers_pass_through() {
    let body = r#"{"data": {"id": 3000000000, "status": "frozen", "new_field": [1]}}"#;
    let deal: UpsertDealResponse = decode(response(200, body, &[])).unwrap();
    assert_eq!(
        serde_json::to_value(&deal).unwrap(),
        serde_json::from_str::<Value>(body).unwrap()
    );
}

#[test]
fn a_create_whose_outcome_is_unknown_is_not_retried() {
    // Pipedrive documents no idempotency key: a deal sent again could be created twice.
    assert_not_retried("POST", "/deals");
}

#[test]
fn a_write_that_can_be_sent_twice_is_still_retried() {
    // Every field of an update sets a value, and a deal can only be deleted once.
    assert_retried("PATCH", "/deals/1");
    assert_retried("DELETE", "/deals/1");
}

#[test]
fn a_method_nobody_has_checked_is_not_retried() {
    assert_not_retried("PUT", "/deals/1");
}

#[test]
fn a_write_whose_answer_cannot_be_read_may_have_been_carried_out() {
    #[derive(Debug, serde::Deserialize)]
    struct Strict {
        #[allow(dead_code)]
        count: u32,
    }
    let json = [("content-type", "application/json")];
    // Valid JSON of another shape keeps the id of what was created.
    let err = kit::decode::<Strict>(
        &response(
            201,
            r#"{"success": true, "data": {"id": 3000000000}}"#,
            &json,
        ),
        "POST",
        "/deals",
        "PIPEDRIVE",
    )
    .unwrap_err();
    assert_eq!(
        (err.code.as_str(), err.category),
        ("PIPEDRIVE_OUTCOME_UNKNOWN", "permanent")
    );
    assert_eq!(
        err.attributes.get("id").and_then(Value::as_str),
        Some("3000000000")
    );
    // Broken JSON has no id to offer, and the outcome is just as unknown, even
    // for a write that could have been sent again.
    for method in ["POST", "PATCH", "DELETE"] {
        let err =
            kit::decode::<Strict>(&response(200, "{", &json), method, "/deals/1", "PIPEDRIVE")
                .unwrap_err();
        assert_eq!(err.code, "PIPEDRIVE_OUTCOME_UNKNOWN", "{method}");
        assert!(!err.attributes.contains_key("id"));
    }
}

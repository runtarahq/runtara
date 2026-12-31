// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request builder and response decoding generated capabilities rely on.
#![allow(clippy::result_large_err)]

use runtara_agent_shippo::{Track, kit};
use serde_json::Value;

use runtara_agent_kit::testing::response;

fn decode<T: serde::de::DeserializeOwned>(
    response: runtara_http::HttpResponse,
) -> Result<T, kit::AgentError> {
    kit::decode(&response, "GET", "/tracks/usps/1Z", "SHIPPO")
}

#[test]
fn unlisted_values_and_large_numbers_pass_through() {
    let body = r#"{"tracking_number": "1Z", "tracking_status": {"status": "NEW_STATUS"}, "new_field": 3000000000}"#;
    let tracked: Track = decode(response(200, body, &[])).unwrap();
    assert_eq!(
        serde_json::to_value(&tracked).unwrap(),
        serde_json::from_str::<Value>(body).unwrap()
    );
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
        &response(201, r#"{"object_id": "a6b427"}"#, &json),
        "POST",
        "/transactions",
        "SHIPPO",
    )
    .unwrap_err();
    assert_eq!(
        (err.code.as_str(), err.category),
        ("SHIPPO_OUTCOME_UNKNOWN", "permanent")
    );
    assert_eq!(
        err.attributes.get("object_id").and_then(Value::as_str),
        Some("a6b427")
    );
    // Broken JSON has no id to offer, and the outcome is just as unknown.
    let err = kit::decode::<Strict>(
        &response(201, "{", &json),
        "POST",
        "/transactions",
        "SHIPPO",
    )
    .unwrap_err();
    assert_eq!(err.code, "SHIPPO_OUTCOME_UNKNOWN");
    assert!(!err.attributes.contains_key("object_id"));
}

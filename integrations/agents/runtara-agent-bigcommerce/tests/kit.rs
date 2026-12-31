// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request builder and response decoding generated capabilities rely on.
#![allow(clippy::result_large_err)]

use runtara_agent_bigcommerce::{OrderResp, OrderStatusBase, kit};
use serde_json::Value;

use runtara_agent_kit::testing::response;

fn decode<T: serde::de::DeserializeOwned>(
    response: runtara_http::HttpResponse,
) -> Result<T, kit::AgentError> {
    kit::decode(&response, "GET", "/v2/orders", "BIGCOMMERCE")
}

#[test]
fn an_empty_v2_list_decodes_as_no_records() {
    // A V2 list with nothing in it answers 204 with no body.
    let orders: Vec<OrderResp> = decode(response(204, "", &[])).unwrap();
    assert!(orders.is_empty());
    let statuses: Vec<OrderStatusBase> = decode(response(200, "  ", &[])).unwrap();
    assert!(statuses.is_empty());
    // An empty answer is still no record where one is expected.
    let err = decode::<OrderResp>(response(204, "", &[])).unwrap_err();
    assert_eq!(err.code, "BIGCOMMERCE_INVALID_RESPONSE");
}

#[test]
fn unlisted_values_and_large_numbers_pass_through() {
    let body = r#"{"id": 11, "status": "A New Status", "status_id": 99, "new_field": 3000000000}"#;
    let order: OrderResp = decode(response(200, body, &[])).unwrap();
    assert_eq!(
        serde_json::to_value(&order).unwrap(),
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
    // Valid JSON of another shape keeps the id of what was created: `id` in a
    // V2 answer, `data.id` in a V3 one.
    for (body, path) in [
        (r#"{"id": 120}"#, "/v2/orders"),
        (
            r#"{"data": {"id": 120}, "meta": {}}"#,
            "/v3/catalog/products",
        ),
    ] {
        let err = kit::decode::<Strict>(&response(201, body, &json), "POST", path, "BIGCOMMERCE")
            .unwrap_err();
        assert_eq!(
            (err.code.as_str(), err.category),
            ("BIGCOMMERCE_OUTCOME_UNKNOWN", "permanent")
        );
        assert_eq!(
            err.attributes.get("id").and_then(Value::as_str),
            Some("120"),
            "{body}"
        );
    }
    // Broken JSON has no id to offer, and the outcome is just as unknown.
    let err = kit::decode::<Strict>(
        &response(201, "{", &json),
        "POST",
        "/v2/orders",
        "BIGCOMMERCE",
    )
    .unwrap_err();
    assert_eq!(err.code, "BIGCOMMERCE_OUTCOME_UNKNOWN");
    assert!(!err.attributes.contains_key("id"));
}

#[test]
fn a_refund_quote_is_a_read_though_it_is_a_post() {
    // BigCommerce only calculates a quote, so one that got no answer or a 5xx
    // is sent again; a refund is not.
    let quote = "/v3/orders/100/payment_actions/refund_quotes";
    let err = kit::network_error("POST", quote, "BIGCOMMERCE", "timed out");
    assert_eq!(
        (err.code.as_str(), err.category),
        ("BIGCOMMERCE_NETWORK_ERROR", "transient")
    );
    let err = kit::decode::<Value>(&response(503, "busy", &[]), "POST", quote, "BIGCOMMERCE")
        .unwrap_err();
    assert_eq!(
        (err.code.as_str(), err.category),
        ("BIGCOMMERCE_UPSTREAM_ERROR", "transient")
    );
    let refund = "/v3/orders/100/payment_actions/refunds";
    let err = kit::network_error("POST", refund, "BIGCOMMERCE", "timed out");
    assert_eq!(
        (err.code.as_str(), err.category),
        ("BIGCOMMERCE_OUTCOME_UNKNOWN", "permanent")
    );
}

#[test]
fn retry_hint_takes_the_time_until_the_store_quota_refills() {
    // BigCommerce sends no Retry-After; its rate-limit headers name the wait.
    let quota = response(
        429,
        "",
        &[
            ("X-Rate-Limit-Time-Window-Ms", "30000"),
            ("X-Rate-Limit-Time-Reset-Ms", "4200"),
            ("X-Rate-Limit-Requests-Quota", "150"),
            ("X-Rate-Limit-Requests-Left", "0"),
        ],
    );
    assert_eq!(
        decode::<Value>(quota).unwrap_err().retry_after_ms,
        Some(4200)
    );
    let host = response(
        429,
        "",
        &[
            ("retry-after-ms", "900"),
            ("x-rate-limit-time-reset-ms", "4200"),
        ],
    );
    assert_eq!(decode::<Value>(host).unwrap_err().retry_after_ms, Some(900));
}

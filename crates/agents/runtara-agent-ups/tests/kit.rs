// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! UPS connector model pass-through checks.
#![allow(clippy::result_large_err)]

use runtara_agent_kit::Protocol;
use runtara_agent_kit::testing::response;
use runtara_agent_ups::TrackApiResponse;
use runtara_agent_ups::kit::Ups;
use serde_json::Value;

#[test]
fn unlisted_values_and_large_numbers_pass_through() {
    let body = r#"{"trackResponse": {"shipment": [{"inquiryNumber": "1Z", "warnings": [{"code": "TW0001"}], "new_field": 3000000000}]}}"#;
    let tracked: TrackApiResponse = Ups::decode(
        &response(200, body, &[]),
        "GET",
        "/api/track/v1/details/1Z",
        "UPS",
        true,
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(&tracked).unwrap(),
        serde_json::from_str::<Value>(body).unwrap()
    );
}

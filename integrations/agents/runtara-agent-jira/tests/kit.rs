// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request builder and response decoding generated capabilities rely on.
#![allow(clippy::result_large_err)]

use runtara_agent_jira::{IssueBean, kit};
use serde_json::{Value, json};

use runtara_agent_kit::testing::response;

fn decode<T: serde::de::DeserializeOwned>(
    response: runtara_http::HttpResponse,
) -> Result<T, kit::AgentError> {
    kit::decode(&response, "GET", "/rest/api/2/issue/RT-1", "JIRA")
}

#[test]
fn undeclared_fields_pass_through() {
    let body = r#"{"id": "10001", "key": "RT-1", "fields": {"customfield_10042": [1]}, "new": 1}"#;
    let issue: IssueBean = decode(response(200, body, &[])).unwrap();
    assert_eq!(
        serde_json::to_value(&issue).unwrap(),
        serde_json::from_str::<Value>(body).unwrap()
    );
}

#[test]
fn reads_and_refused_writes_are_still_retried() {
    let err = kit::network_error("GET", "/rest/api/2/issue/RT-1", "JIRA", "timed out");
    assert_eq!(
        (err.code.as_str(), err.category),
        ("JIRA_NETWORK_ERROR", "transient")
    );

    // Jira refused these, so nothing was carried out.
    for (status, code) in [(429, "JIRA_RATE_LIMITED"), (409, "JIRA_CONFLICT")] {
        let err = kit::decode::<Value>(
            &response(status, "", &[]),
            "PUT",
            "/rest/api/2/issue/RT-1",
            "JIRA",
        )
        .unwrap_err();
        assert_eq!((err.code.as_str(), err.category), (code, "transient"));
    }
}

#[test]
fn rejected_credentials_are_an_error_even_on_a_success_status() {
    // A bad token on an anonymous-readable endpoint: 200 with what anonymous may see.
    let body = r#"{"issues": [], "isLast": true}"#;
    for name in ["x-seraph-loginreason", "X-Seraph-LoginReason"] {
        let err =
            decode::<Value>(response(200, body, &[(name, "AUTHENTICATED_FAILED")])).unwrap_err();
        assert_eq!(
            (err.code.as_str(), err.category),
            ("JIRA_UNAUTHORIZED", "permanent")
        );
        assert_eq!(err.attributes["status_code"], json!("200"));
    }

    let denied = response(
        403,
        "",
        &[("x-seraph-loginreason", "AUTHENTICATION_DENIED")],
    );
    assert_eq!(
        decode::<Value>(denied).unwrap_err().code,
        "JIRA_UNAUTHORIZED"
    );
}

#[test]
fn a_successful_login_is_not_an_error() {
    let ok = response(200, "{}", &[("x-seraph-loginreason", "OK")]);
    assert_eq!(decode::<Value>(ok).unwrap(), json!({}));
}

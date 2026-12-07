// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Request builder, timeout sizing, retry-safety, error parsing, and response
//! decoding tests for the Zapier agent kit.
#![allow(clippy::result_large_err)]

use std::collections::HashMap;

use runtara_agent_zapier::{StoredActionResult, kit};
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

#[test]
fn is_read_distinguishes_gets_and_table_record_queries_from_writes() {
    assert!(kit::is_read("GET", "/actions/v1/stored-actions"));
    assert!(kit::is_read("get", "/tables/v2/tables"));
    assert!(kit::is_read("GET", "/trigger-inbox/v1/inboxes"));
    assert!(kit::is_read(
        "POST",
        "/tables/v2/tables/tbl-1/records/query"
    ));
    assert!(kit::is_read("post", "/tables/v2/tables/t1/records/query"));

    for (method, path) in [
        ("POST", "/tables/v2/tables"),
        ("POST", "/tables/v2/tables/records/query"),
        ("POST", "/tables/v2/tables/a/b/records/query"),
        ("POST", "/tables/v2/tables/tbl-1/records"),
        ("POST", "/tables/v2/tables/tbl-1/fields"),
        ("POST", "/actions/v1/stored-actions"),
        ("POST", "/actions/v1/stored-actions/sa-1/run"),
        ("POST", "/trigger-inbox/v1/inboxes"),
        ("POST", "/trigger-inbox/v1/inboxes/inb-1/messages/lease"),
        ("POST", "/trigger-inbox/v1/inboxes/inb-1/messages/ack"),
        ("POST", "/trigger-inbox/v1/inboxes/inb-1/messages/release"),
        ("PATCH", "/tables/v2/tables/tbl-1"),
        ("DELETE", "/tables/v2/tables/tbl-1/records"),
        ("POST", "/other/records/query"),
    ] {
        assert!(!kit::is_read(method, path), "{method} {path}");
    }
}

#[test]
fn request_timeout_scales_with_wait_seconds_long_poll() {
    let base = kit::Request::new("GET", "/actions/v2/runs/r-1".to_string());
    assert_eq!(base.timeout_ms(), 30_000);

    let zero =
        kit::Request::new("GET", "/actions/v2/runs/r-1".to_string()).query("wait_seconds", &0);
    assert_eq!(zero.timeout_ms(), 30_000);

    let half =
        kit::Request::new("GET", "/actions/v2/runs/r-1".to_string()).query("wait_seconds", &15);
    assert_eq!(half.timeout_ms(), 45_000);

    let max =
        kit::Request::new("GET", "/actions/v2/runs/r-1".to_string()).query("wait_seconds", &30);
    assert_eq!(max.timeout_ms(), 60_000);

    // Zapier caps wait_seconds at 30 s, so larger values must not extend timeout unboundedly.
    let clamped =
        kit::Request::new("GET", "/actions/v2/runs/r-1".to_string()).query("wait_seconds", &999);
    assert_eq!(clamped.timeout_ms(), 60_000);

    // Negative or non-numeric values fall back to the default timeout.
    let neg =
        kit::Request::new("GET", "/actions/v2/runs/r-1".to_string()).query("wait_seconds", &-5);
    assert_eq!(neg.timeout_ms(), 30_000);
}

#[test]
fn network_error_retries_reads_only_and_marks_writes_outcome_unknown() {
    let read_err = kit::network_error("GET", "/tables/v2/tables", "ZAPIER", "timed out");
    assert_eq!(
        (read_err.code.as_str(), read_err.category),
        ("ZAPIER_NETWORK_ERROR", "transient")
    );

    let query_err = kit::network_error(
        "POST",
        "/tables/v2/tables/tbl-1/records/query",
        "ZAPIER",
        "connection reset",
    );
    assert_eq!(
        (query_err.code.as_str(), query_err.category),
        ("ZAPIER_NETWORK_ERROR", "transient")
    );

    let write_err = kit::network_error(
        "POST",
        "/actions/v1/stored-actions/sa-1/run",
        "ZAPIER",
        "timed out",
    );
    assert_eq!(
        (write_err.code.as_str(), write_err.category),
        ("ZAPIER_OUTCOME_UNKNOWN", "permanent")
    );

    let read_too_large = kit::network_error("GET", "/tables/v2/tables", "ZAPIER", "HTTP_TOO_LARGE");
    assert_eq!(
        (read_too_large.code.as_str(), read_too_large.category),
        ("ZAPIER_RESPONSE_TOO_LARGE", "permanent")
    );

    let write_too_large = kit::network_error(
        "POST",
        "/tables/v2/tables/tbl-1/records",
        "ZAPIER",
        "HTTP_TOO_LARGE",
    );
    assert_eq!(
        (write_too_large.code.as_str(), write_too_large.category),
        ("ZAPIER_OUTCOME_UNKNOWN", "permanent")
    );
}

#[test]
fn parse_zapier_errors_handles_json_api_fastapi_and_oauth_envelopes() {
    // JSON:API with code, title, detail, and source pointer.
    let json_api = json!({
        "errors": [
            {
                "status": "422",
                "code": "INVALID_FIELD",
                "title": "Validation Error",
                "detail": "Field name must not be empty",
                "source": { "pointer": "/new_fields/0/name" },
            },
            {
                "title": "Duplicate",
                "detail": "Duplicate",
                "source": { "parameter": "limit" },
            }
        ]
    });
    let parsed = kit::parse_zapier_errors(json_api.to_string().as_bytes()).unwrap();
    assert_eq!(
        parsed.summary,
        "/new_fields/0/name: Validation Error: Field name must not be empty; limit: Duplicate"
    );
    assert_eq!(parsed.first_code.as_deref(), Some("INVALID_FIELD"));
    assert_eq!(parsed.first_source.as_deref(), Some("/new_fields/0/name"));

    // FastAPI string detail.
    let fastapi_str = json!({ "detail": "Table not found" });
    let parsed = kit::parse_zapier_errors(fastapi_str.to_string().as_bytes()).unwrap();
    assert_eq!(parsed.summary, "Table not found");
    assert_eq!(parsed.first_code, None);

    // FastAPI/Pydantic validation detail array.
    let fastapi_arr = json!({
        "detail": [
            { "loc": ["body", "new_records", 0], "msg": "field required" },
            { "loc": [], "msg": "invalid payload" }
        ]
    });
    let parsed = kit::parse_zapier_errors(fastapi_arr.to_string().as_bytes()).unwrap();
    assert_eq!(
        parsed.summary,
        "body.new_records.0: field required; invalid payload"
    );
    assert_eq!(parsed.first_source.as_deref(), Some("body.new_records.0"));

    // OAuth error envelope.
    let oauth = json!({
        "error": "invalid_token",
        "error_description": "The access token expired",
    });
    let parsed = kit::parse_zapier_errors(oauth.to_string().as_bytes()).unwrap();
    assert_eq!(parsed.summary, "invalid_token: The access token expired");
    assert_eq!(parsed.first_code.as_deref(), Some("invalid_token"));

    // Non-JSON returns None.
    assert!(kit::parse_zapier_errors(b"not json").is_none());
}

#[test]
fn decode_error_maps_status_codes_retry_after_and_attributes() {
    let json_api = json!({
        "errors": [{
            "code": "NOT_FOUND",
            "title": "Not Found",
            "detail": "Table does not exist",
            "source": { "parameter": "table_id" },
        }]
    })
    .to_string();
    let err = kit::decode_error(
        &response(404, &json_api, &[]),
        "GET",
        "/tables/v2/tables/tbl-1",
        "ZAPIER",
    );
    assert_eq!(
        (err.code.as_str(), err.category),
        ("ZAPIER_NOT_FOUND", "permanent")
    );
    assert_eq!(err.attributes["vendor_code"], json!("NOT_FOUND"));
    assert_eq!(err.attributes["error_source"], json!("table_id"));
    assert_eq!(err.attributes["status_code"], json!("404"));
    assert_eq!(err.attributes["path"], json!("/tables/v2/tables/tbl-1"));

    for (status, expected_code, expected_cat) in [
        (401, "ZAPIER_UNAUTHORIZED", "permanent"),
        (402, "ZAPIER_PAYMENT_REQUIRED", "permanent"),
        (403, "ZAPIER_FORBIDDEN", "permanent"),
        (404, "ZAPIER_NOT_FOUND", "permanent"),
        (422, "ZAPIER_REQUEST_FAILED", "permanent"),
        (429, "ZAPIER_RATE_LIMITED", "transient"),
        (503, "ZAPIER_UPSTREAM_ERROR", "transient"),
    ] {
        let err = kit::decode_error(
            &response(status, "boom", &[]),
            "GET",
            "/tables/v2/tables",
            "ZAPIER",
        );
        assert_eq!(
            (err.code.as_str(), err.category),
            (expected_code, expected_cat),
            "status {status}"
        );
    }

    // 5xx on POST table query is transient; 5xx on a real write is permanent OUTCOME_UNKNOWN.
    let query_503 = kit::decode_error(
        &response(503, "busy", &[]),
        "POST",
        "/tables/v2/tables/tbl-1/records/query",
        "ZAPIER",
    );
    assert_eq!(
        (query_503.code.as_str(), query_503.category),
        ("ZAPIER_UPSTREAM_ERROR", "transient")
    );

    let write_503 = kit::decode_error(
        &response(503, "busy", &[]),
        "POST",
        "/tables/v2/tables/tbl-1/records",
        "ZAPIER",
    );
    assert_eq!(
        (write_503.code.as_str(), write_503.category),
        ("ZAPIER_OUTCOME_UNKNOWN", "permanent")
    );

    // Retry-After seconds and host retry-after-ms precedence.
    let rl_seconds = kit::decode_error(
        &response(429, "slow down", &[("Retry-After", "12")]),
        "GET",
        "/tables/v2/tables",
        "ZAPIER",
    );
    assert_eq!(rl_seconds.retry_after_ms, Some(12_000));

    let rl_ms = kit::decode_error(
        &response(
            429,
            "slow down",
            &[("Retry-After", "12"), ("retry-after-ms", "4500")],
        ),
        "GET",
        "/tables/v2/tables",
        "ZAPIER",
    );
    assert_eq!(rl_ms.retry_after_ms, Some(4_500));

    let rl_date = kit::decode_error(
        &response(
            429,
            "slow down",
            &[("Retry-After", "Wed, 21 Oct 2026 07:28:00 GMT")],
        ),
        "GET",
        "/tables/v2/tables",
        "ZAPIER",
    );
    assert_eq!(rl_date.retry_after_ms, None);
}

#[test]
fn decode_error_maps_host_proxy_errors_without_confusing_upstream_json_api() {
    let perm_cred = json!({
        "code": "CREDENTIAL_RESOLUTION_FAILED",
        "error": "invalid_client",
        "permanent": true,
    })
    .to_string();
    let err = kit::decode_error(
        &response(401, &perm_cred, &[]),
        "GET",
        "/tables/v2/tables",
        "ZAPIER",
    );
    assert_eq!(
        (err.code.as_str(), err.category),
        ("ZAPIER_UNAUTHORIZED", "permanent")
    );

    let temp_cred = json!({
        "code": "CREDENTIAL_RESOLUTION_FAILED",
        "error": "token endpoint timed out",
        "permanent": false,
    })
    .to_string();
    let err = kit::decode_error(
        &response(503, &temp_cred, &[]),
        "POST",
        "/actions/v1/stored-actions/sa-1/run",
        "ZAPIER",
    );
    assert_eq!(
        (err.code.as_str(), err.category),
        ("ZAPIER_AUTH_UNAVAILABLE", "transient")
    );

    let missing_conn = json!({
        "code": "CONNECTION_NOT_FOUND",
        "error": "no such connection",
    })
    .to_string();
    let err = kit::decode_error(
        &response(404, &missing_conn, &[]),
        "GET",
        "/tables/v2/tables",
        "ZAPIER",
    );
    assert_eq!(
        (err.code.as_str(), err.category),
        ("ZAPIER_MISSING_CONNECTION", "permanent")
    );

    let too_large = json!({
        "code": "RESPONSE_TOO_LARGE",
        "error": "exceeded limit",
    })
    .to_string();
    let read_err = kit::decode_error(
        &response(502, &too_large, &[]),
        "GET",
        "/tables/v2/tables",
        "ZAPIER",
    );
    assert_eq!(read_err.code, "ZAPIER_RESPONSE_TOO_LARGE");
    let write_err = kit::decode_error(
        &response(502, &too_large, &[]),
        "POST",
        "/tables/v2/tables",
        "ZAPIER",
    );
    assert_eq!(write_err.code, "ZAPIER_OUTCOME_UNKNOWN");

    // Upstream JSON:API body containing `"errors"` is never treated as a host proxy error.
    let upstream = json!({
        "code": "CONNECTION_NOT_FOUND",
        "error": "ignored",
        "errors": [{ "detail": "upstream resource missing" }],
    })
    .to_string();
    let err = kit::decode_error(
        &response(404, &upstream, &[]),
        "GET",
        "/actions/v1/stored-actions/sa-1",
        "ZAPIER",
    );
    assert_eq!(err.code, "ZAPIER_NOT_FOUND");
}

#[test]
fn decode_handles_empty_2xx_and_invalid_json_safely() {
    assert_eq!(
        kit::decode::<Value>(
            &response(204, "", &[]),
            "DELETE",
            "/actions/v1/stored-actions/sa-1",
            "ZAPIER"
        )
        .unwrap(),
        Value::Null
    );

    // 202 Accepted with empty body while a Stored Action run is still running.
    let pending: StoredActionResult = kit::decode(
        &response(202, "", &[]),
        "GET",
        "/actions/v1/stored-actions/sa-1/runs/r-1",
        "ZAPIER",
    )
    .unwrap();
    assert_eq!(serde_json::to_value(&pending).unwrap(), json!({}));

    let empty_list: Vec<Value> = kit::decode(
        &response(204, "   ", &[]),
        "GET",
        "/trigger-inbox/v1/inboxes",
        "ZAPIER",
    )
    .unwrap();
    assert!(empty_list.is_empty());

    let read_bad = kit::decode::<Value>(
        &response(200, "{bad", &[("content-type", "application/json")]),
        "GET",
        "/tables/v2/tables",
        "ZAPIER",
    )
    .unwrap_err();
    assert_eq!(
        (read_bad.code.as_str(), read_bad.category),
        ("ZAPIER_INVALID_RESPONSE", "permanent")
    );

    let write_bad = kit::decode::<Value>(
        &response(200, "{bad", &[("content-type", "application/json")]),
        "POST",
        "/tables/v2/tables",
        "ZAPIER",
    )
    .unwrap_err();
    assert_eq!(
        (write_bad.code.as_str(), write_bad.category),
        ("ZAPIER_OUTCOME_UNKNOWN", "permanent")
    );
}

#[test]
fn encode_path_neutralizes_dot_segments_and_reserved_chars() {
    assert_eq!(kit::encode_path(&".".to_string()), "%2E");
    assert_eq!(kit::encode_path(&"..".to_string()), "%2E%2E");
    assert_eq!(
        kit::encode_path(&"a/b c?d#e".to_string()),
        "a%2Fb%20c%3Fd%23e"
    );
    assert_eq!(
        kit::encode_path(&"safe-id_1.0~x".to_string()),
        "safe-id_1.0~x"
    );
}

#[test]
fn body_envelope_wraps_flattened_fields_and_preserves_explicit_nulls() {
    let explicit_null: Option<Option<String>> = Some(None);
    let absent: Option<String> = None;
    let req = kit::Request::new("POST", "/actions/v1/stored-actions".to_string())
        .json_body(
            kit::Body::new()
                .field("action_key", &"send_message")
                .field_opt("connection_id", &explicit_null)
                .field_opt("page", &absent)
                .envelope("data"),
            "ZAPIER",
        )
        .unwrap();
    assert_eq!(
        req.body_json(),
        Some(json!({
            "data": {
                "action_key": "send_message",
                "connection_id": null,
            }
        }))
    );

    let empty = kit::Request::new("POST", "/actions/v1/stored-actions/sa-1/run".to_string())
        .json_body(kit::Body::new().envelope("data"), "ZAPIER")
        .unwrap();
    assert_eq!(empty.body_json(), Some(json!({ "data": {} })));
}

// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unit tests for `kit.rs`: read/write classification, SendGrid error envelope
//! parsing, status code mapping (including 401 vs 403), proxy error
//! separation, empty 2xx decoding, and path encoding.

use serde_json::{Value, json};

use runtara_agent_sendgrid::kit::{
    decode, decode_error, encode_path, header, is_read, network_error, parse_sendgrid_errors,
};
use runtara_agent_sendgrid::{BounceResponse, DeleteList200Response};

fn response(status: u16, body: &[u8], headers: &[(&str, &str)]) -> runtara_http::HttpResponse {
    runtara_http::HttpResponse {
        status,
        body: body.to_vec(),
        headers: headers
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect(),
    }
}

#[test]
fn read_and_write_paths_are_classified_explicitly() {
    assert!(is_read("GET", "/v3/templates"));
    assert!(is_read("get", "/v3/verified_senders"));
    assert!(is_read("POST", "/v3/marketing/contacts/search"));
    assert!(is_read("POST", "/v3/marketing/contacts/search/emails"));

    for (method, path) in [
        ("POST", "/v3/mail/send"),
        ("POST", "/v3/templates"),
        ("POST", "/v3/asm/suppressions/global"),
        ("PUT", "/v3/marketing/contacts"),
        ("PATCH", "/v3/templates/d-123"),
        ("DELETE", "/v3/marketing/lists/list-1"),
    ] {
        assert!(!is_read(method, path), "expected write: {method} {path}");
    }
}

#[test]
fn network_errors_retry_reads_and_mark_writes_outcome_unknown() {
    let read_net = network_error("GET", "/v3/templates", "SENDGRID", "timed out");
    assert_eq!(read_net.code, "SENDGRID_NETWORK_ERROR");
    assert_eq!(read_net.category, "transient");

    let post_read_net = network_error(
        "POST",
        "/v3/marketing/contacts/search",
        "SENDGRID",
        "connection reset",
    );
    assert_eq!(post_read_net.code, "SENDGRID_NETWORK_ERROR");
    assert_eq!(post_read_net.category, "transient");

    let write_net = network_error("POST", "/v3/mail/send", "SENDGRID", "timed out");
    assert_eq!(write_net.code, "SENDGRID_OUTCOME_UNKNOWN");
    assert_eq!(write_net.category, "permanent");

    let read_too_large = network_error(
        "GET",
        "/v3/suppression/bounces",
        "SENDGRID",
        "Transport error: HTTP_TOO_LARGE: response exceeded limit",
    );
    assert_eq!(read_too_large.code, "SENDGRID_RESPONSE_TOO_LARGE");
    assert_eq!(read_too_large.category, "permanent");

    let write_too_large = network_error(
        "POST",
        "/v3/mail/send",
        "SENDGRID",
        "Transport error: HTTP_TOO_LARGE: payload exceeded limit",
    );
    assert_eq!(write_too_large.code, "SENDGRID_OUTCOME_UNKNOWN");
    assert_eq!(write_too_large.category, "permanent");
}

#[test]
fn parses_sendgrid_errors_array_with_and_without_fields() {
    let body = serde_json::to_vec(&json!({
        "errors": [
            {
                "message": "The from address does not match a verified Sender Identity.",
                "field": "from",
                "help": "http://sendgrid.com/docs/API_Reference/Web_API_v3/Mail/errors.html"
            },
            {
                "message": "The subject is required.",
                "field": null
            }
        ]
    }))
    .unwrap();
    let detail = parse_sendgrid_errors(&body).expect("errors parsed");
    assert_eq!(
        detail.summary,
        "from: The from address does not match a verified Sender Identity.; The subject is required."
    );
    assert_eq!(detail.first_field.as_deref(), Some("from"));

    let single_err =
        parse_sendgrid_errors(br#"{"error":"Resource not found"}"#).expect("singular error parsed");
    assert_eq!(single_err.summary, "Resource not found");
    assert_eq!(single_err.first_field, None);

    assert!(parse_sendgrid_errors(b"not json").is_none());
    assert!(parse_sendgrid_errors(b"{\"errors\": []}").is_none());
}

#[test]
fn maps_401_and_403_to_distinct_error_codes() {
    let unauthorized_body = br#"{"errors":[{"message":"authorization required","field":null}]}"#;
    let err_401 = decode_error(
        &response(401, unauthorized_body, &[]),
        "POST",
        "/v3/mail/send",
        "SENDGRID",
    );
    assert_eq!(err_401.code, "SENDGRID_UNAUTHORIZED");
    assert_eq!(err_401.category, "permanent");
    assert!(err_401.message.contains("authorization required"));
    assert_eq!(err_401.attributes["status_code"], json!("401"));

    let forbidden_body = br#"{"errors":[{"message":"access forbidden","field":"from"}]}"#;
    let err_403 = decode_error(
        &response(403, forbidden_body, &[]),
        "POST",
        "/v3/mail/send",
        "SENDGRID",
    );
    assert_eq!(err_403.code, "SENDGRID_FORBIDDEN");
    assert_eq!(err_403.category, "permanent");
    assert!(err_403.message.contains("from: access forbidden"));
    assert_eq!(err_403.attributes["error_field"], json!("from"));
    assert_eq!(err_403.attributes["status_code"], json!("403"));
}

#[test]
fn maps_404_429_5xx_and_400_statuses() {
    let err_404 = decode_error(
        &response(
            404,
            br#"{"errors":[{"message":"resource not found"}]}"#,
            &[],
        ),
        "GET",
        "/v3/templates/d-missing",
        "SENDGRID",
    );
    assert_eq!(err_404.code, "SENDGRID_NOT_FOUND");
    assert_eq!(err_404.category, "permanent");

    let err_404_empty = decode_error(
        &response(404, b"", &[]),
        "POST",
        "/v3/marketing/contacts/search/emails",
        "SENDGRID",
    );
    assert_eq!(err_404_empty.code, "SENDGRID_NOT_FOUND");
    assert_eq!(
        err_404_empty.message,
        "SENDGRID HTTP 404 at /v3/marketing/contacts/search/emails"
    );

    let err_429_host = decode_error(
        &response(
            429,
            br#"{"errors":[{"message":"too many requests"}]}"#,
            &[("retry-after-ms", "1500"), ("Retry-After", "9")],
        ),
        "POST",
        "/v3/mail/send",
        "SENDGRID",
    );
    assert_eq!(err_429_host.code, "SENDGRID_RATE_LIMITED");
    assert_eq!(err_429_host.category, "transient");
    assert_eq!(err_429_host.retry_after_ms, Some(1500));

    let err_429_seconds = decode_error(
        &response(429, b"rate limited", &[("Retry-After", "12")]),
        "GET",
        "/v3/templates",
        "SENDGRID",
    );
    assert_eq!(err_429_seconds.retry_after_ms, Some(12_000));

    let err_429_overflow = decode_error(
        &response(
            429,
            b"rate limited",
            &[("Retry-After", "18446744073709551615")],
        ),
        "GET",
        "/v3/templates",
        "SENDGRID",
    );
    assert_eq!(err_429_overflow.retry_after_ms, Some(u64::MAX));

    let err_503_read = decode_error(
        &response(503, b"service unavailable", &[]),
        "POST",
        "/v3/marketing/contacts/search",
        "SENDGRID",
    );
    assert_eq!(err_503_read.code, "SENDGRID_UPSTREAM_ERROR");
    assert_eq!(err_503_read.category, "transient");

    let err_500_write = decode_error(
        &response(500, b"internal error", &[]),
        "POST",
        "/v3/mail/send",
        "SENDGRID",
    );
    assert_eq!(err_500_write.code, "SENDGRID_OUTCOME_UNKNOWN");
    assert_eq!(err_500_write.category, "permanent");

    let err_400 = decode_error(
        &response(
            400,
            br#"{"errors":[{"message":"invalid email","field":"personalizations.0.to.0.email"}]}"#,
            &[],
        ),
        "POST",
        "/v3/mail/send",
        "SENDGRID",
    );
    assert_eq!(err_400.code, "SENDGRID_REQUEST_FAILED");
    assert_eq!(err_400.category, "permanent");
    assert_eq!(
        err_400.attributes["error_field"],
        json!("personalizations.0.to.0.email")
    );
}

#[test]
fn proxy_errors_are_distinguished_from_sendgrid_errors() {
    let cred_perm = decode_error(
        &response(
            502,
            br#"{"code":"CREDENTIAL_RESOLUTION_FAILED","error":"bad key","permanent":true}"#,
            &[],
        ),
        "POST",
        "/v3/mail/send",
        "SENDGRID",
    );
    assert_eq!(cred_perm.code, "SENDGRID_UNAUTHORIZED");
    assert_eq!(cred_perm.category, "permanent");

    let cred_transient = decode_error(
        &response(
            503,
            br#"{"code":"CREDENTIAL_RESOLUTION_FAILED","error":"seal busy","permanent":false}"#,
            &[],
        ),
        "POST",
        "/v3/mail/send",
        "SENDGRID",
    );
    assert_eq!(cred_transient.code, "SENDGRID_AUTH_UNAVAILABLE");
    assert_eq!(cred_transient.category, "transient");

    let missing = decode_error(
        &response(
            404,
            br#"{"code":"CONNECTION_NOT_FOUND","error":"missing"}"#,
            &[],
        ),
        "GET",
        "/v3/templates",
        "SENDGRID",
    );
    assert_eq!(missing.code, "SENDGRID_MISSING_CONNECTION");

    let too_large_read = decode_error(
        &response(
            502,
            br#"{"code":"RESPONSE_TOO_LARGE","error":"exceeded 4 MiB"}"#,
            &[],
        ),
        "GET",
        "/v3/suppression/bounces",
        "SENDGRID",
    );
    assert_eq!(too_large_read.code, "SENDGRID_RESPONSE_TOO_LARGE");

    let too_large_write = decode_error(
        &response(
            502,
            br#"{"code":"RESPONSE_TOO_LARGE","error":"exceeded 4 MiB"}"#,
            &[],
        ),
        "POST",
        "/v3/templates",
        "SENDGRID",
    );
    assert_eq!(too_large_write.code, "SENDGRID_OUTCOME_UNKNOWN");
}

#[test]
fn decodes_empty_2xx_bodies_for_null_struct_and_vec_outputs() {
    let empty = response(204, b"", &[]);
    let val: Value = decode(&empty, "DELETE", "/v3/templates/d-1", "SENDGRID").unwrap();
    assert_eq!(val, Value::Null);

    let list_del: DeleteList200Response =
        decode(&empty, "DELETE", "/v3/marketing/lists/list-1", "SENDGRID").unwrap();
    assert_eq!(list_del.job_id, None);

    let bounces: Vec<BounceResponse> =
        decode(&empty, "GET", "/v3/suppression/bounces", "SENDGRID").unwrap();
    assert!(bounces.is_empty());

    // Malformed JSON on a read vs write.
    let bad_json = response(200, b"{bad", &[("content-type", "application/json")]);
    let read_err = decode::<Value>(&bad_json, "GET", "/v3/templates", "SENDGRID").unwrap_err();
    assert_eq!(read_err.code, "SENDGRID_INVALID_RESPONSE");

    let write_err = decode::<Value>(&bad_json, "POST", "/v3/templates", "SENDGRID").unwrap_err();
    assert_eq!(write_err.code, "SENDGRID_OUTCOME_UNKNOWN");
}

#[test]
fn encodes_path_segments_and_looks_up_headers_case_insensitively() {
    assert_eq!(
        encode_path(&"alice+promo@example.com".to_string()),
        "alice%2Bpromo%40example.com"
    );
    assert_eq!(encode_path(&".".to_string()), "%2E");
    assert_eq!(encode_path(&"..".to_string()), "%2E%2E");
    assert_eq!(encode_path(&"d-123_abc.v1~".to_string()), "d-123_abc.v1~");

    let resp = response(202, b"", &[("X-Message-Id", "  abc-123  ")]);
    assert_eq!(header(&resp.headers, "x-message-id"), Some("abc-123"));
    assert_eq!(header(&resp.headers, "missing"), None);
}

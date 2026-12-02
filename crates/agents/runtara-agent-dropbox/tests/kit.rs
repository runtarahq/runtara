// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unit tests for `kit.rs`: Dropbox-API-Arg ASCII encoding, read/write
//! classification, proxy vs. Dropbox error mapping, and 409/429 handling.

use serde_json::{Value, json};

use runtara_agent_dropbox::kit::{
    decode, decode_error, encode_dropbox_api_arg, is_read, network_error,
};

fn response(status: u16, body: &[u8], headers: &[(&str, &str)]) -> runtara_http::HttpResponse {
    runtara_http::HttpResponse {
        status,
        body: body.to_vec(),
        headers: headers
            .iter()
            .map(|(k, v)| (k.to_lowercase(), (*v).to_string()))
            .collect(),
    }
}

#[test]
fn dropbox_api_arg_escapes_all_non_ascii_and_surrogate_pairs() {
    let val = json!({
        "path": "/café/привіт/檔案/📄.txt",
        "del": "\u{007f}",
    });
    let encoded = encode_dropbox_api_arg(&val, "DROPBOX").unwrap();
    assert!(
        encoded.bytes().all(|b| b < 0x7f),
        "must contain only strict ASCII < 0x7F: {encoded}"
    );
    assert!(encoded.contains("\\u00e9"));
    assert!(encoded.contains("\\u043f"));
    assert!(encoded.contains("\\ud83d\\udcc4"));
    assert!(encoded.contains("\\u007f"));
    // Round-trips back to identical JSON value.
    let decoded: Value = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, val);
}

#[test]
fn read_and_write_paths_are_classified_explicitly() {
    for path in [
        "/2/files/list_folder",
        "/2/files/list_folder/continue",
        "/2/files/get_metadata",
        "/2/files/search_v2",
        "/2/files/search/continue_v2",
        "/2/files/list_revisions",
        "/2/files/get_temporary_link",
        "/2/files/save_url/check_job_status",
        "/2/files/download",
        "/2/sharing/list_shared_links",
        "/2/users/get_current_account",
        "/2/users/get_space_usage",
    ] {
        assert!(is_read("POST", path), "expected read: {path}");
    }

    for path in [
        "/2/files/create_folder_v2",
        "/2/files/delete_v2",
        "/2/files/move_v2",
        "/2/files/copy_v2",
        "/2/files/save_url",
        "/2/files/upload",
        "/2/sharing/create_shared_link_with_settings",
        "/2/sharing/revoke_shared_link",
    ] {
        assert!(!is_read("POST", path), "expected write: {path}");
    }
}

#[test]
fn network_and_5xx_errors_retry_reads_and_mark_writes_outcome_unknown() {
    let read_net = network_error("POST", "/2/files/list_folder", "DROPBOX", "timed out");
    assert_eq!(read_net.code, "DROPBOX_NETWORK_ERROR");
    assert_eq!(read_net.category, "transient");

    let write_net = network_error("POST", "/2/files/upload", "DROPBOX", "timed out");
    assert_eq!(write_net.code, "DROPBOX_OUTCOME_UNKNOWN");
    assert_eq!(write_net.category, "permanent");

    // Host transport HTTP_TOO_LARGE must fail permanently (never trigger retries).
    let read_too_large = network_error(
        "POST",
        "/2/files/download",
        "DROPBOX",
        "Transport error: HTTP_TOO_LARGE: HTTP request or response exceeds its byte limit",
    );
    assert_eq!(read_too_large.code, "DROPBOX_RESPONSE_TOO_LARGE");
    assert_eq!(read_too_large.category, "permanent");

    let write_too_large = network_error(
        "POST",
        "/2/files/upload",
        "DROPBOX",
        "Transport error: HTTP_TOO_LARGE: HTTP request or response exceeds its byte limit",
    );
    assert_eq!(write_too_large.code, "DROPBOX_OUTCOME_UNKNOWN");
    assert_eq!(write_too_large.category, "permanent");

    let resp_503 = response(503, b"service unavailable", &[]);
    let read_503 = decode_error(&resp_503, "POST", "/2/files/get_metadata", "DROPBOX");
    assert_eq!(read_503.code, "DROPBOX_UPSTREAM_ERROR");
    assert_eq!(read_503.category, "transient");

    let write_503 = decode_error(&resp_503, "POST", "/2/files/create_folder_v2", "DROPBOX");
    assert_eq!(write_503.code, "DROPBOX_OUTCOME_UNKNOWN");
    assert_eq!(write_503.category, "permanent");
}

#[test]
fn dropbox_409_error_summaries_map_to_semantic_codes() {
    let cases = [
        ("path/not_found/..", "DROPBOX_NOT_FOUND", "permanent"),
        ("path_lookup/not_found/.", "DROPBOX_NOT_FOUND", "permanent"),
        ("shared_link_not_found/.", "DROPBOX_NOT_FOUND", "permanent"),
        ("path/conflict/folder/..", "DROPBOX_CONFLICT", "permanent"),
        (
            "shared_link_already_exists/metadata/.",
            "DROPBOX_CONFLICT",
            "permanent",
        ),
        (
            "too_many_write_operations/..",
            "DROPBOX_RATE_LIMITED",
            "transient",
        ),
        (
            "path/insufficient_space/..",
            "DROPBOX_INSUFFICIENT_SPACE",
            "permanent",
        ),
        (
            "path/malformed_path/..",
            "DROPBOX_INVALID_PATH",
            "permanent",
        ),
        (
            "from_lookup/restricted_content/..",
            "DROPBOX_REQUEST_FAILED",
            "permanent",
        ),
    ];

    for (summary, expected_code, expected_category) in cases {
        let body = serde_json::to_vec(&json!({
            "error_summary": summary,
            "error": { ".tag": "path" },
        }))
        .unwrap();
        let resp = response(409, &body, &[("content-type", "application/json")]);
        let err = decode_error(&resp, "POST", "/2/files/create_folder_v2", "DROPBOX");
        assert_eq!(err.code, expected_code, "summary={summary}");
        assert_eq!(err.category, expected_category, "summary={summary}");
        assert_eq!(
            err.attributes.get("error_summary"),
            Some(&Value::String(summary.to_string()))
        );
    }
}

#[test]
fn rate_limit_reads_retry_after_from_header_or_json_body() {
    let body = serde_json::to_vec(&json!({
        "error_summary": "too_many_requests/..",
        "error": { "reason": { ".tag": "too_many_requests" }, "retry_after": 7 }
    }))
    .unwrap();

    // JSON retry_after fallback when HTTP Retry-After header is absent.
    let resp_no_hdr = response(429, &body, &[("content-type", "application/json")]);
    let err = decode_error(&resp_no_hdr, "POST", "/2/files/list_folder", "DROPBOX");
    assert_eq!(err.code, "DROPBOX_RATE_LIMITED");
    assert_eq!(err.category, "transient");
    assert_eq!(err.retry_after_ms, Some(7_000));

    // HTTP Retry-After header wins over JSON body when retry-after-ms is absent.
    let resp_hdr = response(
        429,
        &body,
        &[("content-type", "application/json"), ("retry-after", "15")],
    );
    let err_hdr = decode_error(&resp_hdr, "POST", "/2/files/list_folder", "DROPBOX");
    assert_eq!(err_hdr.retry_after_ms, Some(15_000));

    // Host rate limiter's exact retry-after-ms takes precedence over coarse retry-after.
    let resp_ms = response(
        429,
        &body,
        &[
            ("content-type", "application/json"),
            ("retry-after", "1"),
            ("retry-after-ms", "1500"),
        ],
    );
    let err_ms = decode_error(&resp_ms, "POST", "/2/files/list_folder", "DROPBOX");
    assert_eq!(err_ms.retry_after_ms, Some(1_500));

    // HTTP 409 too_many_write_operations also preserves JSON retry_after.
    let write_lock_body = serde_json::to_vec(&json!({
        "error_summary": "too_many_write_operations/..",
        "error": { ".tag": "too_many_write_operations", "retry_after": 3 }
    }))
    .unwrap();
    let resp_409_rate = response(
        409,
        &write_lock_body,
        &[("content-type", "application/json")],
    );
    let err_409 = decode_error(&resp_409_rate, "POST", "/2/files/upload", "DROPBOX");
    assert_eq!(err_409.code, "DROPBOX_RATE_LIMITED");
    assert_eq!(err_409.category, "transient");
    assert_eq!(err_409.retry_after_ms, Some(3_000));
}

#[test]
fn proxy_errors_are_distinguished_from_dropbox_errors() {
    // Transient token fetch failure on a write: nothing sent to Dropbox, so retryable.
    let transient_auth = response(
        503,
        br#"{"code":"CREDENTIAL_RESOLUTION_FAILED","error":"token endpoint unreachable","permanent":false}"#,
        &[("content-type", "application/json")],
    );
    let err = decode_error(&transient_auth, "POST", "/2/files/upload", "DROPBOX");
    assert_eq!(err.code, "DROPBOX_AUTH_UNAVAILABLE");
    assert_eq!(err.category, "transient");

    // Permanent token rejection.
    let perm_auth = response(
        401,
        br#"{"code":"CREDENTIAL_RESOLUTION_FAILED","error":"invalid_grant","permanent":true}"#,
        &[("content-type", "application/json")],
    );
    let err = decode_error(&perm_auth, "POST", "/2/files/list_folder", "DROPBOX");
    assert_eq!(err.code, "DROPBOX_UNAUTHORIZED");
    assert_eq!(err.category, "permanent");

    // Missing connection.
    let missing = response(
        404,
        br#"{"code":"CONNECTION_NOT_FOUND","error":"not found"}"#,
        &[("content-type", "application/json")],
    );
    let err = decode_error(&missing, "POST", "/2/files/list_folder", "DROPBOX");
    assert_eq!(err.code, "DROPBOX_MISSING_CONNECTION");

    // Oversized response: read -> RESPONSE_TOO_LARGE, write -> OUTCOME_UNKNOWN.
    let too_big = response(
        413,
        br#"{"code":"RESPONSE_TOO_LARGE","error":"exceeds limit"}"#,
        &[("content-type", "application/json")],
    );
    assert_eq!(
        decode_error(&too_big, "POST", "/2/files/list_folder", "DROPBOX").code,
        "DROPBOX_RESPONSE_TOO_LARGE"
    );
    assert_eq!(
        decode_error(&too_big, "POST", "/2/files/create_folder_v2", "DROPBOX").code,
        "DROPBOX_OUTCOME_UNKNOWN"
    );
}

#[test]
fn empty_and_null_success_bodies_decode_cleanly() {
    let empty = response(200, b"", &[]);
    let val: Value = decode(&empty, "POST", "/2/sharing/revoke_shared_link", "DROPBOX").unwrap();
    assert_eq!(val, Value::Null);

    let null_body = response(200, b"null", &[("content-type", "application/json")]);
    let val: Value = decode(
        &null_body,
        "POST",
        "/2/sharing/revoke_shared_link",
        "DROPBOX",
    )
    .unwrap();
    assert_eq!(val, Value::Null);

    // Unreadable 200 JSON on a write is OUTCOME_UNKNOWN, on a read is INVALID_RESPONSE.
    let garbled = response(200, b"{not-json", &[("content-type", "application/json")]);
    let write_err: Result<Value, _> = decode(&garbled, "POST", "/2/files/delete_v2", "DROPBOX");
    assert_eq!(write_err.unwrap_err().code, "DROPBOX_OUTCOME_UNKNOWN");

    let read_err: Result<Value, _> = decode(&garbled, "POST", "/2/files/get_metadata", "DROPBOX");
    assert_eq!(read_err.unwrap_err().code, "DROPBOX_INVALID_RESPONSE");

    // Garbled 200 body with NO Content-Type must still fail (never silently turn into Value::String).
    let garbled_no_ct = response(200, b"<html>bad gateway</html>", &[]);
    let revoke_err: Result<Value, _> = decode(
        &garbled_no_ct,
        "POST",
        "/2/sharing/revoke_shared_link",
        "DROPBOX",
    );
    assert_eq!(revoke_err.unwrap_err().code, "DROPBOX_OUTCOME_UNKNOWN");

    // HTTP 401 invalid token -> DROPBOX_UNAUTHORIZED.
    let unauth_body = serde_json::to_vec(&json!({
        "error_summary": "invalid_access_token/..",
        "error": { ".tag": "invalid_access_token" }
    }))
    .unwrap();
    let unauth = response(401, &unauth_body, &[("content-type", "application/json")]);
    let unauth_err = decode_error(&unauth, "POST", "/2/users/get_current_account", "DROPBOX");
    assert_eq!(unauth_err.code, "DROPBOX_UNAUTHORIZED");
    assert_eq!(unauth_err.category, "permanent");

    // HTTP 401 missing_scope (Dropbox's real status for missing OAuth scopes) -> DROPBOX_FORBIDDEN
    // with the missing scope named in message and attributes.
    let missing_scope_body = serde_json::to_vec(&json!({
        "error_summary": "missing_scope/..",
        "error": {
            ".tag": "missing_scope",
            "required_scope": "sharing.write"
        }
    }))
    .unwrap();
    let missing_scope = response(
        401,
        &missing_scope_body,
        &[("content-type", "application/json")],
    );
    let scope_err = decode_error(
        &missing_scope,
        "POST",
        "/2/sharing/create_shared_link_with_settings",
        "DROPBOX",
    );
    assert_eq!(scope_err.code, "DROPBOX_FORBIDDEN");
    assert_eq!(scope_err.category, "permanent");
    assert!(
        scope_err.message.contains("sharing.write")
            && scope_err.message.contains("Permissions tab"),
        "expected scope hint naming sharing.write, got: {}",
        scope_err.message
    );
    assert_eq!(
        scope_err.attributes.get("required_scope"),
        Some(&Value::String("sharing.write".into()))
    );

    // HTTP 403 access errors (e.g. no_permission / team_access_denied) -> DROPBOX_FORBIDDEN.
    let forbidden_body = serde_json::to_vec(&json!({
        "error_summary": "access_error/no_permission/..",
        "error": { ".tag": "no_permission" }
    }))
    .unwrap();
    let forbidden = response(
        403,
        &forbidden_body,
        &[("content-type", "application/json")],
    );
    let forbidden_err = decode_error(&forbidden, "POST", "/2/files/list_folder", "DROPBOX");
    assert_eq!(forbidden_err.code, "DROPBOX_FORBIDDEN");
    assert_eq!(forbidden_err.category, "permanent");
}

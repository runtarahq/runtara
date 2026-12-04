// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unit tests for `runtara_agent_twilio::kit`: form-urlencoded encoding,
//! path-segment guards, host-proxy error separation, Twilio error envelope
//! parsing, `Retry-After` handling, and `OUTCOME_UNKNOWN` on non-GET writes.

use std::collections::HashMap;

use runtara_agent_twilio::kit::{self, Body, Request};
use runtara_http::HttpResponse;
use serde_json::{Value, json};

fn response(status: u16, body: impl Into<Vec<u8>>, headers: &[(&str, &str)]) -> HttpResponse {
    let mut map = HashMap::new();
    for (k, v) in headers {
        map.insert((*k).to_string(), (*v).to_string());
    }
    HttpResponse {
        status,
        headers: map,
        body: body.into(),
    }
}

#[test]
fn form_encoding_handles_scalars_arrays_objects_nulls_and_escaping() {
    let encoded = kit::encode_form(
        &json!({
            "To": "+1 555-867-5310",
            "Body": "A & B = 100%",
            "SmartEncoded": true,
            "ValidityPeriod": 60,
            "MediaUrl": ["https://a.test/1.png", "https://a.test/2.png"],
            "ChannelConfiguration": {"from": "a@b.test"},
            "Clear": null
        }),
        "TWILIO",
    )
    .unwrap();
    let text = String::from_utf8(encoded).unwrap();
    assert!(text.contains("To=%2B1%20555-867-5310"), "{text}");
    assert!(text.contains("Body=A%20%26%20B%20%3D%20100%25"), "{text}");
    assert!(text.contains("SmartEncoded=true"), "{text}");
    assert!(text.contains("ValidityPeriod=60"), "{text}");
    assert!(
        text.contains(
            "MediaUrl=https%3A%2F%2Fa.test%2F1.png&MediaUrl=https%3A%2F%2Fa.test%2F2.png"
        ),
        "{text}"
    );
    assert!(
        text.contains("ChannelConfiguration=%7B%22from%22%3A%22a%40b.test%22%7D"),
        "{text}"
    );
    assert!(text.contains("Clear="), "{text}");

    let err = kit::encode_form(&json!(["not-an-object"]), "TWILIO").unwrap_err();
    assert_eq!(err.code, "TWILIO_INVALID_REQUEST");

    // Empty arrays emit no key-value pair.
    let empty_arr =
        kit::encode_form(&json!({"To": "+15005550006", "MediaUrl": []}), "TWILIO").unwrap();
    assert_eq!(String::from_utf8(empty_arr).unwrap(), "To=%2B15005550006");
}

#[test]
fn check_path_rejects_empty_and_dot_segments() {
    assert!(kit::check_path("GET", "/Messages/SM123.json", "TWILIO").is_ok());
    assert!(kit::check_path("GET", "/v2/PhoneNumbers/%2B14155552671", "TWILIO").is_ok());

    for bad in [
        "/Messages/.json",
        "/Messages//SM123.json",
        "/Messages/..json",
        "/Messages/%2E%2E.json",
        "/v2/Services/..",
        "/v2/Services/%2e",
        "/v2/Services/",
    ] {
        let err = kit::check_path("GET", bad, "TWILIO")
            .expect_err(&format!("should reject path `{bad}`"));
        assert_eq!(err.code, "TWILIO_INVALID_INPUT");
    }
}

#[test]
fn twilio_error_envelope_surfaces_code_message_and_more_info() {
    let body = serde_json::to_vec(&json!({
        "code": 21211,
        "message": "The 'To' number +15005550001 is not a valid phone number.",
        "more_info": "https://www.twilio.com/docs/errors/21211",
        "status": 400
    }))
    .unwrap();
    let resp = response(400, body, &[("content-type", "application/json")]);
    let err = kit::decode::<Value>(&resp, "POST", "/Messages.json", "TWILIO").unwrap_err();
    assert_eq!(err.code, "TWILIO_REQUEST_FAILED");
    assert_eq!(err.category, "permanent");
    assert!(err.message.contains("21211"), "{}", err.message);
    assert!(err.message.contains("not a valid phone number"));
    assert_eq!(err.attributes.get("twilio_code"), Some(&json!(21211)));
    assert_eq!(
        err.attributes.get("more_info"),
        Some(&json!("https://www.twilio.com/docs/errors/21211"))
    );
}

#[test]
fn status_codes_map_rate_limit_not_found_auth_and_outcome_unknown() {
    // 429 is transient and preserves Retry-After (both seconds and host ms).
    let rate_limited = response(
        429,
        br#"{"code":20429,"message":"Too Many Requests","status":429}"#,
        &[("Retry-After", "7")],
    );
    let err = kit::decode::<Value>(&rate_limited, "POST", "/Messages.json", "TWILIO").unwrap_err();
    assert_eq!(err.code, "TWILIO_RATE_LIMITED");
    assert_eq!(err.category, "transient");
    assert_eq!(err.retry_after_ms, Some(7000));

    let rate_limited_ms = response(429, b"slow down", &[("retry-after-ms", "1250")]);
    let err =
        kit::decode::<Value>(&rate_limited_ms, "GET", "/Messages.json", "TWILIO").unwrap_err();
    assert_eq!(err.retry_after_ms, Some(1250));

    // Oversized Retry-After saturates instead of overflowing.
    let huge_retry = response(
        429,
        b"slow down",
        &[("Retry-After", "18446744073709551615")],
    );
    let err = kit::decode::<Value>(&huge_retry, "GET", "/Messages.json", "TWILIO").unwrap_err();
    assert_eq!(err.retry_after_ms, Some(u64::MAX));

    // Verify per-verification attempt lockouts (60202, 60203) are permanent, not retried.
    for code in [60202, 60203] {
        let lockout = response(
            429,
            format!(r#"{{"code":{code},"message":"Max attempts reached","status":429}}"#),
            &[],
        );
        let err = kit::decode::<Value>(
            &lockout,
            "POST",
            "/v2/Services/VA1/VerificationCheck",
            "TWILIO",
        )
        .unwrap_err();
        assert_eq!(err.code, "TWILIO_VERIFY_MAX_ATTEMPTS");
        assert_eq!(err.category, "permanent");
    }

    // 404 maps to NOT_FOUND.
    let not_found = response(
        404,
        br#"{"code":20404,"message":"The requested resource was not found","status":404}"#,
        &[],
    );
    let err = kit::decode::<Value>(&not_found, "GET", "/Messages/SM0.json", "TWILIO").unwrap_err();
    assert_eq!(err.code, "TWILIO_NOT_FOUND");
    assert_eq!(err.category, "permanent");

    // 401 maps to UNAUTHORIZED; 403 maps to FORBIDDEN (valid credentials, denied action).
    let unauth = response(401, br#"{"code":20003,"message":"Authenticate"}"#, &[]);
    let err = kit::decode::<Value>(&unauth, "GET", "/Messages.json", "TWILIO").unwrap_err();
    assert_eq!(err.code, "TWILIO_UNAUTHORIZED");
    assert_eq!(err.category, "permanent");
    assert_eq!(err.attributes.get("twilio_code"), Some(&json!(20003)));

    let forbidden = response(
        403,
        br#"{"code":20403,"message":"Forbidden","more_info":"https://www.twilio.com/docs/errors/20403"}"#,
        &[],
    );
    let err = kit::decode::<Value>(
        &forbidden,
        "POST",
        "/v2/Services/VA1/Verifications",
        "TWILIO",
    )
    .unwrap_err();
    assert_eq!(err.code, "TWILIO_FORBIDDEN");
    assert_eq!(err.category, "permanent");
    assert_eq!(err.attributes.get("twilio_code"), Some(&json!(20403)));
    assert_eq!(
        err.attributes.get("more_info"),
        Some(&json!("https://www.twilio.com/docs/errors/20403"))
    );

    // 5xx is transient on GET, permanent OUTCOME_UNKNOWN on POST/DELETE.
    let server_err = response(503, b"Service Unavailable", &[]);
    let read_err =
        kit::decode::<Value>(&server_err, "GET", "/Messages.json", "TWILIO").unwrap_err();
    assert_eq!(read_err.code, "TWILIO_UPSTREAM_ERROR");
    assert_eq!(read_err.category, "transient");

    for method in ["POST", "DELETE"] {
        let write_err =
            kit::decode::<Value>(&server_err, method, "/Messages.json", "TWILIO").unwrap_err();
        assert_eq!(write_err.code, "TWILIO_OUTCOME_UNKNOWN");
        assert_eq!(write_err.category, "permanent");
    }

    // Network errors follow the same read vs write rule.
    assert_eq!(
        kit::network_error("GET", "/Messages.json", "TWILIO", "timeout").category,
        "transient"
    );
    assert_eq!(
        kit::network_error("POST", "/Messages.json", "TWILIO", "timeout").code,
        "TWILIO_OUTCOME_UNKNOWN"
    );
}

#[test]
fn proxy_errors_are_separated_from_twilio_errors() {
    let missing = response(
        404,
        br#"{"code":"CONNECTION_NOT_FOUND","error":"connection missing"}"#,
        &[],
    );
    let err = kit::decode::<Value>(&missing, "GET", "/Messages.json", "TWILIO").unwrap_err();
    assert_eq!(err.code, "TWILIO_MISSING_CONNECTION");

    let transient_auth = response(
        502,
        br#"{"code":"CREDENTIAL_RESOLUTION_FAILED","error":"seal busy","permanent":false}"#,
        &[],
    );
    let err =
        kit::decode::<Value>(&transient_auth, "POST", "/Messages.json", "TWILIO").unwrap_err();
    assert_eq!(err.code, "TWILIO_AUTH_UNAVAILABLE");
    assert_eq!(err.category, "transient");

    for payload in [
        &br#"{"code":"CREDENTIAL_RESOLUTION_FAILED","error":"bad creds","permanent":true}"#[..],
        &br#"{"code":"CREDENTIAL_RESOLUTION_FAILED","error":"bad creds"}"#[..],
    ] {
        let perm_auth = response(401, payload, &[]);
        let err = kit::decode::<Value>(&perm_auth, "POST", "/Messages.json", "TWILIO").unwrap_err();
        assert_eq!(err.code, "TWILIO_UNAUTHORIZED");
        assert_eq!(err.category, "permanent");
    }

    let rejected_ep = response(
        403,
        br#"{"code":"NAMED_ENDPOINT_REJECTED","error":"unknown endpoint"}"#,
        &[],
    );
    let err =
        kit::decode::<Value>(&rejected_ep, "GET", "/v2/PhoneNumbers/%2B1", "TWILIO").unwrap_err();
    assert_eq!(err.code, "TWILIO_ENDPOINT_REJECTED");

    let too_large = response(
        502,
        br#"{"code":"RESPONSE_TOO_LARGE","error":"over 8 MiB"}"#,
        &[],
    );
    assert_eq!(
        kit::decode::<Value>(&too_large, "GET", "/Messages.json", "TWILIO")
            .unwrap_err()
            .code,
        "TWILIO_RESPONSE_TOO_LARGE"
    );
    assert_eq!(
        kit::decode::<Value>(&too_large, "POST", "/Messages.json", "TWILIO")
            .unwrap_err()
            .code,
        "TWILIO_OUTCOME_UNKNOWN"
    );
}

#[test]
fn empty_204_decodes_to_null_and_request_builder_tracks_content_type() {
    let resp = response(204, b"", &[]);
    let out: Value = kit::decode(&resp, "DELETE", "/Messages/SM1.json", "TWILIO").unwrap();
    assert_eq!(out, Value::Null);

    let req = Request::new("POST", "/Messages.json".into())
        .form_body(Body::new().field("To", &"+15005550006"), "TWILIO")
        .unwrap();
    assert_eq!(req.body_form(), Some("To=%2B15005550006"));
    assert_eq!(req.body_json(), None);

    // Malformed 2xx JSON is permanent INVALID_RESPONSE on GET and OUTCOME_UNKNOWN on POST.
    let malformed = response(200, b"{not-json", &[("content-type", "application/json")]);
    let get_err = kit::decode::<Value>(&malformed, "GET", "/Messages.json", "TWILIO").unwrap_err();
    assert_eq!(get_err.code, "TWILIO_INVALID_RESPONSE");
    assert_eq!(get_err.category, "permanent");
    let post_err =
        kit::decode::<Value>(&malformed, "POST", "/Messages.json", "TWILIO").unwrap_err();
    assert_eq!(post_err.code, "TWILIO_OUTCOME_UNKNOWN");
    assert_eq!(post_err.category, "permanent");
}

// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Request builder, path encoding, and PrestaShop/API Platform error mapping tests.
#![allow(clippy::result_large_err)]

use std::collections::HashMap;

use runtara_agent_prestashop::kit;
use serde_json::{Value, json};

fn response(status: u16, body: &str, headers: &[(&str, &str)]) -> runtara_http::HttpResponse {
    runtara_http::HttpResponse {
        status,
        body: body.as_bytes().to_vec(),
        headers: headers
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect::<HashMap<_, _>>(),
    }
}

fn decode<T: serde::de::DeserializeOwned>(
    method: &str,
    path: &str,
    resp: runtara_http::HttpResponse,
) -> Result<T, kit::AgentError> {
    kit::decode(&resp, method, path, "PRESTASHOP")
}

#[test]
fn symfony_violations_and_problem_details_strip_debug_traces() {
    let violations_body = json!({
        "title": "An error occurred",
        "detail": "names: This value should not be blank.",
        "violations": [
            {"propertyPath": "names", "message": "This value should not be blank."},
            {"propertyPath": "parentCategoryId", "message": "This value should be positive."}
        ],
        "trace": [{"file": "/var/www/html/vendor/symfony/validator.php"}]
    })
    .to_string();
    let err = decode::<Value>(
        "POST",
        "/admin-api/categories",
        response(
            422,
            &violations_body,
            &[("content-type", "application/problem+json")],
        ),
    )
    .unwrap_err();
    assert_eq!(err.code, "PRESTASHOP_REQUEST_FAILED");
    assert_eq!(err.category, "permanent");
    assert!(
        err.message.contains("names: This value should not be blank.; parentCategoryId: This value should be positive."),
        "{}",
        err.message
    );
    assert!(!err.message.contains("vendor/symfony"), "{}", err.message);

    // Problem Details with detail + stack trace (no violations).
    let problem_body = json!({
        "title": "An error occurred",
        "detail": "Product with ID 999999 was not found.",
        "trace": [{"file": "/var/www/html/src/Adapter/Product.php"}]
    })
    .to_string();
    let err = decode::<Value>(
        "GET",
        "/admin-api/products/999999",
        response(
            404,
            &problem_body,
            &[("content-type", "application/problem+json")],
        ),
    )
    .unwrap_err();
    assert_eq!(err.code, "PRESTASHOP_NOT_FOUND");
    assert_eq!(
        err.message,
        "PRESTASHOP HTTP 404 at /admin-api/products/999999: Product with ID 999999 was not found."
    );
    assert!(!err.message.contains("Adapter/Product.php"));

    // OAuth2 error_description + hint.
    let oauth_body = json!({
        "error": "access_denied",
        "error_description": "The resource owner or authorization server denied the request.",
        "hint": "Check the scope requested"
    })
    .to_string();
    assert_eq!(
        kit::prestashop_error_message(oauth_body.as_bytes()).as_deref(),
        Some(
            "The resource owner or authorization server denied the request. (Check the scope requested)"
        )
    );

    // Null or blank earlier keys fall through to later non-empty keys.
    assert_eq!(
        kit::prestashop_error_message(br#"{"detail":null,"message":"Fallback message"}"#)
            .as_deref(),
        Some("Fallback message")
    );
    assert_eq!(
        kit::prestashop_error_message(br#"{"detail":"  ","error_description":"OAuth fallback"}"#)
            .as_deref(),
        Some("OAuth fallback")
    );
    assert_eq!(
        kit::prestashop_error_message(br#"{"title":"","error":"invalid_scope"}"#).as_deref(),
        Some("invalid_scope")
    );

    // Case-insensitive JSON Content-Type rejects malformed JSON instead of wrapping as String.
    let upper_ct_bad_json = decode::<Value>(
        "GET",
        "/admin-api/products",
        response(200, "not-json", &[("Content-Type", "APPLICATION/JSON")]),
    )
    .unwrap_err();
    assert_eq!(upper_ct_bad_json.code, "PRESTASHOP_INVALID_RESPONSE");
}

#[test]
fn separates_401_unauthorized_from_403_forbidden_and_omits_colon_on_empty_body() {
    let unauth = decode::<Value>(
        "GET",
        "/admin-api/products",
        response(401, r#"{"detail":"Expired JWT Token"}"#, &[]),
    )
    .unwrap_err();
    assert_eq!(unauth.code, "PRESTASHOP_UNAUTHORIZED");
    assert_eq!(unauth.category, "permanent");
    assert!(unauth.message.contains("Expired JWT Token"));
    assert_eq!(unauth.attributes["status_code"], json!("401"));

    let forbidden = decode::<Value>(
        "GET",
        "/admin-api/products",
        response(403, r#"{"detail":"Invalid scope"}"#, &[]),
    )
    .unwrap_err();
    assert_eq!(forbidden.code, "PRESTASHOP_FORBIDDEN");
    assert_eq!(forbidden.category, "permanent");
    assert!(forbidden.message.contains("Invalid scope"));
    assert!(forbidden.message.contains("Scope"));

    let empty_404 =
        decode::<Value>("GET", "/admin-api/products/9", response(404, "", &[])).unwrap_err();
    assert_eq!(empty_404.code, "PRESTASHOP_NOT_FOUND");
    assert_eq!(
        empty_404.message,
        "PRESTASHOP HTTP 404 at /admin-api/products/9"
    );
}

#[test]
fn rate_limits_parse_retry_after_headers_with_overflow_saturation() {
    let seconds = decode::<Value>(
        "GET",
        "/admin-api/products",
        response(429, "", &[("Retry-After", "12")]),
    )
    .unwrap_err();
    assert_eq!(seconds.code, "PRESTASHOP_RATE_LIMITED");
    assert_eq!(seconds.category, "transient");
    assert_eq!(seconds.retry_after_ms, Some(12_000));

    let ms = decode::<Value>(
        "GET",
        "/admin-api/products",
        response(
            429,
            "",
            &[("Retry-After-Ms", "2500"), ("Retry-After", "12")],
        ),
    )
    .unwrap_err();
    assert_eq!(ms.retry_after_ms, Some(2_500));

    let overflow = decode::<Value>(
        "GET",
        "/admin-api/products",
        response(429, "", &[("Retry-After", "18446744073709551615")]),
    )
    .unwrap_err();
    assert_eq!(overflow.retry_after_ms, Some(u64::MAX));
}

#[test]
fn only_reads_retry_on_5xx_network_or_decode_errors() {
    let read_503 = decode::<Value>(
        "GET",
        "/admin-api/products",
        response(503, "Unavailable", &[]),
    )
    .unwrap_err();
    assert_eq!(read_503.code, "PRESTASHOP_UPSTREAM_ERROR");
    assert_eq!(read_503.category, "transient");

    for method in ["POST", "PATCH", "PUT", "DELETE"] {
        let write_503 =
            decode::<Value>(method, "/admin-api/products", response(503, "", &[])).unwrap_err();
        assert_eq!(write_503.code, "PRESTASHOP_OUTCOME_UNKNOWN", "{method}");
        assert_eq!(write_503.category, "permanent", "{method}");

        let net_err = kit::network_error(method, "/admin-api/products", "PRESTASHOP", "timed out");
        assert_eq!(net_err.code, "PRESTASHOP_OUTCOME_UNKNOWN", "{method}");
        assert_eq!(net_err.category, "permanent", "{method}");

        let bad_json = decode::<Value>(
            method,
            "/admin-api/products",
            response(200, "{not json", &[("content-type", "application/json")]),
        )
        .unwrap_err();
        assert_eq!(bad_json.code, "PRESTASHOP_OUTCOME_UNKNOWN", "{method}");
    }

    let read_net = kit::network_error("GET", "/admin-api/products", "PRESTASHOP", "timed out");
    assert_eq!(read_net.code, "PRESTASHOP_NETWORK_ERROR");
    assert_eq!(read_net.category, "transient");

    let read_too_large =
        kit::network_error("GET", "/admin-api/products", "PRESTASHOP", "HTTP_TOO_LARGE");
    assert_eq!(read_too_large.code, "PRESTASHOP_RESPONSE_TOO_LARGE");
    assert_eq!(read_too_large.category, "permanent");

    let write_too_large = kit::network_error(
        "POST",
        "/admin-api/products",
        "PRESTASHOP",
        "HTTP_TOO_LARGE",
    );
    assert_eq!(write_too_large.code, "PRESTASHOP_OUTCOME_UNKNOWN");

    let read_bad_json = decode::<Value>(
        "GET",
        "/admin-api/products",
        response(200, "{not json", &[("content-type", "application/json")]),
    )
    .unwrap_err();
    assert_eq!(read_bad_json.code, "PRESTASHOP_INVALID_RESPONSE");
    assert_eq!(read_bad_json.category, "permanent");
}

#[test]
fn proxy_errors_and_empty_204_responses_decode_distinctly() {
    let empty_204: Value =
        decode("DELETE", "/admin-api/products/1", response(204, "", &[])).unwrap();
    assert_eq!(empty_204, Value::Null);

    let missing_conn = decode::<Value>(
        "GET",
        "/admin-api/products",
        response(
            404,
            r#"{"code":"CONNECTION_NOT_FOUND","error":"no such connection"}"#,
            &[("content-type", "application/json")],
        ),
    )
    .unwrap_err();
    assert_eq!(missing_conn.code, "PRESTASHOP_MISSING_CONNECTION");
    assert_eq!(missing_conn.category, "permanent");

    let perm_cred = decode::<Value>(
        "POST",
        "/admin-api/products",
        response(
            401,
            r#"{"code":"CREDENTIAL_RESOLUTION_FAILED","error":"invalid_client","permanent":true}"#,
            &[("content-type", "application/json")],
        ),
    )
    .unwrap_err();
    assert_eq!(perm_cred.code, "PRESTASHOP_UNAUTHORIZED");
    assert_eq!(perm_cred.category, "permanent");

    let transient_cred = decode::<Value>(
        "POST",
        "/admin-api/products",
        response(
            503,
            r#"{"code":"CREDENTIAL_RESOLUTION_FAILED","error":"token endpoint 503","permanent":false}"#,
            &[("content-type", "application/json")],
        ),
    )
    .unwrap_err();
    assert_eq!(transient_cred.code, "PRESTASHOP_AUTH_UNAVAILABLE");
    assert_eq!(transient_cred.category, "transient");

    let too_large_read = decode::<Value>(
        "GET",
        "/admin-api/products",
        response(
            502,
            r#"{"code":"RESPONSE_TOO_LARGE","error":"body exceeded limit"}"#,
            &[("content-type", "application/json")],
        ),
    )
    .unwrap_err();
    assert_eq!(too_large_read.code, "PRESTASHOP_RESPONSE_TOO_LARGE");
    assert_eq!(too_large_read.category, "permanent");

    let too_large_write = decode::<Value>(
        "POST",
        "/admin-api/products",
        response(
            502,
            r#"{"code":"RESPONSE_TOO_LARGE","error":"body exceeded limit"}"#,
            &[("content-type", "application/json")],
        ),
    )
    .unwrap_err();
    assert_eq!(too_large_write.code, "PRESTASHOP_OUTCOME_UNKNOWN");
}

#[test]
fn path_encoding_and_php_query_builders_handle_edge_cases() {
    assert_eq!(kit::encode_path(&"."), "%2E");
    assert_eq!(kit::encode_path(&".."), "%2E%2E");
    assert_eq!(kit::encode_path(&"a/b c"), "a%2Fb%20c");

    let req = kit::Request::new("GET", "/admin-api/products".into())
        .query_object(
            "filters",
            &json!({"name": "mug", "ids": [1, 2], "ignored": null}),
        )
        .query_each("tags", &["sale".to_string(), "new".to_string()]);
    let mut pairs = req.query_pairs().to_vec();
    pairs.sort();
    assert_eq!(
        pairs,
        vec![
            ("filters[ids][0]".into(), "1".into()),
            ("filters[ids][1]".into(), "2".into()),
            ("filters[name]".into(), "mug".into()),
            ("tags[0]".into(), "sale".into()),
            ("tags[1]".into(), "new".into()),
        ]
    );
}

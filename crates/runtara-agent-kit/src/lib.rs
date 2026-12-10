// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shared error envelope, connection wrapper, parameter/body builders, and
//! HTTP/REST request kit used by Runtara agents.

#![allow(clippy::result_large_err)]

mod body;
mod connection;
mod error;
#[cfg(feature = "http")]
mod http;
mod params;

pub use body::{Body, encode_form};
pub use connection::{RawConnection, require_connection};
pub use error::AgentError;
#[cfg(feature = "http")]
pub use http::{
    DEFAULT_TIMEOUT_MS, ERROR_BODY_LIMIT, Graphql, Protocol, QueryObjectStyle, Request,
    default_decode_error, default_decode_success, default_retry_after_ms, header, is_default_read,
    is_json, network_error, outcome_unknown, retry_after_ms_float, testing, truncate_body,
};
pub use params::{
    ParamValue, check_path, check_path_with_suffix, encode_path, nullable, percent_encode,
};

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn agent_error_serializes_and_converts_to_string() {
        let err = AgentError::transient("TEST_RATE_LIMITED", "slow down")
            .with_retry_after_ms(2500)
            .with_attr("path", "/items")
            .with_attr_value("count", json!(3));
        assert_eq!(err.category, "transient");
        assert_eq!(err.severity, "warning");
        assert_eq!(err.retry_after_ms, Some(2500));
        assert_eq!(err.to_string(), "[TEST_RATE_LIMITED] slow down");

        let json_str: String = err.into();
        let parsed: Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed["code"], "TEST_RATE_LIMITED");
        assert_eq!(parsed["retry_after_ms"], 2500);
        assert_eq!(parsed["attributes"]["path"], "/items");
        assert_eq!(parsed["attributes"]["count"], 3);

        let perm = AgentError::permanent("TEST_BAD", "bad").with_retry_after_ms(None);
        assert_eq!(perm.retry_after_ms, None);
        let parsed: Value = serde_json::from_str(&String::from(perm)).unwrap();
        assert!(parsed.get("retry_after_ms").is_none());
        assert!(parsed.get("attributes").is_none());
    }

    #[test]
    fn require_connection_handles_some_and_none() {
        let missing = require_connection(&None, "DEMO").unwrap_err();
        assert_eq!(missing.code, "DEMO_MISSING_CONNECTION");
        assert_eq!(missing.category, "permanent");

        let conn = RawConnection {
            connection_id: "c1".into(),
            connection_subtype: None,
            integration_id: "demo".into(),
            parameters: json!({}),
            metadata: Some(json!({"region": "eu"})),
            rate_limit_config: None,
        };
        let opt = Some(conn);
        assert_eq!(
            require_connection(&opt, "DEMO").unwrap().connection_id,
            "c1"
        );
    }

    #[test]
    fn raw_connection_deserializes_with_or_without_metadata() {
        let without: RawConnection = serde_json::from_value(json!({
            "connection_id": "c1",
            "integration_id": "demo",
            "parameters": {}
        }))
        .unwrap();
        assert!(without.metadata.is_none());

        let with: RawConnection = serde_json::from_value(json!({
            "connection_id": "c2",
            "integration_id": "demo",
            "parameters": {},
            "metadata": {"k": "v"}
        }))
        .unwrap();
        assert_eq!(with.metadata, Some(json!({"k": "v"})));
    }

    #[test]
    fn nullable_distinguishes_absent_null_and_value() {
        #[derive(Deserialize, PartialEq, Debug)]
        struct Input {
            #[serde(default, deserialize_with = "nullable")]
            note: Option<Option<String>>,
        }
        let absent: Input = serde_json::from_value(json!({})).unwrap();
        assert_eq!(absent.note, None);
        let cleared: Input = serde_json::from_value(json!({"note": null})).unwrap();
        assert_eq!(cleared.note, Some(None));
        let set: Input = serde_json::from_value(json!({"note": "hi"})).unwrap();
        assert_eq!(set.note, Some(Some("hi".into())));
    }

    #[test]
    fn path_segments_cannot_climb() {
        assert_eq!(encode_path("."), "%2E");
        assert_eq!(encode_path(".."), "%2E%2E");
        assert_eq!(encode_path("a/b c"), "a%2Fb%20c");
        assert_eq!(encode_path(&42_i64), "42");
        assert_eq!(encode_path("safe-id_1.2~"), "safe-id_1.2~");
    }

    #[test]
    fn check_path_rejects_empty_and_dot_segments() {
        assert!(check_path("GET", "/v1/items/123", "TEST").is_ok());
        for bad in [
            "/",
            "/v1//items",
            "/v1/items/",
            "/v1/./items",
            "/v1/../items",
            "/v1/%2e/x",
            "/v1/%2E%2E/x",
        ] {
            let err = check_path("DELETE", bad, "TEST").unwrap_err();
            assert_eq!(err.code, "TEST_INVALID_REQUEST", "path: {bad}");
        }
        let err = check_path_with_suffix("GET", "/Messages/.json", "TWILIO", ".json").unwrap_err();
        assert_eq!(err.code, "TWILIO_INVALID_REQUEST");
        let err =
            check_path_with_suffix("GET", "/Messages/%2E%2E.json", "TWILIO", ".json").unwrap_err();
        assert_eq!(err.code, "TWILIO_INVALID_REQUEST");
        assert!(check_path_with_suffix("GET", "/Messages/SM123.json", "TWILIO", ".json").is_ok());
    }

    #[test]
    fn body_envelope_and_form_encoding() {
        let built = Body::new()
            .field("name", &"Ada")
            .field_opt("missing", &None::<String>)
            .field_opt("present", &Some(7))
            .envelope("user")
            .build("TEST")
            .unwrap();
        assert_eq!(built, json!({"user": {"name": "Ada", "present": 7}}));

        let form = encode_form(
            &json!({
                "To": "+15005550006",
                "MediaUrl": ["https://a", "https://b"],
                "Meta": {"a": 1}
            }),
            "TWILIO",
        )
        .unwrap();
        let form = String::from_utf8(form).unwrap();
        assert!(form.contains("To=%2B15005550006"));
        assert!(form.contains("MediaUrl=https%3A%2F%2Fa&MediaUrl=https%3A%2F%2Fb"));
        assert!(form.contains("Meta=%7B%22a%22%3A1%7D"));

        let err = encode_form(&json!(["not-an-object"]), "TWILIO").unwrap_err();
        assert_eq!(err.code, "TWILIO_INVALID_REQUEST");
    }

    #[cfg(feature = "http")]
    mod http_tests {
        use super::*;

        struct Demo;
        impl Protocol for Demo {
            fn outcome_unknown_hint() -> &'static str {
                "It may have been carried out; check before sending it again"
            }
        }

        struct MagentoLike;
        impl Protocol for MagentoLike {
            const QUERY_OBJECT_STYLE: QueryObjectStyle = QueryObjectStyle::IndexedOrEmpty;
            fn outcome_unknown_hint() -> &'static str {
                "check before retrying"
            }
        }

        struct FreshBooksLike;
        impl Protocol for FreshBooksLike {
            const QUERY_OBJECT_STYLE: QueryObjectStyle = QueryObjectStyle::Unindexed;
            fn outcome_unknown_hint() -> &'static str {
                "check before retrying"
            }
        }

        #[test]
        fn empty_and_non_json_and_invalid_json_2xx_decoding() {
            let empty = testing::response(204, "", &[]);
            let val: Value = Demo::decode(&empty, "DELETE", "/x", "DEMO", false).unwrap();
            assert_eq!(val, Value::Null);

            let plain = testing::response(200, "ok", &[("content-type", "text/plain")]);
            let val: Value = Demo::decode(&plain, "GET", "/x", "DEMO", true).unwrap();
            assert_eq!(val, Value::String("ok".into()));

            let bad = testing::response(200, "{broken", &[("content-type", "application/json")]);
            let err = Demo::decode::<Value>(&bad, "GET", "/x", "DEMO", true).unwrap_err();
            assert_eq!(err.code, "DEMO_INVALID_RESPONSE");
            assert_eq!(err.category, "permanent");

            let write_bad = Demo::decode::<Value>(&bad, "POST", "/x", "DEMO", false).unwrap_err();
            assert_eq!(write_bad.code, "DEMO_OUTCOME_UNKNOWN");
            assert_eq!(write_bad.category, "permanent");
        }

        #[test]
        fn status_codes_and_write_unknown_retry_semantics() {
            for (status, resendable, expected_code, expected_cat) in [
                (400, true, "DEMO_REQUEST_FAILED", "permanent"),
                (401, true, "DEMO_UNAUTHORIZED", "permanent"),
                (403, false, "DEMO_UNAUTHORIZED", "permanent"),
                (404, true, "DEMO_REQUEST_FAILED", "permanent"),
                (429, false, "DEMO_RATE_LIMITED", "transient"),
                (500, true, "DEMO_UPSTREAM_ERROR", "transient"),
                (503, true, "DEMO_UPSTREAM_ERROR", "transient"),
                (500, false, "DEMO_OUTCOME_UNKNOWN", "permanent"),
                (502, false, "DEMO_OUTCOME_UNKNOWN", "permanent"),
            ] {
                let resp = testing::response(status, "err", &[]);
                let err = Demo::decode::<Value>(&resp, "POST", "/orders", "DEMO", resendable)
                    .unwrap_err();
                assert_eq!(
                    err.code, expected_code,
                    "status={status} resendable={resendable}"
                );
                assert_eq!(
                    err.category, expected_cat,
                    "status={status} resendable={resendable}"
                );
                assert_eq!(
                    err.attributes.get("status_code"),
                    Some(&json!(status.to_string()))
                );
                assert_eq!(err.attributes.get("path"), Some(&json!("/orders")));
            }

            let net_read = network_error::<Demo>("GET", "/orders", "DEMO", "timed out", true);
            assert_eq!(net_read.code, "DEMO_NETWORK_ERROR");
            assert_eq!(net_read.category, "transient");

            let net_write = network_error::<Demo>("POST", "/orders", "DEMO", "timed out", false);
            assert_eq!(net_write.code, "DEMO_OUTCOME_UNKNOWN");
            assert_eq!(net_write.category, "permanent");
        }

        #[test]
        fn retry_after_ms_prefers_host_header_and_handles_float() {
            let resp = testing::response(
                429,
                "slow",
                &[("Retry-After-Ms", "1250"), ("Retry-After", "60")],
            );
            assert_eq!(default_retry_after_ms(&resp.headers), Some(1250));

            let secs = testing::response(429, "slow", &[("Retry-After", "3")]);
            assert_eq!(default_retry_after_ms(&secs.headers), Some(3000));

            let frac = testing::response(429, "slow", &[("Retry-After", "1.25")]);
            assert_eq!(retry_after_ms_float(&frac.headers), Some(1250));
        }

        #[test]
        fn request_builders_query_objects_and_form() {
            let req = Request::<Demo>::new("GET", "/items".into())
                .query("status", &"open")
                .query_each("tag", &["a", "b"])
                .header("X-Test", &123);
            assert_eq!(
                req.query_pairs(),
                &[
                    ("status".into(), "open".into()),
                    ("tag".into(), "a".into()),
                    ("tag".into(), "b".into()),
                ]
            );
            assert_eq!(req.header_pairs(), &[("X-Test".into(), "123".into())]);

            let mag = Request::<MagentoLike>::new("GET", "/orders".into())
                .query_object("searchCriteria", &json!({}));
            assert_eq!(
                mag.query_pairs(),
                &[("searchCriteria".into(), String::new())]
            );

            let fb = Request::<FreshBooksLike>::new("GET", "/invoices".into())
                .query_object("search", &json!({"ids": [1, 2]}));
            assert_eq!(
                fb.query_pairs(),
                &[
                    ("search[ids][]".into(), "1".into()),
                    ("search[ids][]".into(), "2".into())
                ]
            );

            let form_req = Request::<Demo>::new("POST", "/msg".into())
                .form_body(Body::new().field("To", &"+15005550006"), "DEMO")
                .unwrap();
            assert_eq!(form_req.body_form(), Some("To=%2B15005550006"));
            assert_eq!(form_req.body_json(), None);
        }
    }
}

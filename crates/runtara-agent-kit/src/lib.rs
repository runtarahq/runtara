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
    DEFAULT_TIMEOUT_MS, ERROR_BODY_LIMIT, Empty2xx, Graphql, Protocol, ProxyErrorHints,
    QueryObjectStyle, Request, decode_proxy_error, default_decode_error, default_decode_success,
    default_retry_after_ms, format_http_message, header, is_default_read, is_json, network_error,
    outcome_unknown, retry_after_ms_float, testing, truncate_body,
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
            assert_eq!(err.code, "TEST_INVALID_INPUT", "path: {bad}");
        }
        let err = check_path_with_suffix("GET", "/Messages/.json", "TWILIO", ".json").unwrap_err();
        assert_eq!(err.code, "TWILIO_INVALID_INPUT");
        let err =
            check_path_with_suffix("GET", "/Messages/%2E%2E.json", "TWILIO", ".json").unwrap_err();
        assert_eq!(err.code, "TWILIO_INVALID_INPUT");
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

    #[test]
    fn encode_path_escapes_reserved_uri_chars() {
        assert_eq!(encode_path("a/b c?d#e"), "a%2Fb%20c%3Fd%23e");
        assert_eq!(
            encode_path("alice+promo@example.com"),
            "alice%2Bpromo%40example.com"
        );
    }

    #[test]
    fn check_path_handles_mixed_dot_encodings_and_valid_dots() {
        for bad in ["/v1/.%2E/items", "/v1/%2E%2e/items"] {
            let err = check_path("GET", bad, "TEST").unwrap_err();
            assert_eq!(err.code, "TEST_INVALID_INPUT", "path={bad}");
            assert_eq!(err.category, "permanent", "path={bad}");
            assert_eq!(err.attributes.get("path"), Some(&json!(bad)));
        }
        for ok in [
            "/v1/.../items",
            "/v1/INV.0001",
            "/v1/v1.2",
            "/v1/%2B14155552671",
        ] {
            assert!(check_path("GET", ok, "TEST").is_ok(), "path={ok}");
        }
        let err = check_path_with_suffix("GET", "/Messages/..json", "TEST", ".json").unwrap_err();
        assert_eq!(err.code, "TEST_INVALID_INPUT");
        assert_eq!(err.category, "permanent");
    }

    #[test]
    fn encode_form_handles_scalars_empty_arrays_nulls_and_escaping() {
        let encoded = encode_form(
            &json!({
                "Note": "A & B = 100%",
                "Active": true,
                "Timeout": 60,
                "Clear": null,
                "MediaUrl": [],
            }),
            "TEST",
        )
        .unwrap();
        let text = String::from_utf8(encoded).unwrap();
        let pairs: Vec<&str> = text.split('&').collect();
        assert!(pairs.contains(&"Note=A%20%26%20B%20%3D%20100%25"), "{text}");
        assert!(pairs.contains(&"Active=true"), "{text}");
        assert!(pairs.contains(&"Timeout=60"), "{text}");
        assert!(pairs.contains(&"Clear="), "{text}");
        assert!(!text.contains("MediaUrl"), "{text}");
    }

    #[test]
    fn body_envelope_preserves_explicit_nulls_and_handles_empty() {
        let absent: Option<Option<String>> = None;
        let cleared: Option<Option<String>> = Some(None);
        let built = Body::new()
            .field_opt("omitted", &absent)
            .field_opt("cleared", &cleared)
            .envelope("data")
            .build("TEST")
            .unwrap();
        assert_eq!(built, json!({"data": {"cleared": null}}));

        let empty = Body::new().envelope("data").build("TEST").unwrap();
        assert_eq!(empty, json!({"data": {}}));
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

        struct ExplodedLike;
        impl Protocol for ExplodedLike {
            const EXPLODE_QUERY_LISTS: bool = true;
            fn outcome_unknown_hint() -> &'static str {
                "Check before retrying"
            }
        }

        struct PhpIndexedLike;
        impl Protocol for PhpIndexedLike {
            const EXPLODE_QUERY_LISTS: bool = true;
            const INDEXED_QUERY_LISTS: bool = true;
            fn outcome_unknown_hint() -> &'static str {
                "Check before retrying"
            }
        }

        struct IndexedOnlyLike;
        impl Protocol for IndexedOnlyLike {
            const EXPLODE_QUERY_LISTS: bool = false;
            const INDEXED_QUERY_LISTS: bool = true;
            fn outcome_unknown_hint() -> &'static str {
                "Check before retrying"
            }
        }

        struct PatchResendable;
        impl Protocol for PatchResendable {
            fn outcome_unknown_hint() -> &'static str {
                "Check the portal before retrying"
            }
            fn can_resend(
                method: &str,
                _path: &str,
                _headers: &[(String, String)],
                _graphql: Option<Graphql>,
            ) -> bool {
                method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("PATCH")
            }
        }

        #[test]
        fn header_lookup_is_case_insensitive_and_trims_whitespace() {
            let resp = testing::response(200, "", &[("X-Message-Id", "  abc-123  ")]);
            assert_eq!(header(&resp.headers, "x-message-id"), Some("abc-123"));
            assert_eq!(header(&resp.headers, "X-Missing"), None);
        }

        #[test]
        fn retry_after_handles_overflow_invalid_values_and_429_propagation() {
            let overflow =
                testing::response(429, "slow", &[("Retry-After", &u64::MAX.to_string())]);
            assert_eq!(default_retry_after_ms(&overflow.headers), Some(u64::MAX));

            let http_date = testing::response(
                429,
                "slow",
                &[("Retry-After", "Wed, 21 Oct 2026 07:28:00 GMT")],
            );
            assert_eq!(default_retry_after_ms(&http_date.headers), None);

            for bad in ["-1.0", "NaN", "inf"] {
                let r = testing::response(429, "slow", &[("Retry-After", bad)]);
                assert_eq!(retry_after_ms_float(&r.headers), None, "bad={bad}");
            }
            let huge = testing::response(429, "slow", &[("Retry-After", "1e30")]);
            assert_eq!(retry_after_ms_float(&huge.headers), Some(u64::MAX));

            let with_hint = testing::response(
                429,
                "slow",
                &[("Retry-After-Ms", "1500"), ("Retry-After", "9")],
            );
            let err =
                Demo::decode::<Value>(&with_hint, "POST", "/orders", "DEMO", false).unwrap_err();
            assert_eq!(err.code, "DEMO_RATE_LIMITED");
            assert_eq!(err.retry_after_ms, Some(1500));
        }

        #[test]
        fn query_list_and_object_styles_cover_all_protocol_flags() {
            let comma = Request::<Demo>::new("GET", "/items".into())
                .query("tags", &vec!["a", "b"])
                .query_each_opt("skip", &Option::<Vec<String>>::None);
            assert_eq!(comma.query_pairs(), &[("tags".into(), "a,b".into())]);

            let exploded =
                Request::<ExplodedLike>::new("GET", "/items".into()).query("tags", &vec!["a", "b"]);
            assert_eq!(
                exploded.query_pairs(),
                &[("tags".into(), "a".into()), ("tags".into(), "b".into())]
            );

            let php = Request::<PhpIndexedLike>::new("GET", "/items".into())
                .query_opt("tags", &Some(vec!["a", "b"]))
                .query_each("ids", &[10, 20]);
            assert_eq!(
                php.query_pairs(),
                &[
                    ("tags[0]".into(), "a".into()),
                    ("tags[1]".into(), "b".into()),
                    ("ids[0]".into(), "10".into()),
                    ("ids[1]".into(), "20".into()),
                ]
            );

            let indexed_only = Request::<IndexedOnlyLike>::new("GET", "/items".into())
                .query_each("ids", &["x", "y"]);
            assert_eq!(
                indexed_only.query_pairs(),
                &[("ids[0]".into(), "x".into()), ("ids[1]".into(), "y".into())]
            );

            let nested_indexed = Request::<Demo>::new("GET", "/items".into()).query_object(
                "filter",
                &json!({
                    "active": true,
                    "limit": 5,
                    "ignored": null,
                    "tags": ["a", "b"]
                }),
            );
            assert!(
                nested_indexed
                    .query_pairs()
                    .contains(&("filter[active]".into(), "true".into()))
            );
            assert!(
                nested_indexed
                    .query_pairs()
                    .contains(&("filter[limit]".into(), "5".into()))
            );
            assert!(
                nested_indexed
                    .query_pairs()
                    .contains(&("filter[tags][0]".into(), "a".into()))
            );
            assert!(
                nested_indexed
                    .query_pairs()
                    .contains(&("filter[tags][1]".into(), "b".into()))
            );
            assert!(
                !nested_indexed
                    .query_pairs()
                    .iter()
                    .any(|(k, _)| k.contains("ignored"))
            );

            let magento_deep = Request::<MagentoLike>::new("GET", "/orders".into())
                .query_object(
                    "searchCriteria",
                    &json!({"filterGroups": [{"filters": [{"field": "sku"}]}]}),
                )
                .query_object("emptyArr", &json!({"filterGroups": []}))
                .query_object("allNull", &json!({"pageSize": null}))
                .query_object_opt("absent", &Option::<Value>::None);
            assert!(magento_deep.query_pairs().contains(&(
                "searchCriteria[filterGroups][0][filters][0][field]".into(),
                "sku".into()
            )));
            assert!(
                magento_deep
                    .query_pairs()
                    .contains(&("emptyArr".into(), String::new()))
            );
            assert!(
                magento_deep
                    .query_pairs()
                    .contains(&("allNull".into(), String::new()))
            );
            assert!(
                !magento_deep
                    .query_pairs()
                    .iter()
                    .any(|(k, _)| k.starts_with("absent"))
            );

            let json_req = Request::<Demo>::new("POST", "/items".into())
                .json_body(Body::new().field("name", &"widget"), "DEMO")
                .unwrap();
            assert!(json_req.body_json().is_some());
            assert_eq!(json_req.body_form(), None);
        }

        #[test]
        fn default_decode_success_handles_uppercase_json_wrong_shape_and_whitespace() {
            #[derive(Deserialize, Debug)]
            struct Strict {
                #[allow(dead_code)]
                count: u32,
            }

            let upper_bad =
                testing::response(200, "{broken", &[("Content-Type", "APPLICATION/JSON")]);
            let err = Demo::decode::<Value>(&upper_bad, "GET", "/x", "DEMO", true).unwrap_err();
            assert_eq!(err.code, "DEMO_INVALID_RESPONSE");

            let wrong_shape = testing::response(
                200,
                r#"{"count":"nope"}"#,
                &[("content-type", "application/json")],
            );
            let read_err =
                Demo::decode::<Strict>(&wrong_shape, "GET", "/x", "DEMO", true).unwrap_err();
            assert_eq!(read_err.code, "DEMO_INVALID_RESPONSE");
            let write_err =
                Demo::decode::<Strict>(&wrong_shape, "POST", "/x", "DEMO", false).unwrap_err();
            assert_eq!(write_err.code, "DEMO_OUTCOME_UNKNOWN");
            assert!(write_err.message.contains(Demo::outcome_unknown_hint()));

            let ws = testing::response(200, "   ", &[]);
            assert_eq!(
                Demo::decode::<Value>(&ws, "GET", "/x", "DEMO", true).unwrap(),
                Value::Null
            );

            let empty_list = testing::response(200, "[]", &[("content-type", "application/json")]);
            assert!(
                Demo::decode::<Vec<Strict>>(&empty_list, "GET", "/x", "DEMO", true)
                    .unwrap()
                    .is_empty()
            );
        }

        #[test]
        fn outcome_unknown_includes_protocol_hint_and_send_respects_can_resend() {
            let err_500 = Demo::decode::<Value>(
                &testing::response(500, "boom", &[]),
                "POST",
                "/orders",
                "DEMO",
                false,
            )
            .unwrap_err();
            assert!(err_500.message.contains(Demo::outcome_unknown_hint()));

            let err_net =
                network_error::<PatchResendable>("POST", "/orders", "DEMO", "timed out", false);
            assert!(err_net.message.contains("Check the portal before retrying"));

            // Poll Request::send outside a host so runtara_http fails with a transport error,
            // exercising Protocol::can_resend end to end.
            fn poll_once<F: std::future::Future>(fut: F) -> F::Output {
                let waker = std::task::Waker::noop();
                let mut cx = std::task::Context::from_waker(waker);
                let mut pinned = std::pin::pin!(fut);
                match pinned.as_mut().poll(&mut cx) {
                    std::task::Poll::Ready(out) => out,
                    std::task::Poll::Pending => panic!("expected immediate error outside host"),
                }
            }
            let conn = RawConnection {
                connection_id: "c1".into(),
                connection_subtype: None,
                integration_id: "demo".into(),
                parameters: json!({}),
                metadata: None,
                rate_limit_config: None,
            };
            let patch_err = poll_once(
                Request::<PatchResendable>::new("PATCH", "/items/1".into())
                    .send::<Value>(&conn, "DEMO"),
            )
            .unwrap_err();
            assert_eq!(patch_err.code, "DEMO_NETWORK_ERROR");
            assert_eq!(patch_err.category, "transient");

            let post_err = poll_once(
                Request::<PatchResendable>::new("POST", "/items".into())
                    .send::<Value>(&conn, "DEMO"),
            )
            .unwrap_err();
            assert_eq!(post_err.code, "DEMO_OUTCOME_UNKNOWN");
            assert_eq!(post_err.category, "permanent");
            assert!(
                post_err
                    .message
                    .contains("Check the portal before retrying")
            );
        }

        struct RichProtocol;
        impl Protocol for RichProtocol {
            const EMPTY_2XX: Empty2xx = Empty2xx::NullOrObjectOrArray;
            const RESPONSE_TOO_LARGE_HINT: Option<&'static str> = Some("Reduce `limit`");

            fn outcome_unknown_hint() -> &'static str {
                "Check the store before retrying"
            }

            fn write_record_id(body: &[u8]) -> Option<(&'static str, String)> {
                let parsed: Value = serde_json::from_slice(body).ok()?;
                Some(("object_id", parsed.get("object_id")?.as_str()?.to_string()))
            }
        }

        struct ArrayOnlyEmpty;
        impl Protocol for ArrayOnlyEmpty {
            const EMPTY_2XX: Empty2xx = Empty2xx::NullOrArray;
            fn outcome_unknown_hint() -> &'static str {
                "Check before retrying"
            }
        }

        #[test]
        fn empty_2xx_and_write_record_id_and_double_period_trim() {
            #[derive(Deserialize, Debug, PartialEq)]
            struct EmptyObj {
                #[serde(default)]
                id: Option<u32>,
                #[serde(flatten)]
                extra: serde_json::Map<String, Value>,
            }
            #[derive(Deserialize, Debug)]
            struct Strict {
                #[allow(dead_code)]
                count: u32,
            }

            let empty = testing::response(204, "", &[]);
            assert_eq!(
                RichProtocol::decode::<EmptyObj>(&empty, "GET", "/x", "RICH", true).unwrap(),
                EmptyObj {
                    id: None,
                    extra: serde_json::Map::new()
                }
            );
            assert!(
                RichProtocol::decode::<Vec<EmptyObj>>(&empty, "GET", "/x", "RICH", true)
                    .unwrap()
                    .is_empty()
            );
            assert!(
                ArrayOnlyEmpty::decode::<Vec<EmptyObj>>(&empty, "GET", "/x", "ARR", true)
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                ArrayOnlyEmpty::decode::<EmptyObj>(&empty, "GET", "/x", "ARR", true)
                    .unwrap_err()
                    .code,
                "ARR_INVALID_RESPONSE"
            );

            let bad_write = testing::response(
                201,
                r#"{"object_id":"obj_9","count":"wrong"}"#,
                &[("content-type", "application/json")],
            );
            let err = RichProtocol::decode::<Strict>(&bad_write, "POST", "/x", "RICH", false)
                .unwrap_err();
            assert_eq!(err.code, "RICH_OUTCOME_UNKNOWN");
            assert_eq!(err.attributes.get("object_id"), Some(&json!("obj_9")));

            let trimmed = outcome_unknown::<RichProtocol>("RICH", "timed out.".into());
            assert!(
                trimmed.message.contains("timed out. Check the store"),
                "{}",
                trimmed.message
            );
            assert!(!trimmed.message.contains(".."), "{}", trimmed.message);

            let empty_err = Demo::decode::<Value>(
                &testing::response(401, "   ", &[]),
                "GET",
                "/x",
                "DEMO",
                true,
            )
            .unwrap_err();
            assert_eq!(empty_err.message, "DEMO HTTP 401 at /x");
        }

        #[test]
        fn http_too_large_and_proxy_error_decoding() {
            let read_large = network_error::<RichProtocol>(
                "GET",
                "/items",
                "RICH",
                "HTTP_TOO_LARGE: 12MB",
                true,
            );
            assert_eq!(read_large.code, "RICH_RESPONSE_TOO_LARGE");
            assert_eq!(read_large.category, "permanent");
            assert!(read_large.message.contains("Reduce `limit`"));

            let write_large = network_error::<RichProtocol>(
                "POST",
                "/items",
                "RICH",
                "HTTP_TOO_LARGE: 12MB",
                false,
            );
            assert_eq!(write_large.code, "RICH_OUTCOME_UNKNOWN");

            const HINTS: ProxyErrorHints = ProxyErrorHints {
                ignore_if_keys: &["errors"],
                auth_permanent: "Check API credentials",
                auth_transient: "Token server unavailable",
            };

            let upstream_with_errors = testing::response(
                400,
                r#"{"code":"CONNECTION_NOT_FOUND","error":"upstream","errors":[{"detail":"x"}]}"#,
                &[],
            );
            assert!(
                decode_proxy_error::<RichProtocol>(
                    &upstream_with_errors,
                    "/x",
                    "RICH",
                    true,
                    &HINTS
                )
                .is_none()
            );

            let perm_auth = testing::response(
                502,
                r#"{"code":"CREDENTIAL_RESOLUTION_FAILED","error":"bad key","permanent":true}"#,
                &[],
            );
            let e =
                decode_proxy_error::<RichProtocol>(&perm_auth, "/x", "RICH", true, &HINTS).unwrap();
            assert_eq!(e.code, "RICH_UNAUTHORIZED");
            assert_eq!(e.category, "permanent");
            assert!(e.message.contains("Check API credentials"));

            let trans_auth = testing::response(
                502,
                r#"{"code":"CREDENTIAL_RESOLUTION_FAILED","error":"timeout","permanent":false}"#,
                &[],
            );
            let e = decode_proxy_error::<RichProtocol>(&trans_auth, "/x", "RICH", true, &HINTS)
                .unwrap();
            assert_eq!(e.code, "RICH_AUTH_UNAVAILABLE");
            assert_eq!(e.category, "transient");
            assert!(e.message.contains("Token server unavailable"));

            let missing = testing::response(
                404,
                r#"{"code":"CONNECTION_NOT_FOUND","error":"missing"}"#,
                &[],
            );
            assert_eq!(
                decode_proxy_error::<RichProtocol>(&missing, "/x", "RICH", true, &HINTS)
                    .unwrap()
                    .code,
                "RICH_MISSING_CONNECTION"
            );

            let too_large = testing::response(
                502,
                r#"{"code":"RESPONSE_TOO_LARGE","error":"body exceeds limit"}"#,
                &[],
            );
            assert_eq!(
                decode_proxy_error::<RichProtocol>(&too_large, "/x", "RICH", true, &HINTS)
                    .unwrap()
                    .code,
                "RICH_RESPONSE_TOO_LARGE"
            );
            assert_eq!(
                decode_proxy_error::<RichProtocol>(&too_large, "/x", "RICH", false, &HINTS)
                    .unwrap()
                    .code,
                "RICH_OUTCOME_UNKNOWN"
            );

            for (status, seal_code, msg, expected_category) in [
                (
                    502,
                    "SEAL_UPSTREAM_CONNECT",
                    "Could not connect to upstream service",
                    "transient",
                ),
                (
                    502,
                    "SEAL_UPSTREAM_TLS",
                    "TLS handshake with upstream service failed",
                    "transient",
                ),
                (
                    504,
                    "SEAL_UPSTREAM_TIMEOUT",
                    "Upstream service timed out",
                    "transient",
                ),
                (
                    502,
                    "SEAL_UPSTREAM_RESET",
                    "Upstream service closed the connection unexpectedly",
                    "transient",
                ),
                (
                    429,
                    "SEAL_LIMIT_EXCEEDED",
                    "Connection request rate limit exceeded",
                    "transient",
                ),
                (
                    502,
                    "SEAL_KEYS_UNAVAILABLE",
                    "Could not open the connection's sealed credentials",
                    "transient",
                ),
                (
                    502,
                    "SEAL_TRANSPORT",
                    "Credential proxy failed to send the request",
                    "transient",
                ),
                (
                    403,
                    "SEAL_POLICY_DENIED",
                    "Request destination is not permitted by the connection's credential policy",
                    "permanent",
                ),
                (
                    403,
                    "SEAL_DESTINATION_REFUSED",
                    "Request destination is not permitted by the connection's credential policy",
                    "permanent",
                ),
                (
                    403,
                    "SEAL_CALLER_DENIED",
                    "Caller is not authorized to use the connection's credentials",
                    "permanent",
                ),
                (
                    502,
                    "SEAL_OPEN_FAILED",
                    "Could not open the connection's sealed credentials",
                    "permanent",
                ),
                (
                    400,
                    "SEAL_BAD_REQUEST",
                    "Outbound request was rejected before sending",
                    "permanent",
                ),
                (
                    413,
                    "SEAL_BODY_TOO_LARGE",
                    "Request body exceeds maximum allowed size",
                    "permanent",
                ),
                (
                    502,
                    "SEAL_RESPONSE_TOO_LARGE",
                    "Upstream response exceeds byte limit",
                    "permanent",
                ),
                (
                    502,
                    "SEAL_RESPONSE_UNPARSEABLE",
                    "Upstream returned an unparseable HTTP response",
                    "permanent",
                ),
            ] {
                let body = json!({
                    "code": seal_code,
                    "error": msg,
                    "connection_id": "conn-1",
                })
                .to_string();
                let resp = testing::response(status, &body, &[]);
                let e = decode_proxy_error::<RichProtocol>(&resp, "/orders", "RICH", true, &HINTS)
                    .unwrap_or_else(|| panic!("expected proxy error for {seal_code}"));
                assert_eq!(e.code, format!("RICH_{seal_code}"));
                assert_eq!(e.category, expected_category, "code={seal_code}");
                assert_eq!(e.message, format!("RICH HTTP {status} at /orders: {msg}"));
                assert!(!e.message.contains('{'), "raw JSON leaked: {}", e.message);
            }

            let two_xx_with_seal_keys = testing::response(
                200,
                r#"{"code":"SEAL_UPSTREAM_CONNECT","error":"echo"}"#,
                &[],
            );
            assert!(
                decode_proxy_error::<RichProtocol>(
                    &two_xx_with_seal_keys,
                    "/x",
                    "RICH",
                    true,
                    &HINTS
                )
                .is_none()
            );

            let upstream_seal_shape_with_errors = testing::response(
                502,
                r#"{"code":"SEAL_UPSTREAM_CONNECT","error":"vendor","errors":[{"detail":"x"}]}"#,
                &[],
            );
            assert!(
                decode_proxy_error::<RichProtocol>(
                    &upstream_seal_shape_with_errors,
                    "/x",
                    "RICH",
                    true,
                    &HINTS
                )
                .is_none()
            );
        }
    }
}

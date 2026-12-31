// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! BigCommerce HTTP request builder and response decoding.

use std::collections::HashMap;

pub use runtara_agent_kit::{
    AgentError, Body, Empty2xx, ParamValue, Protocol, RawConnection, encode_path, header, is_json,
    nullable, require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub struct BigCommerce;
pub type Request = runtara_agent_kit::Request<BigCommerce>;

/// A GET, or a refund quote: BigCommerce only calculates it, though it is a
/// POST, so sending it again changes nothing.
fn is_read(method: &str, path: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
        || (method.eq_ignore_ascii_case("POST")
            && path
                .split('?')
                .next()
                .unwrap_or(path)
                .trim_end_matches('/')
                .ends_with("/payment_actions/refund_quotes"))
}

impl Protocol for BigCommerce {
    const EMPTY_2XX: Empty2xx = Empty2xx::NullOrArray;

    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (an order created, a refund issued); check before sending it again"
    }

    fn can_resend(
        method: &str,
        path: &str,
        _headers: &[(String, String)],
        _graphql: Option<runtara_agent_kit::Graphql>,
    ) -> bool {
        is_read(method, path)
    }

    fn retry_after_ms(headers: &HashMap<String, String>) -> Option<u64> {
        header(headers, "retry-after-ms")
            .and_then(|value| value.parse::<u64>().ok())
            .or_else(|| {
                header(headers, "x-rate-limit-time-reset-ms")
                    .and_then(|value| value.parse::<u64>().ok())
            })
            .or_else(|| runtara_agent_kit::default_retry_after_ms(headers))
    }

    fn write_record_id(body: &[u8]) -> Option<(&'static str, String)> {
        let parsed: Value = serde_json::from_slice(body).ok()?;
        let id = parsed.get("id").or_else(|| parsed.get("data")?.get("id"))?;
        match id {
            Value::String(id) => Some(("id", id.clone())),
            Value::Number(id) => Some(("id", id.to_string())),
            _ => None,
        }
    }
}

pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    runtara_agent_kit::network_error::<BigCommerce>(
        method,
        path,
        prefix,
        cause,
        is_read(method, path),
    )
}

pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    BigCommerce::decode(response, method, path, prefix, is_read(method, path))
}

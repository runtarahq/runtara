// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request builder and error envelope generated capabilities call.
//!
//! Requests go through `runtara-http` with the step's connection id, so the
//! host resolves credentials and the destination; the component never sees a
//! secret. The error envelope and `RawConnection` mirror the shims hand-written
//! agents (e.g. `runtara-agent-stripe`) carry. Meant to move into a crate shared
//! by every generated agent.
//!
//! A request that is not a read is never reported as worth retrying when its
//! outcome is unknown: BigCommerce documents no idempotency key, and sending a
//! new order, a refund, a shipment or a relative stock adjustment again after a
//! timeout or a 5xx makes a second one. A write whose answer cannot be read
//! counts as unknown too, because it may have been carried out. See
//! [`outcome_unknown`].
//!
//! Two BigCommerce habits the spec does not state: a V2 list with nothing in
//! it answers 204 with no body, which [`decode`] reads as an empty list; and a
//! 429 names its wait in `X-Rate-Limit-Time-Reset-Ms`, not `Retry-After`.

pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, ParamValue, Protocol, RawConnection, encode_path, header,
    is_json, nullable, require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashMap;

pub struct BigCommerce;
pub type Request = runtara_agent_kit::Request<BigCommerce>;

impl Protocol for BigCommerce {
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
        retry_after_ms(headers)
    }

    fn decode<T: DeserializeOwned>(
        response: &runtara_http::HttpResponse,
        method: &str,
        path: &str,
        prefix: &str,
        _resendable: bool,
    ) -> Result<T, AgentError> {
        decode(response, method, path, prefix)
    }
}

/// A request that got no response (a network error or the timeout). Only a
/// read is worth retrying; anything else may have been carried out.
pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    let message = format!("{prefix} {method} {path} failed: {cause}");
    if is_read(method, path) {
        AgentError::transient(format!("{prefix}_NETWORK_ERROR"), message)
    } else {
        outcome_unknown(prefix, message)
    }
}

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

/// A request that is not a read and got no answer, or a 5xx: BigCommerce may
/// or may not have carried it out. Permanent, so the step is not sent again;
/// the workflow decides (look the order or refund up) before retrying.
pub fn outcome_unknown(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!(
            "{message}. It may have been carried out (an order created, a refund issued); \
             check before sending it again"
        ),
    )
}

/// Turns a response into the capability's output.
///
/// - A non-2xx status is an error: 429 is transient (BigCommerce refused the
///   request), a 5xx is transient for a read and [`outcome_unknown`] otherwise,
///   and the rest are permanent.
/// - An empty 2xx body decodes as JSON `null`, so an operation without a
///   response body returns `Value::Null`; where the output is a list, it
///   decodes as an empty list, as a V2 list with no matches answers 204.
/// - A 2xx body that is not JSON (text, binary) decodes as a JSON string of its
///   text, which suits operations whose output is `Value`.
pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    let status = response.status;
    if !(200..300).contains(&status) {
        let body: String = String::from_utf8_lossy(&response.body)
            .chars()
            .take(ERROR_BODY_LIMIT)
            .collect();
        let message = format!("{prefix} HTTP {status} at {path}: {body}");
        let err = match status {
            429 => AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
                .with_retry_after_ms(retry_after_ms(&response.headers)),
            500..=599 if is_read(method, path) => {
                AgentError::transient(format!("{prefix}_UPSTREAM_ERROR"), message)
            }
            500..=599 => outcome_unknown(prefix, message),
            401 | 403 => AgentError::permanent(format!("{prefix}_UNAUTHORIZED"), message),
            _ => AgentError::permanent(format!("{prefix}_REQUEST_FAILED"), message),
        };
        return Err(err
            .with_attr("status_code", status.to_string())
            .with_attr("path", path));
    }

    let invalid = |e: serde_json::Error| {
        let message = format!("{prefix} {method} {path}: {e}");
        if is_read(method, path) {
            return AgentError::permanent(format!("{prefix}_INVALID_RESPONSE"), message);
        }
        // BigCommerce accepted the write; the record's id is what lets a
        // workflow find it: `id` in a V2 answer, `data.id` in a V3 one.
        let id = serde_json::from_slice::<Value>(&response.body)
            .ok()
            .and_then(|body| record_id(&body));
        match id {
            Some(id) => outcome_unknown(prefix, message).with_attr("id", id),
            None => outcome_unknown(prefix, message),
        }
    };
    let text = String::from_utf8_lossy(&response.body);
    if text.trim().is_empty() {
        return serde_json::from_value(Value::Null)
            .or_else(|_| serde_json::from_value(Value::Array(Vec::new())))
            .map_err(invalid);
    }
    match serde_json::from_slice(&response.body) {
        Ok(value) => Ok(value),
        Err(e) if !is_json(&response.headers) => {
            serde_json::from_value(Value::String(text.into_owned())).map_err(|_| invalid(e))
        }
        Err(e) => Err(invalid(e)),
    }
}

/// The id of the record a write answered with, as text.
fn record_id(body: &Value) -> Option<String> {
    let id = body.get("id").or_else(|| body.get("data")?.get("id"))?;
    match id {
        Value::String(id) => Some(id.clone()),
        Value::Number(id) => Some(id.to_string()),
        _ => None,
    }
}

/// The host's `retry-after-ms` (set by its rate limiter) when present, then
/// BigCommerce's `X-Rate-Limit-Time-Reset-Ms` (the time until the store's
/// quota refills), otherwise `Retry-After` in whole seconds; HTTP-date values
/// are left to the host's default backoff.
fn retry_after_ms(headers: &HashMap<String, String>) -> Option<u64> {
    header(headers, "retry-after-ms")
        .and_then(|value| value.parse::<u64>().ok())
        .or_else(|| {
            header(headers, "x-rate-limit-time-reset-ms")
                .and_then(|value| value.parse::<u64>().ok())
        })
        .or_else(|| {
            header(headers, "retry-after")
                .and_then(|value| value.parse::<u64>().ok())
                .map(|seconds| seconds.saturating_mul(1000))
        })
}

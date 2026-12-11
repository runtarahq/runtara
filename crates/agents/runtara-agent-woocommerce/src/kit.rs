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
//! outcome is unknown: WooCommerce has no idempotency key, and sending an
//! order, a refund or a note again after a timeout or a 5xx makes a second
//! one. An update (PUT) is no safer: line items, coupons or meta data it
//! carries without an id are added again. Only a GET is sent again, and a
//! request refused with a 429, which the store never carried out. A write
//! whose answer cannot be read counts as unknown too, because it may have been
//! carried out. So does a refund answered with a 500: WooCommerce answers one
//! the payment gateway cannot make at all with the same code as one whose
//! gateway call failed, maybe after the money was returned. See
//! [`outcome_unknown`].
//!
//! WordPress habits the schema does not state: an error answers
//! `{"code": "woocommerce_rest_…", "message": "…", "data": {"status": 404}}`,
//! with each refused argument's reason under `data.params`, which
//! [`woocommerce_error_message`] puts together; and PHP reads a list in a
//! query string only as indexed keys (`include[0]=1&include[1]=2`), which
//! [`Request::query`] writes.

pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, ParamValue, Protocol, RawConnection,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub struct WooCommerce;
pub type Request = runtara_agent_kit::Request<WooCommerce>;

impl Protocol for WooCommerce {
    const EXPLODE_QUERY_LISTS: bool = true;
    const INDEXED_QUERY_LISTS: bool = true;
    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (an order created, a refund issued, a product changed); check before sending it again"
    }

    fn can_resend(
        method: &str,
        _path: &str,
        _headers: &[(String, String)],
        _graphql: Option<runtara_agent_kit::Graphql>,
    ) -> bool {
        is_read(method)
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
    if is_read(method) {
        AgentError::transient(format!("{prefix}_NETWORK_ERROR"), message)
    } else {
        outcome_unknown(prefix, message)
    }
}

/// Every operation of this agent that changes nothing is a GET.
fn is_read(method: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
}

/// A request that is not a read and got no answer, or a 5xx: WooCommerce may
/// or may not have carried it out. Permanent, so the step is not sent again;
/// the workflow decides (look the order or the product up) before retrying.
pub fn outcome_unknown(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!(
            "{message}. It may have been carried out (an order or a product created, \
             a refund issued); check before sending it again"
        ),
    )
}

/// What a WordPress REST error says: its `message` and `code`, followed by
/// the reason given for each argument it refused (`data.params`), as in
/// `Invalid parameter(s): per_page (rest_invalid_param): per_page must be
/// between 1 (inclusive) and 100 (inclusive)`. `None` for a body that is no
/// such error (an HTML page from a proxy, say).
pub fn woocommerce_error_message(body: &[u8]) -> Option<String> {
    let body: Value = serde_json::from_slice(body).ok()?;
    let message = body.get("message")?.as_str()?;
    let mut text = match body.get("code").and_then(Value::as_str) {
        Some(code) => format!("{message} ({code})"),
        None => message.to_string(),
    };
    if let Some(Value::Object(params)) = body.pointer("/data/params") {
        for reason in params.values().filter_map(Value::as_str) {
            text.push_str(": ");
            text.push_str(reason);
        }
    }
    Some(text)
}

/// Turns a response into the capability's output.
///
/// - A non-2xx status is an error, its message WordPress's
///   ([`woocommerce_error_message`]) when the body is one: 404 is
///   `<PREFIX>_NOT_FOUND` (no order, product or customer with that id, or no
///   such route), 429 is transient (something in front of the store refused
///   the request), a 5xx is transient for a read and [`outcome_unknown`]
///   otherwise, and the rest are permanent.
/// - An empty 2xx body decodes as JSON `null`, so an operation without a
///   response body returns `Value::Null`.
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
        let body: String = woocommerce_error_message(&response.body)
            .unwrap_or_else(|| String::from_utf8_lossy(&response.body).into_owned())
            .chars()
            .take(ERROR_BODY_LIMIT)
            .collect();
        let message = format!("{prefix} HTTP {status} at {path}: {body}");
        let err = match status {
            429 => AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
                .with_retry_after_ms(retry_after_ms(&response.headers)),
            500..=599 if is_read(method) => {
                AgentError::transient(format!("{prefix}_UPSTREAM_ERROR"), message)
            }
            500..=599 => outcome_unknown(prefix, message),
            401 | 403 => AgentError::permanent(
                format!("{prefix}_UNAUTHORIZED"),
                format!(
                    "{message}. Check the connection's consumer key and secret, that the key's \
                     permissions allow this (Read/Write for a change; WooCommerce > Settings > \
                     Advanced > REST API), and that the store URL is HTTPS: WooCommerce ignores \
                     a key sent over plain HTTP"
                ),
            ),
            404 if response_code(&response.body).as_deref() == Some("rest_no_route") => {
                AgentError::permanent(
                    format!("{prefix}_NOT_FOUND"),
                    format!(
                        "{message}. The store has no such API route: check that WooCommerce is \
                         active and that WordPress > Settings > Permalinks is anything but Plain"
                    ),
                )
            }
            404 => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message),
            _ => AgentError::permanent(format!("{prefix}_REQUEST_FAILED"), message),
        };
        return Err(err
            .with_attr("status_code", status.to_string())
            .with_attr("path", path));
    }

    let invalid = |e: serde_json::Error| {
        let message = format!("{prefix} {method} {path}: {e}");
        if is_read(method) {
            return AgentError::permanent(format!("{prefix}_INVALID_RESPONSE"), message);
        }
        // WooCommerce accepted the write; the record's id is what lets a
        // workflow find it.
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

/// The `id` of the record a write answered with, as text.
fn record_id(body: &Value) -> Option<String> {
    match body.get("id")? {
        Value::String(id) => Some(id.clone()),
        Value::Number(id) => Some(id.to_string()),
        _ => None,
    }
}

/// The `code` of a WordPress REST error body.
fn response_code(body: &[u8]) -> Option<String> {
    let body: Value = serde_json::from_slice(body).ok()?;
    Some(body.get("code")?.as_str()?.to_string())
}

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
//! outcome is unknown: Magento has no idempotency key, and sending an invoice,
//! a shipment, a refund or a comment again after a timeout or a 5xx makes a
//! second one. An update (PUT) is no safer: it adds the images, custom options
//! or addresses it carries without an id again, and after a SKU rename it no
//! longer finds the product. Only a GET is sent again. A write whose answer
//! cannot be read counts as unknown too, because it may have been carried
//! out. See [`outcome_unknown`].
//!
//! Magento habits the schema does not state: an error answers
//! `{"message": "… %1 …", "parameters": […]}` (or named `%fieldName`
//! placeholders with an object), which [`magento_error_message`] fills in,
//! leaving out the `trace` a store in developer mode adds; a search refuses a
//! request without `searchCriteria`, which [`Request::query_object`] sends
//! empty for an empty object; and a new invoice, shipment or credit memo is
//! answered with its id as a string (`"6"`), which [`decode`] reads as the
//! number the schema says it is.

pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, ParamValue, Protocol, QueryObjectStyle, RawConnection,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub struct Magento;
pub type Request = runtara_agent_kit::Request<Magento>;

impl Protocol for Magento {
    const QUERY_OBJECT_STYLE: QueryObjectStyle = QueryObjectStyle::IndexedOrEmpty;
    const EXPLODE_QUERY_LISTS: bool = true;
    const INDEXED_QUERY_LISTS: bool = true;

    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (an invoice, a shipment, a refund, a product changed); check before sending it again"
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

/// A request that is not a read and got no answer, or a 5xx: Magento may or
/// may not have carried it out. Permanent, so the step is not sent again; the
/// workflow decides (look the order or the product up) before retrying.
pub fn outcome_unknown(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!(
            "{message}. It may have been carried out (an invoice or a shipment created, \
             a refund issued); check before sending it again"
        ),
    )
}

/// What a Magento error says, with its placeholders filled in: `%1`, `%2`, …
/// from a list of `parameters`, `%name` from an object of them. The errors
/// some answers list under `errors` follow it. The `trace` a store in
/// developer mode adds is left out. `None` for a body that is no such error
/// (an HTML page from a proxy, say).
pub fn magento_error_message(body: &[u8]) -> Option<String> {
    fn fill(message: &str, parameters: Option<&Value>) -> String {
        let mut text = message.to_string();
        let named: Vec<(String, String)> = match parameters {
            Some(Value::Array(values)) => values
                .iter()
                .enumerate()
                .map(|(index, value)| (format!("{}", index + 1), plain(value)))
                .collect(),
            Some(Value::Object(fields)) => fields
                .iter()
                .map(|(name, value)| (name.clone(), plain(value)))
                .collect(),
            _ => Vec::new(),
        };
        // Longest first, so `%10` is not read as `%1` followed by `0`.
        let mut named = named;
        named.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
        for (name, value) in named {
            text = text.replace(&format!("%{name}"), &value);
        }
        text
    }
    fn plain(value: &Value) -> String {
        match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        }
    }
    let body: Value = serde_json::from_slice(body).ok()?;
    let message = body.get("message")?.as_str()?;
    let mut text = fill(message, body.get("parameters"));
    for error in body
        .get("errors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(message) = error.get("message").and_then(Value::as_str) {
            text.push_str("; ");
            text.push_str(&fill(message, error.get("parameters")));
        }
    }
    Some(text)
}

/// Turns a response into the capability's output.
///
/// - A non-2xx status is an error, its message Magento's
///   ([`magento_error_message`]) when the body is one: 404 is
///   `<PREFIX>_NOT_FOUND` (no order, product or customer with that id or
///   SKU), 429 is transient (something in front of the store refused the
///   request), a 5xx is transient for a read and
///   [`outcome_unknown`] otherwise, and the rest are permanent.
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
        let body: String = magento_error_message(&response.body)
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
                    "{message}. The integration may lack access to this resource \
                     (System > Extensions > Integrations > API), or the store may not take \
                     integration access tokens as Bearer tokens (Stores > Configuration > \
                     Services > OAuth > Consumer Settings)"
                ),
            ),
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
        // Magento accepted the write; the record's id is what lets a workflow
        // find it: the saved record's `id`, or the bare id an invoice, a
        // shipment or a refund answers with.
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
        // Magento answers a new invoice's, shipment's or credit memo's id as a
        // string (`"6"`), where its schema says integer.
        Err(e) if quoted_number(&response.body).is_some() => {
            serde_json::from_value(quoted_number(&response.body).unwrap_or_default())
                .map_err(|_| invalid(e))
        }
        Err(e) if !is_json(&response.headers) => {
            serde_json::from_value(Value::String(text.into_owned())).map_err(|_| invalid(e))
        }
        Err(e) => Err(invalid(e)),
    }
}

/// The number a body that is one JSON string holds, as `"6"` holds 6.
fn quoted_number(body: &[u8]) -> Option<Value> {
    match serde_json::from_slice::<Value>(body).ok()? {
        Value::String(text) => match serde_json::from_str::<Value>(text.trim()).ok()? {
            number @ Value::Number(_) => Some(number),
            _ => None,
        },
        _ => None,
    }
}

/// The id of the record a write answered with, as text: the bare id of a new
/// invoice, shipment or refund (a number, or a string holding one), or a saved
/// record's `id`.
fn record_id(body: &Value) -> Option<String> {
    let id = match body {
        Value::Number(_) | Value::String(_) => body,
        _ => body.get("id")?,
    };
    match id {
        Value::String(id) => Some(id.clone()),
        Value::Number(id) => Some(id.to_string()),
        _ => None,
    }
}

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
//! Only a request eBay may receive twice is reported as worth retrying when its
//! outcome is unknown: a GET, or a PUT, which replaces an inventory item or an
//! offer with what it sends. A POST (an offer, a shipment, a refund, a
//! publish) or a DELETE sent again after a timeout or a 5xx may be carried out
//! twice, or answer an error for what the first one did. A write whose answer
//! cannot be read counts as unknown too, because eBay may have carried it out.
//! See [`outcome_unknown`].

pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, ParamValue, Protocol, RawConnection, check_path,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub struct Ebay;
pub type Request = runtara_agent_kit::Request<Ebay>;

impl Protocol for Ebay {
    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (an offer published, a refund issued, a shipment recorded); check before sending it again"
    }

    fn check_path(method: &str, path: &str, prefix: &str) -> Result<(), AgentError> {
        check_path(method, path, prefix)
    }

    fn can_resend(
        method: &str,
        _path: &str,
        _headers: &[(String, String)],
        _graphql: Option<runtara_agent_kit::Graphql>,
    ) -> bool {
        can_resend(method)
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

/// A request that got no response (a network error or the timeout). Only one
/// eBay may receive twice is worth retrying; anything else may have been
/// carried out.
pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    let message = format!("{prefix} {method} {path} failed: {cause}");
    if can_resend(method) {
        AgentError::transient(format!("{prefix}_NETWORK_ERROR"), message)
    } else {
        outcome_unknown(prefix, message)
    }
}

/// A GET, or a PUT: eBay's PUTs replace an inventory item or an offer with
/// the request's content, so the second of two leaves what the first did.
fn can_resend(method: &str) -> bool {
    method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("PUT")
}

/// A request that is not safe to send again and got no answer, or a 5xx: eBay
/// may or may not have carried it out. Permanent, so the step is not sent
/// again; the workflow decides (look the offer, shipment or refund up) before
/// retrying.
pub fn outcome_unknown(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!(
            "{message}. It may have been carried out (an offer, a listing, a shipment or a \
             refund created, changed or deleted); check before sending it again"
        ),
    )
}

/// Turns a response into the capability's output.
///
/// - A non-2xx status is an error: 429 is transient (eBay refused the
///   request), a 5xx is transient for a request [`can_resend`] and
///   [`outcome_unknown`] otherwise, and the rest are permanent. eBay's error
///   envelope (`errors`, each with an `errorId` and a `message`) gives the
///   message, and its errors are kept in `errors`; see [`ebay_errors`].
/// - An empty 2xx body decodes as JSON `null`, so an operation without a
///   response body returns `Value::Null`, or as an empty output when the
///   output is a type. A 201 without a body, which names what it created only
///   in its `Location` (a shipping fulfillment), decodes as
///   `{"location": …, "id": …}` when the output takes it.
/// - A 2xx body that is not JSON (text, binary) decodes as a JSON string of its
///   text, which suits operations whose output is `Value`.
/// - A 2xx answer to a bulk write that marks entries as refused is an error:
///   see [`refused_entries`].
pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    let status = response.status;
    if !(200..300).contains(&status) {
        let errors = ebay_errors(&response.body);
        let reason = match errors.as_ref().and_then(|errors| errors.first()) {
            Some(first) => describe(first),
            None => String::from_utf8_lossy(&response.body)
                .chars()
                .take(ERROR_BODY_LIMIT)
                .collect(),
        };
        let message = format!("{prefix} HTTP {status} at {path}: {reason}");
        let err = match status {
            429 => AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
                .with_retry_after_ms(retry_after_ms(&response.headers)),
            500..=599 if can_resend(method) => {
                AgentError::transient(format!("{prefix}_UPSTREAM_ERROR"), message)
            }
            500..=599 => outcome_unknown(prefix, message),
            401 | 403 => AgentError::permanent(format!("{prefix}_UNAUTHORIZED"), message),
            404 => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message),
            _ => AgentError::permanent(format!("{prefix}_REQUEST_FAILED"), message),
        };
        let mut err = err
            .with_attr("status_code", status.to_string())
            .with_attr("path", path);
        if let Some(errors) = errors {
            // eBay's own value (a number), as in a refused bulk entry.
            if let Some(id) = errors.first().and_then(|first| first.get("errorId")) {
                err = err.with_attr_value("error_id", id.clone());
            }
            err = err.with_attr_value("errors", Value::Array(errors));
        }
        return Err(err);
    }

    let invalid = |e: serde_json::Error| {
        let message = format!("{prefix} {method} {path}: {e}");
        if method.eq_ignore_ascii_case("GET") {
            return AgentError::permanent(format!("{prefix}_INVALID_RESPONSE"), message);
        }
        outcome_unknown(prefix, message)
    };
    if !method.eq_ignore_ascii_case("GET")
        && let Ok(body) = serde_json::from_slice::<Value>(&response.body)
        && let Some(err) = refused_entries(&body, method, path, prefix)
    {
        return Err(err.with_attr("status_code", status.to_string()));
    }

    let text = String::from_utf8_lossy(&response.body);
    let empty = text.trim().is_empty() || text.trim() == "{}";
    if empty
        && status == 201
        && let Some(location) = header(&response.headers, "location")
    {
        let id = location
            .split(['?', '#'])
            .next()
            .unwrap_or_default()
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default();
        let created = serde_json::json!({ "location": location, "id": id });
        if let Ok(output) = serde_json::from_value(created) {
            return Ok(output);
        }
    }
    if text.trim().is_empty() {
        return serde_json::from_value(Value::Null)
            .or_else(|_| serde_json::from_value(Value::Object(Default::default())))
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

/// The `errors` of eBay's error envelope, each with its `errorId`, `domain`,
/// `category`, `message`, `longMessage` and `parameters`; `None` when the body
/// is not one.
fn ebay_errors(body: &[u8]) -> Option<Vec<Value>> {
    let body: Value = serde_json::from_slice(body).ok()?;
    let errors = body.get("errors")?.as_array()?;
    (!errors.is_empty() && errors.iter().all(Value::is_object)).then(|| errors.clone())
}

/// One eBay error as a message: its ID and its `longMessage` (the `message`
/// when there is none), and the parameters it names. The long one says why:
/// eBay's `message` can be a template it did not fill in ("Invalid ." for
/// "User is not eligible for Business Policy.").
fn describe(error: &Value) -> String {
    let text = |key: &str| {
        error
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let mut reason = match (
        error.get("errorId"),
        text("longMessage").or(text("message")),
    ) {
        (Some(id), Some(message)) => format!("{id} {message}"),
        (Some(id), None) => format!("error {id}"),
        (None, Some(message)) => message.to_string(),
        (None, None) => "eBay gave no reason".to_string(),
    };
    let parameters: Vec<String> = error
        .get("parameters")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|parameter| {
            let name = parameter.get("name").and_then(Value::as_str)?;
            let value = parameter
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or_default();
            Some(format!("{name}={value}"))
        })
        .collect();
    if !parameters.is_empty() {
        reason.push_str(&format!(" ({})", parameters.join(", ")));
    }
    reason
}

/// The entries a bulk write's answer marks as refused, as an error; `None`
/// when it marks none.
///
/// eBay answers a bulk update (`bulkUpdatePriceQuantity`) with 200 or 207 and
/// a `responses` list, each entry with its own `statusCode`, the `sku` and
/// `offerId` it is about, and `errors`. Reported as a success, a refused entry
/// would let a workflow go on as if every price and quantity were set. The
/// error is permanent, as eBay would refuse the same entries again; `saved`
/// names the entries it carried out, and `refused` each refused entry's
/// position, SKU, offer, status, error ID and message. An entry without a
/// status it can read counts as refused: nothing says eBay carried it out.
fn refused_entries(body: &Value, method: &str, path: &str, prefix: &str) -> Option<AgentError> {
    let entries = body.get("responses")?.as_array()?;
    let status_of = |entry: &Value| {
        let status = entry.get("statusCode")?;
        status
            .as_u64()
            .or_else(|| status.as_str()?.trim().parse().ok())
    };
    // Some other answer that happens to have a `responses` list.
    if !entries.iter().any(|entry| status_of(entry).is_some()) {
        return None;
    }
    let mut saved = Vec::new();
    let mut refused = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let status = status_of(entry);
        let mut named = serde_json::Map::new();
        for (key, field) in [("sku", "sku"), ("offerId", "offer_id")] {
            if let Some(value) = entry.get(key).and_then(Value::as_str) {
                named.insert(field.to_string(), Value::String(value.to_string()));
            }
        }
        if status.is_some_and(|status| status < 400) {
            saved.push(Value::Object(named));
            continue;
        }
        let first = entry
            .get("errors")
            .and_then(Value::as_array)
            .and_then(|errors| errors.first());
        named.insert("index".to_string(), index.into());
        named.insert("status_code".to_string(), status.into());
        if let Some(id) = first.and_then(|error| error.get("errorId")) {
            named.insert("error_id".to_string(), id.clone());
        }
        let message = match (first, status) {
            (Some(error), _) => describe(error),
            (None, Some(_)) => "eBay gave no reason".to_string(),
            (None, None) => "eBay gave no status for it".to_string(),
        };
        named.insert("message".to_string(), Value::String(message));
        refused.push(Value::Object(named));
    }
    let first = refused.first()?;
    let mut message = format!(
        "{prefix} {method} {path}: eBay refused {} of {} entries: {}",
        refused.len(),
        entries.len(),
        first["message"]
            .as_str()
            .unwrap_or_default()
            .trim_end_matches('.')
    );
    if refused.len() > 1 {
        message.push_str(&format!(" (and {} more)", refused.len() - 1));
    }
    if !saved.is_empty() {
        message.push_str(&format!(
            ". It carried out the other {}, listed in saved",
            saved.len()
        ));
    }
    Some(
        AgentError::permanent(format!("{prefix}_VALIDATION_FAILED"), message)
            .with_attr("path", path)
            .with_attr_value("refused", Value::Array(refused))
            .with_attr_value("saved", Value::Array(saved)),
    )
}

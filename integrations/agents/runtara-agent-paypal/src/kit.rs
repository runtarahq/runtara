// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request builder and error envelope generated capabilities call.
//!
//! Requests go through `runtara-http` with the step's connection id, so the
//! host resolves credentials and the destination; the component never sees a
//! secret.
//!
//! Only a request PayPal may receive twice is reported as worth retrying when
//! its outcome is unknown: a GET, a PUT (which replaces a tracker with what it
//! sends), or a POST that names a `PayPal-Request-Id`, which PayPal answers the
//! second time with what it did the first (a capture or a refund carried out
//! once). Any other POST or a PATCH sent again after a timeout or a 5xx may be
//! carried out twice: a second capture or refund. A write whose answer cannot
//! be read counts as unknown too, because PayPal may have carried it out.

pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, ParamValue, Protocol, RawConnection, check_path,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use runtara_agent_kit::{
    Empty2xx, default_decode_error, default_decode_success, format_http_message,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

/// PayPal's idempotency key: a POST sent again with the same one is carried
/// out once.
pub const REQUEST_ID_HEADER: &str = "PayPal-Request-Id";
/// How much of the resource PayPal answers a write with.
const PREFER_HEADER: &str = "Prefer";
/// The whole resource, which an order capture always asks for: see
/// [`is_order_capture`].
const WHOLE_ANSWER: &str = "return=representation";

pub struct PayPal;
pub type Request = runtara_agent_kit::Request<PayPal>;

impl Protocol for PayPal {
    const EMPTY_2XX: Empty2xx = Empty2xx::NullOrObject;

    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (an order, a capture, a refund or a tracker created or changed); check before sending it again, or send it with a PayPal-Request-Id so that PayPal carries it out once"
    }

    fn initial_headers(method: &str, path: &str) -> Vec<(String, String)> {
        if is_order_capture(method, path) {
            vec![(PREFER_HEADER.to_string(), WHOLE_ANSWER.to_string())]
        } else {
            Vec::new()
        }
    }

    fn accept_header(method: &str, path: &str, name: &str) -> bool {
        !(name.eq_ignore_ascii_case(PREFER_HEADER) && is_order_capture(method, path))
    }

    fn check_path(method: &str, path: &str, prefix: &str) -> Result<(), AgentError> {
        check_path(method, path, prefix)
    }

    fn can_resend(
        method: &str,
        _path: &str,
        headers: &[(String, String)],
        _graphql: Option<runtara_agent_kit::Graphql>,
    ) -> bool {
        can_resend(method)
            || headers.iter().any(|(name, value)| {
                name.eq_ignore_ascii_case(REQUEST_ID_HEADER) && !value.trim().is_empty()
            })
    }

    fn format_error_body(_status: u16, body: &[u8]) -> String {
        match serde_json::from_slice::<Value>(body)
            .ok()
            .and_then(|v| paypal_error(&v))
        {
            Some(described) => described.message,
            None => String::from_utf8_lossy(body)
                .chars()
                .take(ERROR_BODY_LIMIT)
                .collect(),
        }
    }

    fn decode_error(
        response: &runtara_http::HttpResponse,
        method: &str,
        path: &str,
        prefix: &str,
        resendable: bool,
    ) -> AgentError {
        let status = response.status;
        let body: Option<Value> = serde_json::from_slice(&response.body).ok();
        let described = body.as_ref().and_then(paypal_error);
        let mut err = if status == 404 {
            let reason = match &described {
                Some(described) => described.message.clone(),
                None => String::from_utf8_lossy(&response.body)
                    .chars()
                    .take(ERROR_BODY_LIMIT)
                    .collect(),
            };
            AgentError::permanent(
                format!("{prefix}_NOT_FOUND"),
                format_http_message(prefix, status, path, &reason),
            )
            .with_attr("status_code", status.to_string())
            .with_attr("path", path)
        } else {
            default_decode_error::<Self>(response, method, path, prefix, resendable)
        };
        if let Some(described) = described {
            for (key, value) in [
                ("error_name", described.name),
                ("issue", described.issue),
                ("debug_id", described.debug_id),
            ] {
                if let Some(value) = value {
                    err = err.with_attr(key, value);
                }
            }
            if let Some(details) = described.details {
                err = err.with_attr_value("details", details);
            }
        }
        err
    }

    fn decode_success<T: DeserializeOwned>(
        response: &runtara_http::HttpResponse,
        method: &str,
        path: &str,
        prefix: &str,
        _resendable: bool,
    ) -> Result<T, AgentError> {
        let is_get = method.eq_ignore_ascii_case("GET");
        if !is_get
            && let Ok(body) = serde_json::from_slice::<Value>(&response.body)
            && let Some(err) = refused_trackers(&body, method, path, prefix)
                .or_else(|| declined_captures(&body, method, path, prefix))
                .or_else(|| failed_refund(&body, method, path, prefix))
        {
            return Err(err.with_attr("status_code", response.status.to_string()));
        }
        // Only GET gets `<PREFIX>_INVALID_RESPONSE` on an unreadable 2xx body;
        // any write (even a resendable PUT or PayPal-Request-Id POST) may have
        // been carried out.
        default_decode_success::<Self, T>(response, method, path, prefix, is_get)
    }
}

/// Whether this is an order's capture, `POST /v2/checkout/orders/{id}/capture`,
/// which is always sent with `Prefer: return=representation`, whatever the
/// step asks for. The shorter answer PayPal gives otherwise (`return=minimal`,
/// its default) carries only the order's ID, status and links, and an order
/// whose capture PayPal declined can still be `COMPLETED`: a declined capture
/// would pass as a success (see [`declined_captures`]). An authorization's
/// capture and a refund need no such header, because their shorter answer
/// still has their own status.
fn is_order_capture(method: &str, path: &str) -> bool {
    let segments: Vec<&str> = path.trim_end_matches('/').split('/').collect();
    method.eq_ignore_ascii_case("POST")
        && matches!(
            segments.as_slice(),
            ["", "v2", "checkout", "orders", id, "capture"] if !id.is_empty()
        )
}

/// A request that got no response (a network error or the timeout), as a
/// request PayPal may not receive twice: see [`network_error_of`].
pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    network_error_of(method, path, prefix, cause, can_resend(method))
}

/// A request that got no response (a network error or the timeout). Only one
/// PayPal may receive twice is worth retrying; anything else may have been
/// carried out.
pub fn network_error_of(
    method: &str,
    path: &str,
    prefix: &str,
    cause: &str,
    resendable: bool,
) -> AgentError {
    runtara_agent_kit::network_error::<PayPal>(method, path, prefix, cause, resendable)
}

/// A GET, or a PUT: PayPal's PUTs replace a tracker with the request's
/// content, so the second of two leaves what the first did. A POST is when it
/// names a `PayPal-Request-Id`.
pub fn can_resend(method: &str) -> bool {
    method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("PUT")
}

/// Turns a response into the capability's output, as a request PayPal may not
/// receive twice: see [`decode_of`].
pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    decode_of(response, method, path, prefix, can_resend(method))
}

/// Turns a response into the capability's output.
pub fn decode_of<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
    resendable: bool,
) -> Result<T, AgentError> {
    PayPal::decode(response, method, path, prefix, resendable)
}

/// What PayPal's error envelope says.
struct PayPalError {
    message: String,
    name: Option<String>,
    issue: Option<String>,
    debug_id: Option<String>,
    details: Option<Value>,
}

/// PayPal's error envelope, if `body` is one (or a list of them under
/// `errors`, as the v1 APIs answer): `name` (`UNPROCESSABLE_ENTITY`),
/// `message`, `debug_id` (what PayPal's support asks for) and `details`, each
/// with the `issue` (`ORDER_NOT_APPROVED`), its `description`, and the
/// `field` at fault; or OAuth's `error` and `error_description`. The message
/// is the first detail's issue and description where there is one, as the
/// envelope's own message is general ("The requested action could not be
/// performed…").
fn paypal_error(body: &Value) -> Option<PayPalError> {
    let text = |value: &Value, key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
    };
    if let Some(error) = text(body, "error") {
        let message = match text(body, "error_description") {
            Some(description) => format!("{error}: {description}"),
            None => error.clone(),
        };
        return Some(PayPalError {
            message,
            name: Some(error),
            issue: None,
            debug_id: None,
            details: None,
        });
    }
    let name = text(body, "name");
    let general = text(body, "message");
    if name.is_none() && general.is_none() {
        // The v1 APIs (shipment tracking) wrap the envelope in an `errors` list.
        let errors = body.get("errors")?.as_array()?;
        let mut first = paypal_error(errors.first()?)?;
        if errors.len() > 1 {
            first
                .message
                .push_str(&format!(" (and {} more)", errors.len() - 1));
        }
        return Some(first);
    }
    let details = body
        .get("details")
        .and_then(Value::as_array)
        .filter(|details| !details.is_empty());
    let first = details.and_then(|details| details.first());
    let issue = first.and_then(|detail| text(detail, "issue"));
    let mut message = match (&issue, first.and_then(|detail| text(detail, "description"))) {
        (Some(issue), Some(description)) => format!("{issue} {description}"),
        (Some(issue), None) => issue.clone(),
        _ => general.clone().or_else(|| name.clone()).unwrap_or_default(),
    };
    if let Some(field) = first.and_then(|detail| text(detail, "field")) {
        message.push_str(&format!(" (field {field})"));
    }
    if details.is_some_and(|details| details.len() > 1) {
        message.push_str(&format!(
            " (and {} more)",
            details.map_or(0, |details| details.len() - 1)
        ));
    }
    Some(PayPalError {
        message,
        name,
        issue,
        debug_id: text(body, "debug_id"),
        details: details.map(|details| Value::Array(details.clone())),
    })
}

/// The captures a capture's answer marks as declined or failed, as an error;
/// `None` when it marks none.
fn declined_captures(body: &Value, method: &str, path: &str, prefix: &str) -> Option<AgentError> {
    if !method.eq_ignore_ascii_case("POST") || !path.trim_end_matches('/').ends_with("/capture") {
        return None;
    }
    let captures: Vec<&Value> = match body.get("purchase_units").and_then(Value::as_array) {
        Some(units) => units
            .iter()
            .filter_map(|unit| unit.pointer("/payments/captures")?.as_array())
            .flatten()
            .collect(),
        None => vec![body],
    };
    let declined: Vec<Value> = captures
        .into_iter()
        .filter_map(|capture| {
            let status = capture.get("status")?.as_str()?;
            if !matches!(status, "DECLINED" | "FAILED") {
                return None;
            }
            let mut entry = serde_json::json!({ "status": status });
            if let Some(id) = capture.get("id") {
                entry["id"] = id.clone();
            }
            if let Some(reason) = capture.pointer("/status_details/reason") {
                entry["reason"] = reason.clone();
            }
            Some(entry)
        })
        .collect();
    let first = declined.first()?;
    let mut message = format!(
        "{prefix} {method} {path}: PayPal answered the capture, but its capture {} is {}",
        first["id"].as_str().unwrap_or("(no id)"),
        first["status"].as_str().unwrap_or_default()
    );
    if let Some(reason) = first["reason"].as_str() {
        message.push_str(&format!(" ({reason})"));
    }
    message.push_str("; no money moved for it");
    let mut err = AgentError::permanent(format!("{prefix}_PAYMENT_DECLINED"), message)
        .with_attr("path", path)
        .with_attr_value("captures", Value::Array(declined));
    if let Some(order) = body
        .get("purchase_units")
        .and(body.get("id"))
        .and_then(Value::as_str)
    {
        err = err.with_attr("order_id", order);
    }
    Some(err)
}

/// A refund PayPal answered with 201 but did not carry out (`FAILED`, or
/// `CANCELLED`), as an error; `None` for any other answer.
fn failed_refund(body: &Value, method: &str, path: &str, prefix: &str) -> Option<AgentError> {
    if !method.eq_ignore_ascii_case("POST") || !path.trim_end_matches('/').ends_with("/refund") {
        return None;
    }
    let status = body.get("status")?.as_str()?;
    if !matches!(status, "FAILED" | "CANCELLED") {
        return None;
    }
    let id = body.get("id").and_then(Value::as_str).unwrap_or("(no id)");
    let mut message = format!(
        "{prefix} {method} {path}: PayPal answered the refund, but refund {id} is {status}"
    );
    let reason = body
        .pointer("/status_details/reason")
        .and_then(Value::as_str);
    if let Some(reason) = reason {
        message.push_str(&format!(" ({reason})"));
    }
    message.push_str("; no money went back for it");
    let mut err = AgentError::permanent(format!("{prefix}_REFUND_FAILED"), message)
        .with_attr("path", path)
        .with_attr("refund_status", status);
    if let Some(id) = body.get("id").and_then(Value::as_str) {
        err = err.with_attr("refund_id", id);
    }
    if let Some(reason) = reason {
        err = err.with_attr("reason", reason);
    }
    Some(err)
}

/// The trackers a batch's answer marks as refused, as an error; `None` when
/// it marks none.
fn refused_trackers(body: &Value, method: &str, path: &str, prefix: &str) -> Option<AgentError> {
    let errors = body.get("errors")?.as_array()?;
    if errors.is_empty() || !path.trim_end_matches('/').ends_with("/trackers-batch") {
        return None;
    }
    let saved: Vec<Value> = body
        .get("tracker_identifiers")
        .and_then(Value::as_array)
        .map(|trackers| {
            trackers
                .iter()
                .map(|tracker| {
                    let mut named = serde_json::Map::new();
                    for key in ["transaction_id", "tracking_number"] {
                        if let Some(value) = tracker.get(key) {
                            named.insert(key.to_string(), value.clone());
                        }
                    }
                    Value::Object(named)
                })
                .collect()
        })
        .unwrap_or_default();
    let refused: Vec<Value> = errors
        .iter()
        .enumerate()
        .map(|(index, error)| {
            let described = paypal_error(error);
            let mut entry = serde_json::json!({
                "index": index,
                "message": described
                    .as_ref()
                    .map(|described| described.message.clone())
                    .unwrap_or_else(|| "PayPal gave no reason".to_string()),
            });
            if let Some(issue) = described.and_then(|described| described.issue) {
                entry["issue"] = Value::String(issue);
            }
            entry
        })
        .collect();
    let mut message = format!(
        "{prefix} {method} {path}: PayPal refused {} of {} trackers: {}",
        refused.len(),
        refused.len() + saved.len(),
        refused[0]["message"]
            .as_str()
            .unwrap_or_default()
            .trim_end_matches('.')
    );
    if refused.len() > 1 {
        message.push_str(&format!(" (and {} more)", refused.len() - 1));
    }
    if !saved.is_empty() {
        message.push_str(&format!(
            ". It added the other {}, listed in saved",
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

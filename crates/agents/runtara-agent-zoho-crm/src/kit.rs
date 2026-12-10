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
//! outcome is unknown: Zoho's creates, updates and deletes are not idempotent,
//! so a record created again after a timeout or a 5xx is a duplicate. An upsert
//! that names `duplicate_check_fields` is the write a workflow can send again
//! safely; the kit cannot tell which one it sent. A write whose answer cannot be
//! read counts as unknown too, because Zoho may have carried it out. See
//! [`outcome_unknown`].

pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, ParamValue, Protocol, RawConnection, check_path,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub struct ZohoCrm;
pub type Request = runtara_agent_kit::Request<ZohoCrm>;

impl Protocol for ZohoCrm {
    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (a record created, updated, or deleted); check before sending it again"
    }

    fn check_path(method: &str, path: &str, prefix: &str) -> Result<(), AgentError> {
        check_path(method, path, prefix)
    }

    fn can_resend(
        method: &str,
        path: &str,
        _headers: &[(String, String)],
        _graphql: Option<runtara_agent_kit::Graphql>,
    ) -> bool {
        is_read(method, path)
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

/// A GET, or a COQL query: a read that Zoho takes as a POST to `/coql`.
fn is_read(method: &str, path: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
        || (method.eq_ignore_ascii_case("POST") && path.trim_end_matches('/').ends_with("/coql"))
}

/// A request that is not a read and got no answer, or a 5xx: Zoho may or may
/// not have carried it out. Permanent, so the step is not sent again; the
/// workflow decides (look the record up, or send it as an upsert) before
/// retrying.
pub fn outcome_unknown(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!(
            "{message}. It may have been carried out (a record created, changed or deleted); \
             check before sending it again"
        ),
    )
}

/// Turns a response into the capability's output.
///
/// - A non-2xx status is an error: 429 is transient (Zoho refused the request),
///   a 5xx is transient for a read and [`outcome_unknown`] otherwise, and the
///   rest are permanent.
/// - An empty 2xx body decodes as JSON `null`, so an operation without a
///   response body returns `Value::Null`, or as an empty output when the
///   output is a type: Zoho answers 204 with no body when a list, a search or
///   a COQL query matches nothing.
/// - A 2xx body that is not JSON (text, binary) decodes as a JSON string of its
///   text, which suits operations whose output is `Value`.
/// - A 2xx answer to a write that marks records as refused is an error: see
///   [`refused_records`].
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
        outcome_unknown(prefix, message)
    };
    if !is_read(method, path)
        && let Ok(body) = serde_json::from_slice::<Value>(&response.body)
        && let Some(err) = refused_records(&body, method, path, prefix)
    {
        return Err(err.with_attr("status_code", status.to_string()));
    }

    let text = String::from_utf8_lossy(&response.body);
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

/// The records a write's answer marks as refused, as an error; `None` when it
/// marks none.
///
/// Zoho answers a batch it carried out only in part with 207: each record of
/// `data` has a `status`, `error` for one it refused, with a `code`, a
/// `message` and, in `details`, the field at fault (`api_name`). Reported as a
/// success, that would let a workflow go on as if every record were written.
/// The error is permanent, as sending the batch again would write the other
/// records a second time (a create, twice); its `saved_ids` names those, and
/// `refused` each refused record's position in the batch, code, message and
/// field.
fn refused_records(body: &Value, method: &str, path: &str, prefix: &str) -> Option<AgentError> {
    let records = body.get("data")?.as_array()?;
    let mut saved_ids = Vec::new();
    let mut refused = Vec::new();
    for (index, record) in records.iter().enumerate() {
        // A write's result names its `code` and `status`; a record a COQL query
        // (a POST) returns is data, whatever fields it has.
        let Some(record) = record.as_object() else {
            continue;
        };
        let (Some(_), Some(status)) = (
            record.get("code").and_then(Value::as_str),
            record.get("status").and_then(Value::as_str),
        ) else {
            return None;
        };
        let details = record.get("details");
        let failed = status.eq_ignore_ascii_case("error");
        if !failed {
            saved_ids.extend(
                details
                    .and_then(|details| details.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
            );
            continue;
        }
        let mut entry = serde_json::json!({
            "index": index,
            "code": record.get("code").and_then(Value::as_str).unwrap_or_default(),
            "message": record.get("message").and_then(Value::as_str).unwrap_or_default(),
        });
        if let Some(field) = details
            .and_then(|details| details.get("api_name"))
            .and_then(Value::as_str)
        {
            entry["field"] = Value::String(field.to_string());
        }
        refused.push(entry);
    }
    let first = refused.first()?;
    let mut reason = match (first["code"].as_str(), first["message"].as_str()) {
        (Some(""), Some("")) | (None, None) => "Zoho gave no reason".to_string(),
        (code, message) => format!(
            "{} {}",
            code.unwrap_or_default(),
            message.unwrap_or_default()
        )
        .trim()
        .to_string(),
    };
    if let Some(field) = first["field"].as_str() {
        reason.push_str(&format!(" (field {field})"));
    }
    let mut message = format!(
        "{prefix} {method} {path}: Zoho refused {} of {} records: {reason}",
        refused.len(),
        records.len()
    );
    if refused.len() > 1 {
        message.push_str(&format!(" (and {} more)", refused.len() - 1));
    }
    let written = records.len() - refused.len();
    if written > 0 {
        message.push_str(&format!(
            ". It wrote the other {written}, whose IDs are in saved_ids; \
             sending the batch again would write those a second time"
        ));
    }
    Some(
        AgentError::permanent(format!("{prefix}_VALIDATION_FAILED"), message)
            .with_attr("path", path)
            .with_attr_value("refused", Value::Array(refused))
            .with_attr_value("saved_ids", serde_json::json!(saved_ids)),
    )
}

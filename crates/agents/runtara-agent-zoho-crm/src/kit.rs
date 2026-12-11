// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request builder and error envelope generated capabilities call.
//!
//! Requests go through `runtara-http` with the step's connection id, so the
//! host resolves credentials and the destination; the component never sees a
//! secret.
//!
//! A request that is not a read is never reported as worth retrying when its
//! outcome is unknown: Zoho's creates, updates and deletes are not idempotent,
//! so a record created again after a timeout or a 5xx is a duplicate. An upsert
//! that names `duplicate_check_fields` is the write a workflow can send again
//! safely; the kit cannot tell which one it sent. A write whose answer cannot be
//! read counts as unknown too, because Zoho may have carried it out.

pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, ParamValue, Protocol, RawConnection, check_path,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use runtara_agent_kit::{Empty2xx, default_decode_success};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub struct ZohoCrm;
pub type Request = runtara_agent_kit::Request<ZohoCrm>;

impl Protocol for ZohoCrm {
    const EMPTY_2XX: Empty2xx = Empty2xx::NullOrObject;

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

    fn decode_success<T: DeserializeOwned>(
        response: &runtara_http::HttpResponse,
        method: &str,
        path: &str,
        prefix: &str,
        resendable: bool,
    ) -> Result<T, AgentError> {
        if !resendable
            && let Ok(body) = serde_json::from_slice::<Value>(&response.body)
            && let Some(err) = refused_records(&body, method, path, prefix)
        {
            return Err(err.with_attr("status_code", response.status.to_string()));
        }
        default_decode_success::<Self, T>(response, method, path, prefix, resendable)
    }
}

/// A request that got no response (a network error or the timeout). Only a
/// read is worth retrying; anything else may have been carried out.
pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    runtara_agent_kit::network_error::<ZohoCrm>(method, path, prefix, cause, is_read(method, path))
}

/// Turns a response into the capability's output.
pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    ZohoCrm::decode(response, method, path, prefix, is_read(method, path))
}

/// A GET, or a COQL query: a read that Zoho takes as a POST to `/coql`.
fn is_read(method: &str, path: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
        || (method.eq_ignore_ascii_case("POST") && path.trim_end_matches('/').ends_with("/coql"))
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

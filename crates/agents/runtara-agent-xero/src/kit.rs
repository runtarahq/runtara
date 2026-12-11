// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request builder and error envelope generated capabilities call.
//!
//! Requests go through `runtara-http` with the step's connection id, so the
//! host resolves credentials and the destination; the component never sees a
//! secret.
//!
//! A request that is not a read is never reported as worth retrying when its
//! outcome is unknown: Xero's PUT creates and POST updates are not idempotent,
//! so an invoice or payment sent again after a timeout or a 5xx can be recorded
//! twice. Xero takes an `Idempotency-Key` on those writes (an optional input of
//! each), and a workflow that sets one can send the step again safely; the kit
//! cannot tell whether it did. A write whose answer cannot be read counts as
//! unknown too, because Xero may have recorded it.

use runtara_agent_kit::default_decode_success;
pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, ParamValue, Protocol, RawConnection, check_path,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub struct Xero;
pub type Request = runtara_agent_kit::Request<Xero>;

impl Protocol for Xero {
    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (an invoice created, a payment recorded, a contact changed); check before sending it again"
    }

    fn check_path(method: &str, path: &str, prefix: &str) -> Result<(), AgentError> {
        check_path(method, path, prefix)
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
    runtara_agent_kit::network_error::<Xero>(
        method,
        path,
        prefix,
        cause,
        method.eq_ignore_ascii_case("GET"),
    )
}

/// Turns a response into the capability's output.
pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    Xero::decode(
        response,
        method,
        path,
        prefix,
        method.eq_ignore_ascii_case("GET"),
    )
}

/// The records a write's answer marks as refused, as an error; `None` when it
/// marks none.
///
/// With `summarizeErrors=false` Xero answers a create with 200 even when it
/// saved none or only some of the records: each one it refused carries
/// `HasErrors`, `StatusAttributeString: "ERROR"` or `ValidationErrors`, and
/// the ID of a refused record is empty or all zeros. Reported as a success,
/// that would let a workflow go on as if every record were saved. The error is
/// permanent, as sending the batch again would create the saved records a
/// second time; its `saved_ids` names those, and `refused` each refused
/// record's position in the batch and Xero's messages.
fn refused_records(body: &Value, method: &str, path: &str, prefix: &str) -> Option<AgentError> {
    const NIL_ID: &str = "00000000-0000-0000-0000-000000000000";
    let mut kind = "";
    let mut total = 0;
    let mut saved_ids = Vec::new();
    let mut refused = Vec::new();
    for (key, records) in body.as_object()? {
        let Some(records) = records.as_array() else {
            continue;
        };
        // `Invoices` hold `InvoiceID`, `CreditNotes` `CreditNoteID`, and so on.
        let id_field = format!("{}ID", key.strip_suffix('s').unwrap_or(key));
        for (index, record) in records.iter().enumerate() {
            let Some(record) = record.as_object() else {
                continue;
            };
            let id = record
                .get(&id_field)
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty() && *id != NIL_ID);
            let errors: &[Value] = record
                .get("ValidationErrors")
                .and_then(Value::as_array)
                .map_or(&[], Vec::as_slice);
            let has_errors = record.get("HasErrors").and_then(Value::as_bool) == Some(true)
                || record
                    .get("StatusAttributeString")
                    .and_then(Value::as_str)
                    .is_some_and(|status| status.eq_ignore_ascii_case("ERROR"))
                || !errors.is_empty();
            if !has_errors {
                if record.contains_key(&id_field) {
                    total += 1;
                    saved_ids.extend(id.map(str::to_string));
                }
                continue;
            }
            kind = key;
            total += 1;
            let messages: Vec<&str> = errors
                .iter()
                .filter_map(|error| error.get("Message").and_then(Value::as_str))
                .collect();
            refused.push((index, id, messages));
        }
    }
    let (_, _, first) = refused.first()?;
    let reason = match first.as_slice() {
        [] => "Xero gave no reason".to_string(),
        messages => messages.join("; "),
    };
    let mut message = format!(
        "{prefix} {method} {path}: Xero refused {} of {total} {}: {reason}",
        refused.len(),
        kind.to_ascii_lowercase()
    );
    if refused.len() > 1 {
        message.push_str(&format!(" (and {} more)", refused.len() - 1));
    }
    let saved = total - refused.len();
    if saved > 0 {
        message.push_str(&format!(
            ". It saved the other {saved}, whose IDs are in saved_ids; \
             sending the batch again would create those a second time"
        ));
    }
    let refused = refused
        .into_iter()
        .map(|(index, id, messages)| {
            let mut entry = serde_json::json!({ "index": index, "messages": messages });
            if let Some(id) = id {
                entry["id"] = Value::String(id.to_string());
            }
            entry
        })
        .collect();
    Some(
        AgentError::permanent(format!("{prefix}_VALIDATION_FAILED"), message)
            .with_attr("path", path)
            .with_attr_value("refused", Value::Array(refused))
            .with_attr_value("saved_ids", serde_json::json!(saved_ids)),
    )
}

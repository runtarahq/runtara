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
//! As in the Shippo agent's copy, a write that cannot safely be sent twice is
//! never reported as worth retrying when its outcome is unknown: this agent
//! sends no `Idempotency-Key` (Zendesk takes one only when creating a ticket),
//! so a ticket or a comment sent again after a timeout or a 5xx can be created
//! twice. A write whose answer cannot be read counts as unknown too, because
//! the ticket may be created. See [`outcome_unknown`].

pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, ParamValue, Protocol, RawConnection,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub struct Zendesk;
pub type Request = runtara_agent_kit::Request<Zendesk>;

impl Protocol for Zendesk {
    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (a ticket created, a comment posted, a user changed); check before sending it again"
    }

    fn can_resend(
        method: &str,
        _path: &str,
        _headers: &[(String, String)],
        _graphql: Option<runtara_agent_kit::Graphql>,
    ) -> bool {
        safe_to_repeat(method)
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

/// A request that got no response (a network error or the timeout). Retried
/// only if `safe_to_repeat`; anything else may have been carried out.
pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    let message = format!("{prefix} {method} {path} failed: {cause}");
    if safe_to_repeat(method) {
        AgentError::transient(format!("{prefix}_NETWORK_ERROR"), message)
    } else {
        outcome_unknown(prefix, message)
    }
}

fn is_read(method: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
}

/// Whether sending a request twice leaves the same result as sending it once,
/// so it can be retried when its outcome is unknown.
///
/// `DeleteTicket` (DELETE) can be: a second send finds the ticket gone, and the
/// worst it does is fail with a 404. A PUT cannot, though PUT usually can:
/// `UpdateTicket` adds its `comment` each time it is sent, `UpdateUser` adds an
/// `email` as another identity, and the method alone does not tell those from
/// `UpdateOrganization`, which only sets values. A POST cannot: it creates a
/// second record, and `CreateOrUpdateUser` finds an existing user only by an
/// email or external id, which a step need not give. Neither can a method not
/// named here, until someone has checked it.
fn safe_to_repeat(method: &str) -> bool {
    is_read(method) || method.eq_ignore_ascii_case("DELETE")
}

/// A request that is not `safe_to_repeat` and got no answer or a 5xx, or a write
/// whose answer cannot be read: Zendesk may or may not have carried it out.
/// Permanent, so the step is not sent again; the workflow decides (search for
/// the ticket, read its comments) before retrying.
pub fn outcome_unknown(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!(
            "{message}. It may have been carried out (a ticket, user or organization \
             created or changed, a comment added); check before sending it again"
        ),
    )
}

/// Turns a response into the capability's output.
///
/// - A non-2xx status is an error: 429 is transient (Zendesk refused the
///   request), a 5xx is transient if the request is `safe_to_repeat` and
///   [`outcome_unknown`] otherwise, and the rest are permanent.
/// - An empty 2xx body (e.g. 204) decodes as JSON `null`, so an operation
///   without a response body returns `Value::Null`.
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
            500..=599 if safe_to_repeat(method) => {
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
        if is_read(method) {
            return AgentError::permanent(format!("{prefix}_INVALID_RESPONSE"), message);
        }
        // Zendesk accepted the write; the record's id is what lets a workflow find it.
        let id = serde_json::from_slice::<Value>(&response.body)
            .ok()
            .and_then(|body| {
                ["ticket", "user", "organization"]
                    .iter()
                    .find_map(|record| body.get(*record)?.get("id")?.as_u64())
            });
        match id {
            Some(id) => outcome_unknown(prefix, message).with_attr("id", id.to_string()),
            None => outcome_unknown(prefix, message),
        }
    };
    let text = String::from_utf8_lossy(&response.body);
    if text.trim().is_empty() {
        return serde_json::from_value(Value::Null).map_err(invalid);
    }
    match serde_json::from_slice(&response.body) {
        Ok(value) => Ok(value),
        Err(e) if !is_json(&response.headers) => {
            serde_json::from_value(Value::String(text.into_owned())).map_err(|_| invalid(e))
        }
        Err(e) => Err(invalid(e)),
    }
}

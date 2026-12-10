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
//! As in the Shippo and UPS agents' copies, a request that is not a read is never
//! reported as worth retrying when its outcome is unknown: Jira has no idempotency
//! key, so an issue, comment or worklog sent again after a timeout or a 5xx can be
//! created twice. See [`outcome_unknown`].
//!
//! Jira also answers a rejected credential as an anonymous request wherever
//! anonymous access is allowed, so `decode` checks more than the status. See
//! [`login_failed`].

pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, ParamValue, Protocol, RawConnection,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashMap;

pub struct Jira;
pub type Request = runtara_agent_kit::Request<Jira>;

impl Protocol for Jira {
    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (an issue created, a comment posted, a transition run); check before sending it again"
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

fn is_read(method: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
}

/// A request that is not a read and got no answer, or a 5xx: Jira may or may
/// not have carried it out. Permanent, so the step is not sent again; the
/// workflow decides (search for the issue, read its comments) before retrying.
pub fn outcome_unknown(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!(
            "{message}. It may have been carried out (an issue, comment or worklog created); \
             check before sending it again"
        ),
    )
}

/// Whether Jira rejected the connection's credentials. It then treats the
/// request as anonymous: where anonymous access is allowed the status is 200,
/// and a search may simply find nothing, so only this header tells the two apart.
fn login_failed(headers: &HashMap<String, String>) -> bool {
    header(headers, "x-seraph-loginreason").is_some_and(|reason| {
        reason.contains("AUTHENTICATED_FAILED") || reason.contains("AUTHENTICATION_DENIED")
    })
}

/// Turns a response into the capability's output.
///
/// - Credentials Jira rejected are an error whatever the status.
/// - A non-2xx status is an error: 429 and 409 are transient (Jira refused the
///   request), a 5xx is transient for a read and [`outcome_unknown`] otherwise,
///   and the rest are permanent.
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
    if login_failed(&response.headers) {
        return Err(AgentError::permanent(
            format!("{prefix}_UNAUTHORIZED"),
            format!(
                "{prefix} rejected the connection's credentials at {path}: \
                 check its email and API token, which may have expired"
            ),
        )
        .with_attr("status_code", status.to_string())
        .with_attr("path", path));
    }
    if !(200..300).contains(&status) {
        let body: String = String::from_utf8_lossy(&response.body)
            .chars()
            .take(ERROR_BODY_LIMIT)
            .collect();
        let message = format!("{prefix} HTTP {status} at {path}: {body}");
        let err = match status {
            429 => AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
                .with_retry_after_ms(retry_after_ms(&response.headers)),
            409 => AgentError::transient(format!("{prefix}_CONFLICT"), message),
            500..=599 if is_read(method) => {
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
            AgentError::permanent(format!("{prefix}_INVALID_RESPONSE"), message)
        } else {
            // Jira accepted the write, so sending it again would repeat it.
            outcome_unknown(prefix, message)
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

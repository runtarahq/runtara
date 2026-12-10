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
//! Unlike the other generated agents' copies, a `2xx` response can be an error:
//! Slack answers a failed call with `200 OK` and `{"ok": false, "error": …}`.
//! See [`slack_error`].

pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, ParamValue, Protocol, RawConnection,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::HashMap;

/// Slack warns (`missing_charset`) on a JSON body sent without its charset.
pub const JSON_CONTENT_TYPE: &str = "application/json; charset=utf-8";

pub struct SlackWebApi;
pub type Request = runtara_agent_kit::Request<SlackWebApi>;

impl Protocol for SlackWebApi {
    const JSON_CONTENT_TYPE: &'static str = JSON_CONTENT_TYPE;

    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (a message posted, a channel changed, a reaction added); check before sending it again"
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

/// A request that is not a read and got no answer, a 5xx, or Slack's
/// `internal_error`: Slack may or may not have carried it out. Permanent, so
/// the step is not sent again; Slack drops no repeated message, so the
/// workflow decides (read the channel's history) before retrying.
pub fn outcome_unknown(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!(
            "{message}. Slack may have carried it out (a message posted); \
             check before sending it again"
        ),
    )
}

/// Turns a response into the capability's output.
///
/// - A non-2xx status is an error: 429 is transient (Slack refused the
///   request), a 5xx is transient for a read and [`outcome_unknown`] otherwise,
///   and the rest are permanent.
/// - A 2xx body with `"ok": false` is Slack's error: see [`slack_error`].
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
        AgentError::permanent(
            format!("{prefix}_INVALID_RESPONSE"),
            format!("{prefix} {method} {path}: {e}"),
        )
    };
    let text = String::from_utf8_lossy(&response.body);
    if text.trim().is_empty() {
        return serde_json::from_value(Value::Null).map_err(invalid);
    }
    // Parsed once: the same value is checked for Slack's error and then typed.
    let body: Value = match serde_json::from_slice(&response.body) {
        Ok(body) => body,
        Err(e) if !is_json(&response.headers) => {
            return serde_json::from_value(Value::String(text.into_owned()))
                .map_err(|_| invalid(e));
        }
        Err(e) => return Err(invalid(e)),
    };
    if let Some(err) = slack_error(&body, &response.headers, method, path, prefix) {
        return Err(err);
    }
    serde_json::from_value(body).map_err(invalid)
}

/// Slack's error for a call it answered with `200 OK` and `"ok": false`, if
/// `body` is one. Slack's own code (`channel_not_found`, …) is in the `error`
/// attribute and the message, with what Slack says about it: the `needed` and
/// `provided` scopes, and `response_metadata.messages` (which field of
/// `invalid_blocks` or `invalid_arguments` is wrong) as `messages`.
///
/// - `ratelimited`: transient, retried after Slack's `Retry-After`;
/// - `service_unavailable` and `request_timeout` (Slack did not take the
///   request in): transient;
/// - `internal_error` and `fatal_error`, after which Slack may have carried
///   out part of the call: transient for a read, and [`outcome_unknown`] for
///   anything else, so a message is not posted twice;
/// - a token that is invalid or lacks a scope: permanent `_UNAUTHORIZED`;
/// - anything else: permanent `_REQUEST_FAILED`.
pub fn slack_error(
    body: &Value,
    headers: &HashMap<String, String>,
    method: &str,
    path: &str,
    prefix: &str,
) -> Option<AgentError> {
    if body.get("ok") != Some(&Value::Bool(false)) {
        return None;
    }
    let code = body
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("unknown_error");
    let details: Vec<&str> = body
        .pointer("/response_metadata/messages")
        .and_then(Value::as_array)
        .map(|messages| messages.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut message = format!("{prefix} {method} {path}: Slack answered `{code}`");
    if !details.is_empty() {
        message = format!("{message}: {}", details.join("; "));
    }
    let err = match code {
        "ratelimited" | "rate_limited" => {
            AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
                .with_retry_after_ms(retry_after_ms(headers))
        }
        "service_unavailable" | "request_timeout" => {
            AgentError::transient(format!("{prefix}_UPSTREAM_ERROR"), message)
        }
        "internal_error" | "fatal_error" if is_read(method) => {
            AgentError::transient(format!("{prefix}_UPSTREAM_ERROR"), message)
        }
        "internal_error" | "fatal_error" => outcome_unknown(prefix, message),
        "not_authed"
        | "invalid_auth"
        | "account_inactive"
        | "token_revoked"
        | "token_expired"
        | "no_permission"
        | "missing_scope"
        | "not_allowed_token_type" => {
            AgentError::permanent(format!("{prefix}_UNAUTHORIZED"), message)
        }
        _ => AgentError::permanent(format!("{prefix}_REQUEST_FAILED"), message),
    };
    let mut err = err.with_attr("error", code).with_attr("path", path);
    for scopes in ["needed", "provided"] {
        if let Some(value) = body.get(scopes).and_then(Value::as_str) {
            err = err.with_attr(scopes, value);
        }
    }
    if !details.is_empty() {
        err.attributes
            .insert("messages".to_string(), json!(details));
    }
    Some(err)
}

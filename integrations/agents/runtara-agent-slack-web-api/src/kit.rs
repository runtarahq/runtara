// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request builder and error envelope generated capabilities call.
//!
//! Requests go through `runtara-http` with the step's connection id, so the
//! host resolves credentials and the destination; the component never sees a
//! secret.
//!
//! Unlike standard REST agents, a `2xx` response can be an error: Slack
//! answers a failed call with `200 OK` and `{"ok": false, "error": …}`. See
//! [`slack_error`].

use runtara_agent_kit::default_decode_success;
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

    fn decode_success<T: DeserializeOwned>(
        response: &runtara_http::HttpResponse,
        method: &str,
        path: &str,
        prefix: &str,
        _resendable: bool,
    ) -> Result<T, AgentError> {
        if let Ok(body) = serde_json::from_slice::<Value>(&response.body)
            && let Some(err) = slack_error(&body, &response.headers, method, path, prefix)
        {
            return Err(err);
        }
        // Malformed 2xx answers are always `<PREFIX>_INVALID_RESPONSE` on Slack.
        default_decode_success::<Self, T>(response, method, path, prefix, true)
    }
}

/// A request that got no response (a network error or the timeout). Only a
/// read is worth retrying; anything else may have been carried out.
pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    runtara_agent_kit::network_error::<SlackWebApi>(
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
    SlackWebApi::decode(
        response,
        method,
        path,
        prefix,
        method.eq_ignore_ascii_case("GET"),
    )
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
///   out part of the call: transient for a read, and `OUTCOME_UNKNOWN` for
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
        "internal_error" | "fatal_error" if method.eq_ignore_ascii_case("GET") => {
            AgentError::transient(format!("{prefix}_UPSTREAM_ERROR"), message)
        }
        "internal_error" | "fatal_error" => {
            runtara_agent_kit::outcome_unknown::<SlackWebApi>(prefix, message)
        }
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

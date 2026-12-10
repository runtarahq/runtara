// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request builder and error envelope generated capabilities call.
//!
//! Requests go through `runtara-http` with the step's connection id (and, for
//! Lookup v2 / Verify v2 operations, the connection's named endpoint), so the
//! host resolves credentials and destination pinning; the component never sees
//! a secret.
//!
//! Twilio quirks handled here:
//! - Write endpoints take `application/x-www-form-urlencoded` bodies, with
//!   array fields repeated under the same key (`MediaUrl=...&MediaUrl=...`) and
//!   nested JSON objects serialized as JSON strings (`ChannelConfiguration`,
//!   `RateLimits`).
//! - Error responses carry `{"code": 21211, "message": "...", "more_info": "..."}`;
//!   [`twilio_error_info`] extracts those fields and keeps host-proxy errors
//!   (`proxy_error`) separate from upstream Twilio errors.
//! - Twilio has no idempotency key on `POST` writes (sending an SMS, placing a
//!   call, starting an OTP verification), so a timeout, network error, 5xx, or
//!   unreadable response on a non-`GET` request is reported as permanent
//!   `TWILIO_OUTCOME_UNKNOWN` rather than retried automatically.

pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, ParamValue, Protocol, RawConnection,
    default_retry_after_ms as retry_after_ms, encode_form, encode_path, header, is_json, nullable,
    require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub struct Twilio;
pub type Request = runtara_agent_kit::Request<Twilio>;

impl Protocol for Twilio {
    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (a message sent, a call placed, a verification started); check before sending it again"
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

/// Refuses a path with an empty segment, or a `.` / `..` segment (including
/// percent-encoded `%2E`), which URL resolution would normalize onto another
/// resource.
pub fn check_path(method: &str, path: &str, prefix: &str) -> Result<(), AgentError> {
    runtara_agent_kit::check_path_with_suffix(method, path, prefix, ".json")
}

/// A request that got no response (a network error or timeout). Only `GET`
/// reads are retried automatically; writes may have already been carried out.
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

/// A non-read request that got no response, a 5xx, or an unreadable 2xx body:
/// Twilio may have already sent the SMS, placed the call, or triggered an OTP.
/// Permanent, so durable retries never duplicate external messages or charges.
pub fn outcome_unknown(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!(
            "{message}. Twilio may have already carried out the request (e.g. sent a message, \
             placed a call, or started a verification); inspect existing records before retrying"
        ),
    )
}

/// An error answered by the host outbound proxy itself rather than Twilio.
fn proxy_error(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Option<AgentError> {
    let body: Value = serde_json::from_slice(&response.body).ok()?;
    if !body.get("error").is_some_and(Value::is_string) {
        return None;
    }
    let code = body.get("code")?.as_str()?;
    let status = response.status;
    let said = body["error"].as_str().unwrap_or_default();
    let message = format!("{prefix} HTTP {status} at {path}: {said}");
    let err = match code {
        "CONNECTION_NOT_FOUND" => AgentError::permanent(
            format!("{prefix}_MISSING_CONNECTION"),
            format!("{message}. The step's connection does not exist"),
        ),
        "CREDENTIAL_RESOLUTION_FAILED" => {
            if body
                .get("permanent")
                .and_then(Value::as_bool)
                .unwrap_or(true)
            {
                AgentError::permanent(
                    format!("{prefix}_UNAUTHORIZED"),
                    format!("{message}. Check the Twilio connection's Account SID and Auth Token"),
                )
            } else {
                AgentError::transient(
                    format!("{prefix}_AUTH_UNAVAILABLE"),
                    format!(
                        "{message}. Credentials were unavailable, so nothing was sent to Twilio"
                    ),
                )
            }
        }
        "NAMED_ENDPOINT_REJECTED" => AgentError::permanent(
            format!("{prefix}_ENDPOINT_REJECTED"),
            format!("{message}. Check that the connection is a `twilio_credentials` connection"),
        ),
        "RESPONSE_TOO_LARGE" if !is_read(method) => outcome_unknown(prefix, message),
        "RESPONSE_TOO_LARGE" => AgentError::permanent(
            format!("{prefix}_RESPONSE_TOO_LARGE"),
            format!("{message}. Ask for a smaller `PageSize`"),
        ),
        _ => return None,
    };
    Some(
        err.with_attr("status_code", status.to_string())
            .with_attr("path", path),
    )
}

/// Structured fields from a Twilio JSON error body
/// (`{"code": 21211, "message": "...", "more_info": "..."}`).
struct TwilioErrorInfo {
    code: Option<i64>,
    message: String,
    more_info: Option<String>,
}

fn twilio_error_info(body: &[u8]) -> Option<TwilioErrorInfo> {
    let parsed: Value = serde_json::from_slice(body).ok()?;
    let message = parsed.get("message")?.as_str()?.trim();
    if message.is_empty() {
        return None;
    }
    Some(TwilioErrorInfo {
        code: parsed.get("code").and_then(Value::as_i64),
        message: message.to_owned(),
        more_info: parsed
            .get("more_info")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    })
}

/// Turns a response into the capability's output.
pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    let status = response.status;
    if !(200..300).contains(&status) {
        if let Some(err) = proxy_error(response, method, path, prefix) {
            return Err(err);
        }
        let info = twilio_error_info(&response.body);
        let detail = match &info {
            Some(TwilioErrorInfo {
                code: Some(code),
                message,
                ..
            }) => format!("{message} (Twilio error {code})"),
            Some(TwilioErrorInfo {
                code: None,
                message,
                ..
            }) => message.clone(),
            None => String::from_utf8_lossy(&response.body)
                .chars()
                .take(ERROR_BODY_LIMIT)
                .collect(),
        };
        let message = format!("{prefix} HTTP {status} at {path}: {detail}");
        let twilio_code = info.as_ref().and_then(|i| i.code);
        let err = match status {
            // Twilio Verify uses HTTP 429 for both transient account throttling
            // (20429) and permanent per-verification attempt lockouts (60202
            // max check attempts, 60203 max send attempts).
            429 if matches!(twilio_code, Some(60202 | 60203)) => {
                AgentError::permanent(format!("{prefix}_VERIFY_MAX_ATTEMPTS"), message)
            }
            429 => AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
                .with_retry_after_ms(retry_after_ms(&response.headers)),
            500..=599 if is_read(method) => {
                AgentError::transient(format!("{prefix}_UPSTREAM_ERROR"), message)
            }
            500..=599 => outcome_unknown(prefix, message),
            401 => AgentError::permanent(format!("{prefix}_UNAUTHORIZED"), message),
            403 => AgentError::permanent(format!("{prefix}_FORBIDDEN"), message),
            404 => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message),
            _ => AgentError::permanent(format!("{prefix}_REQUEST_FAILED"), message),
        };
        let mut err = err
            .with_attr("status_code", status.to_string())
            .with_attr("path", path);
        if let Some(info) = info {
            if let Some(code) = info.code {
                err = err.with_attr_value("twilio_code", Value::from(code));
            }
            if let Some(more_info) = info.more_info {
                err = err.with_attr("more_info", more_info);
            }
        }
        return Err(err);
    }

    let invalid = |e: serde_json::Error| {
        let message = format!("{prefix} {method} {path}: {e}");
        if is_read(method) {
            return AgentError::permanent(format!("{prefix}_INVALID_RESPONSE"), message);
        }
        outcome_unknown(prefix, message)
    };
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

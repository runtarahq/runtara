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
use runtara_agent_kit::{
    Empty2xx, ProxyErrorHints, decode_proxy_error, default_decode_error, format_http_message,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

const PROXY_HINTS: ProxyErrorHints = ProxyErrorHints {
    ignore_if_keys: &[],
    auth_permanent: "Check the Twilio connection's Account SID and Auth Token",
    auth_transient: "Credentials were unavailable, so nothing was sent to Twilio",
};

pub struct Twilio;
pub type Request = runtara_agent_kit::Request<Twilio>;

impl Protocol for Twilio {
    const EMPTY_2XX: Empty2xx = Empty2xx::NullOrObject;
    const RESPONSE_TOO_LARGE_HINT: Option<&'static str> = Some("Ask for a smaller `PageSize`");

    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (a message sent, a call placed, a verification started); check before sending it again"
    }

    fn check_path(method: &str, path: &str, prefix: &str) -> Result<(), AgentError> {
        check_path(method, path, prefix)
    }

    fn format_error_body(_status: u16, body: &[u8]) -> String {
        match twilio_error_info(body) {
            Some(TwilioErrorInfo {
                code: Some(code),
                message,
                ..
            }) => format!("{message} (Twilio error {code})"),
            Some(TwilioErrorInfo {
                code: None,
                message,
                ..
            }) => message,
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
        if let Some(err) = proxy_error(response, path, prefix, resendable) {
            return err;
        }
        let info = twilio_error_info(&response.body);
        let twilio_code = info.as_ref().and_then(|i| i.code);
        let status = response.status;
        let detail = Self::format_error_body(status, &response.body);
        let message = format_http_message(prefix, status, path, &detail);
        let mut err = match status {
            // Twilio Verify uses HTTP 429 for both transient account throttling
            // (20429) and permanent per-verification attempt lockouts (60202
            // max check attempts, 60203 max send attempts).
            429 if matches!(twilio_code, Some(60202 | 60203)) => {
                AgentError::permanent(format!("{prefix}_VERIFY_MAX_ATTEMPTS"), message)
                    .with_attr("status_code", status.to_string())
                    .with_attr("path", path)
            }
            403 => AgentError::permanent(format!("{prefix}_FORBIDDEN"), message)
                .with_attr("status_code", status.to_string())
                .with_attr("path", path),
            404 => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message)
                .with_attr("status_code", status.to_string())
                .with_attr("path", path),
            _ => default_decode_error::<Self>(response, method, path, prefix, resendable),
        };
        if let Some(info) = info {
            if let Some(code) = info.code {
                err = err.with_attr_value("twilio_code", Value::from(code));
            }
            if let Some(more_info) = info.more_info {
                err = err.with_attr("more_info", more_info);
            }
        }
        err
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
    runtara_agent_kit::network_error::<Twilio>(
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
    Twilio::decode(
        response,
        method,
        path,
        prefix,
        method.eq_ignore_ascii_case("GET"),
    )
}

/// An error answered by the host outbound proxy itself rather than Twilio.
fn proxy_error(
    response: &runtara_http::HttpResponse,
    path: &str,
    prefix: &str,
    resendable: bool,
) -> Option<AgentError> {
    if let Some(err) =
        decode_proxy_error::<Twilio>(response, path, prefix, resendable, &PROXY_HINTS)
    {
        return Some(err);
    }
    let body: Value = serde_json::from_slice(&response.body).ok()?;
    let said = body.get("error")?.as_str()?;
    if body.get("code")?.as_str()? != "NAMED_ENDPOINT_REJECTED" {
        return None;
    }
    let status = response.status;
    let message = format_http_message(prefix, status, path, said);
    Some(
        AgentError::permanent(
            format!("{prefix}_ENDPOINT_REJECTED"),
            format!("{message}. Check that the connection is a `twilio_credentials` connection"),
        )
        .with_attr("status_code", status.to_string())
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

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Gmail HTTP request builder and response decoding.
//!
//! Google answers errors as
//! `{"error": {"code": 403, "message": "…", "status": "PERMISSION_DENIED",
//! "errors": [{"reason": "rateLimitExceeded", …}], "details": [{"reason":
//! "ACCESS_TOKEN_SCOPE_INSUFFICIENT", …}]}}`. Gmail limits rates with 429
//! and with 403 (`rateLimitExceeded`, `userRateLimitExceeded`), both
//! transient here; a token without the scope a call needs is a 403
//! `ACCESS_TOKEN_SCOPE_INSUFFICIENT`, which only the connection's scopes and
//! a new authorization fix.
//!
//! Reads (GET) are safe to repeat, and so are the changes that give the same
//! result twice: changing labels, trashing and untrashing. Sending a message
//! or a draft is not.

pub use runtara_agent_kit::{
    AgentError, Body, ParamValue, Protocol, RawConnection,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use runtara_agent_kit::{
    ProxyErrorHints, decode_proxy_error, default_decode_error, format_http_message,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub const PREFIX: &str = "GMAIL";

const PROXY_HINTS: ProxyErrorHints = ProxyErrorHints {
    ignore_if_keys: &[],
    auth_permanent: "Google rejected the connection's authorization — authorize the connection again (an app left in Testing on Google's consent screen has its authorization expire after 7 days)",
    auth_transient: "No access token could be obtained, so nothing was sent to Gmail",
};

pub struct Gmail;
pub type Request = runtara_agent_kit::Request<Gmail>;

/// The google_oauth connection's endpoint for Gmail's API.
pub const ENDPOINT: &str = "gmail";

/// A request to Gmail's API, through the connection's `gmail` endpoint.
pub fn gmail(method: &'static str, path: impl Into<String>) -> Request {
    Request::new(method, path.into()).endpoint(ENDPOINT)
}

/// Whether sending `method` to `path` again gives the same result.
pub fn is_repeatable(method: &str, path: &str) -> bool {
    if method.eq_ignore_ascii_case("GET") {
        return true;
    }
    method.eq_ignore_ascii_case("POST")
        && ["/modify", "/trash", "/untrash", "/batchModify"]
            .iter()
            .any(|suffix| path.ends_with(suffix))
}

/// What Google's error body says.
#[derive(Debug, Default, PartialEq)]
pub struct GoogleError {
    pub message: Option<String>,
    pub status: Option<String>,
    /// `errors[].reason` and `details[].reason`.
    pub reasons: Vec<String>,
}

pub fn parse_google_error(body: &[u8]) -> Option<GoogleError> {
    let parsed: Value = serde_json::from_slice(body).ok()?;
    let error = parsed.get("error")?.as_object()?;
    let text = |key: &str| error.get(key).and_then(Value::as_str).map(str::to_string);
    let mut reasons = Vec::new();
    for list in ["errors", "details"] {
        for item in error
            .get(list)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(reason) = item.get("reason").and_then(Value::as_str) {
                reasons.push(reason.to_string());
            }
        }
    }
    Some(GoogleError {
        message: text("message"),
        status: text("status"),
        reasons,
    })
}

impl Protocol for Gmail {
    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (a message sent, a draft sent, a label created or changed); check the mailbox before sending it again"
    }

    fn can_resend(
        method: &str,
        path: &str,
        _headers: &[(String, String)],
        _graphql: Option<runtara_agent_kit::Graphql>,
    ) -> bool {
        is_repeatable(method, path)
    }

    fn write_record_id(body: &[u8]) -> Option<(&'static str, String)> {
        let parsed: Value = serde_json::from_slice(body).ok()?;
        let id = parsed.get("id")?.as_str()?;
        Some(("id", id.to_string()))
    }

    fn format_error_body(_status: u16, body: &[u8]) -> String {
        match parse_google_error(body).and_then(|e| e.message) {
            Some(message) => message,
            None => runtara_agent_kit::truncate_body(body),
        }
    }

    fn decode_error(
        response: &runtara_http::HttpResponse,
        method: &str,
        path: &str,
        prefix: &str,
        resendable: bool,
    ) -> AgentError {
        if let Some(err) =
            decode_proxy_error::<Self>(response, path, prefix, resendable, &PROXY_HINTS)
        {
            return err;
        }
        let status = response.status;
        let google = parse_google_error(&response.body).unwrap_or_default();
        let has = |reason: &str| google.reasons.iter().any(|r| r == reason);
        // Google's message ends in a period; a hint after it adds its own.
        let message = || {
            format_http_message(
                prefix,
                status,
                path,
                Self::format_error_body(status, &response.body).trim_end_matches('.'),
            )
        };
        let err = match status {
            // The OAuth client's Google Cloud project has the Gmail API off:
            // only its owner can turn it on (Google's message has the link).
            403 if has("accessNotConfigured") || has("SERVICE_DISABLED") => AgentError::permanent(
                format!("{prefix}_API_DISABLED"),
                format!(
                    "{}. Enable the Gmail API in the Google Cloud project of the connection's OAuth client (APIs & Services → Library → Gmail API)",
                    message()
                ),
            ),
            403 if has("rateLimitExceeded") || has("userRateLimitExceeded") => {
                AgentError::transient(format!("{prefix}_RATE_LIMITED"), message())
                    .with_retry_after_ms(retry_after_ms(&response.headers))
            }
            403 if has("dailyLimitExceeded") || has("quotaExceeded") => AgentError::permanent(
                format!("{prefix}_QUOTA_EXCEEDED"),
                format!(
                    "{}. The Google Cloud project's daily Gmail API quota is used up",
                    message()
                ),
            ),
            403 if has("ACCESS_TOKEN_SCOPE_INSUFFICIENT") || has("insufficientPermissions") => {
                AgentError::permanent(
                    format!("{prefix}_FORBIDDEN"),
                    format!(
                        "{}. The connection's scopes do not allow this — add the scope it needs \
                         (https://www.googleapis.com/auth/gmail.modify covers every capability) \
                         to the connection's Scopes and authorize it again",
                        message()
                    ),
                )
            }
            403 => AgentError::permanent(format!("{prefix}_FORBIDDEN"), message()),
            404 => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message()),
            400 if has("failedPrecondition") => {
                AgentError::permanent(format!("{prefix}_FAILED_PRECONDITION"), message())
            }
            _ => {
                return with_status(
                    default_decode_error::<Self>(response, method, path, prefix, resendable),
                    &google,
                );
            }
        };
        with_status(
            err.with_attr("status_code", status.to_string())
                .with_attr("path", path),
            &google,
        )
    }
}

fn with_status(err: AgentError, google: &GoogleError) -> AgentError {
    match &google.status {
        Some(status) => err.with_attr("google_status", status.clone()),
        None => err,
    }
}

pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    runtara_agent_kit::network_error::<Gmail>(
        method,
        path,
        prefix,
        cause,
        is_repeatable(method, path),
    )
}

pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    Gmail::decode(response, method, path, prefix, is_repeatable(method, path))
}

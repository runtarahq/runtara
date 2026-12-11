// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Request builder and error mapping shared by generated SendGrid capabilities
//! and hand-written mail-sending capabilities.
//!
//! Requests go through `runtara-http` with the step's connection ID so the host
//! resolves credentials and the region-pinned base URL
//! (`https://api.sendgrid.com` or `https://api.eu.sendgrid.com`); the
//! component never sees the API key.
//!
//! SendGrid v3 quirks handled here:
//!
//! - Every request sends `Accept: application/json`; `ListSuppressionBounces`
//!   declares `Accept` as a required header in the spec and omits it from step
//!   inputs.
//! - Marketing contact searches (`POST /v3/marketing/contacts/search` and
//!   `POST /v3/marketing/contacts/search/emails`) are `POST` reads and safe to
//!   retry on timeouts or 5xx responses (see [`is_read`]). All other writes
//!   (including `POST /v3/mail/send`) fail as permanent
//!   `SENDGRID_OUTCOME_UNKNOWN` on ambiguous failures so retries never send
//!   duplicate emails.
//! - Errors return `{"errors": [{"message": "...", "field": "...", "help": "..."}]}`.
//!   HTTP 401 maps to `SENDGRID_UNAUTHORIZED` (invalid or revoked API key)
//!   while HTTP 403 maps to `SENDGRID_FORBIDDEN` (valid key missing scopes or
//!   unverified sender identity).
//! - Empty 2xx responses (e.g. `204 No Content` on deletes, including
//!   `DELETE /v3/marketing/lists/{id}` when `delete_contacts` is false) decode
//!   as `null`, an empty object, or an empty array depending on `T`.

pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, ParamValue, Protocol, RawConnection,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

/// SendGrid `POST` endpoints that only read state and are safe to retry on
/// network errors or 5xx responses.
const READ_PATHS: &[&str] = &[
    "/v3/marketing/contacts/search",
    "/v3/marketing/contacts/search/emails",
];

pub struct SendGrid;
pub type Request = runtara_agent_kit::Request<SendGrid>;

impl Protocol for SendGrid {
    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (an email queued for delivery, a contact or suppression changed); check before sending it again"
    }

    fn can_resend(
        method: &str,
        path: &str,
        _headers: &[(String, String)],
        _graphql: Option<runtara_agent_kit::Graphql>,
    ) -> bool {
        is_read(method, path)
    }

    fn decode_error(
        response: &runtara_http::HttpResponse,
        method: &str,
        path: &str,
        prefix: &str,
        _resendable: bool,
    ) -> AgentError {
        decode_error(response, method, path, prefix)
    }

    fn decode_success<T: DeserializeOwned>(
        response: &runtara_http::HttpResponse,
        method: &str,
        path: &str,
        prefix: &str,
        _resendable: bool,
    ) -> Result<T, AgentError> {
        decode_success(response, method, path, prefix)
    }
}

/// Whether this SendGrid request only reads state and is safe to retry on
/// network errors or 5xx responses.
pub fn is_read(method: &str, path: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
        || (method.eq_ignore_ascii_case("POST") && READ_PATHS.contains(&path))
}

/// A request that got no HTTP response (a network error, timeout, or host
/// transport limit such as `HTTP_TOO_LARGE`). Only reads are retried; writes
/// fail as permanent `OUTCOME_UNKNOWN`.
pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    let message = format!("{prefix} {method} {path} failed: {cause}");
    if cause.contains("HTTP_TOO_LARGE") {
        if is_read(method, path) {
            return AgentError::permanent(
                format!("{prefix}_RESPONSE_TOO_LARGE"),
                format!("{message}. Ask for fewer entries (`page_size` or `limit`)"),
            );
        }
        return outcome_unknown(prefix, message);
    }
    if is_read(method, path) {
        AgentError::transient(format!("{prefix}_NETWORK_ERROR"), message)
    } else {
        outcome_unknown(prefix, message)
    }
}

/// A write whose outcome is unknown (timeout, 5xx, or unreadable 2xx response).
/// Permanent so durable retries never send duplicate emails or mutate records
/// twice.
pub fn outcome_unknown(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!(
            "{message}. SendGrid may have already accepted the request (for example queued an \
             email or updated a template); verify state before retrying"
        ),
    )
}

/// Structured details parsed from a SendGrid JSON error response
/// (`{"errors": [{"message": "...", "field": "...", "help": "..."}]}`).
#[derive(Debug, Default)]
pub struct SendGridErrorDetail {
    pub summary: String,
    pub first_field: Option<String>,
}

/// Extracts human-readable error details from SendGrid JSON error responses:
/// either the standard `{"errors": [{"message": "...", "field": "..."}]}`
/// array or the singular `{"error": "..."}` object returned by endpoints such
/// as `/v3/templates/{id}`. Returns `None` for non-JSON or unrecognized bodies.
pub fn parse_sendgrid_errors(body: &[u8]) -> Option<SendGridErrorDetail> {
    let parsed: Value = serde_json::from_slice(body).ok()?;
    if let Some(errors) = parsed.get("errors").and_then(Value::as_array) {
        let mut parts = Vec::new();
        let mut first_field = None;
        for entry in errors {
            let Some(msg) = entry
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|m| !m.is_empty())
            else {
                continue;
            };
            let field = entry
                .get("field")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|f| !f.is_empty());
            if let Some(field) = field {
                if first_field.is_none() {
                    first_field = Some(field.to_string());
                }
                parts.push(format!("{field}: {msg}"));
            } else {
                parts.push(msg.to_string());
            }
        }
        if !parts.is_empty() {
            return Some(SendGridErrorDetail {
                summary: parts.join("; "),
                first_field,
            });
        }
    }
    parsed
        .get("error")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(|msg| SendGridErrorDetail {
            summary: msg.to_string(),
            first_field: None,
        })
}

/// An error the host outbound proxy returned itself, not SendGrid: its body has
/// a string `error` and string `code` (and no `errors` array).
fn proxy_error(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Option<AgentError> {
    let body: Value = serde_json::from_slice(&response.body).ok()?;
    if body.get("errors").is_some() || !body.get("error").is_some_and(Value::is_string) {
        return None;
    }
    let status = response.status;
    let said = body["error"].as_str().unwrap_or_default();
    let message = format!("{prefix} HTTP {status} at {path}: {said}");
    let err = match body.get("code")?.as_str()? {
        "CREDENTIAL_RESOLUTION_FAILED" => {
            if body
                .get("permanent")
                .and_then(Value::as_bool)
                .unwrap_or(true)
            {
                AgentError::permanent(
                    format!("{prefix}_UNAUTHORIZED"),
                    format!(
                        "{message}. Check the SendGrid API key and region configured on the \
                         connection"
                    ),
                )
            } else {
                AgentError::transient(
                    format!("{prefix}_AUTH_UNAVAILABLE"),
                    format!(
                        "{message}. Credentials could not be resolved, so nothing was sent to \
                         SendGrid"
                    ),
                )
            }
        }
        "CONNECTION_NOT_FOUND" => AgentError::permanent(
            format!("{prefix}_MISSING_CONNECTION"),
            format!("{message}. The step's connection does not exist"),
        ),
        "RESPONSE_TOO_LARGE" if !is_read(method, path) => outcome_unknown(prefix, message),
        "RESPONSE_TOO_LARGE" => AgentError::permanent(
            format!("{prefix}_RESPONSE_TOO_LARGE"),
            format!("{message}. Ask for fewer entries (`page_size` or `limit`)"),
        ),
        _ => return None,
    };
    Some(
        err.with_attr("status_code", status.to_string())
            .with_attr("path", path),
    )
}

/// Maps a non-2xx HTTP response from either the host proxy or SendGrid into an
/// [`AgentError`].
pub fn decode_error(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> AgentError {
    if let Some(err) = proxy_error(response, method, path, prefix) {
        return err;
    }

    let status = response.status;
    let detail = parse_sendgrid_errors(&response.body);
    let body_text: String = detail
        .as_ref()
        .map(|d| d.summary.clone())
        .unwrap_or_else(|| String::from_utf8_lossy(&response.body).trim().to_owned())
        .chars()
        .take(ERROR_BODY_LIMIT)
        .collect();
    let message = if body_text.is_empty() {
        format!("{prefix} HTTP {status} at {path}")
    } else {
        format!("{prefix} HTTP {status} at {path}: {body_text}")
    };
    let mut err = match status {
        429 => AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
            .with_retry_after_ms(retry_after_ms(&response.headers)),
        500..=599 if is_read(method, path) => {
            AgentError::transient(format!("{prefix}_UPSTREAM_ERROR"), message)
        }
        500..=599 => outcome_unknown(prefix, message),
        401 => AgentError::permanent(
            format!("{prefix}_UNAUTHORIZED"),
            format!(
                "{message}. Check that the SendGrid API key is valid, not revoked, and matches \
                 the connection's region"
            ),
        ),
        403 => AgentError::permanent(
            format!("{prefix}_FORBIDDEN"),
            format!(
                "{message}. The API key is missing permission for this operation (check its \
                 scopes in SendGrid Settings > API Keys) or the `from` address is not a verified \
                 sender identity"
            ),
        ),
        404 => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message),
        _ => AgentError::permanent(format!("{prefix}_REQUEST_FAILED"), message),
    };
    if let Some(field) = detail.and_then(|d| d.first_field) {
        err = err.with_attr("error_field", field);
    }
    err.with_attr("status_code", status.to_string())
        .with_attr("path", path)
}

/// Decodes a SendGrid HTTP response into the capability's output type.
pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    if !(200..300).contains(&response.status) {
        return Err(decode_error(response, method, path, prefix));
    }
    decode_success(response, method, path, prefix)
}

fn decode_success<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    let invalid = |e: serde_json::Error| {
        let message = format!("{prefix} {method} {path}: {e}");
        if is_read(method, path) {
            AgentError::permanent(format!("{prefix}_INVALID_RESPONSE"), message)
        } else {
            outcome_unknown(prefix, message)
        }
    };
    let text = String::from_utf8_lossy(&response.body);
    if text.trim().is_empty() {
        return serde_json::from_value(Value::Null)
            .or_else(|_| serde_json::from_value(Value::Object(Default::default())))
            .or_else(|_| serde_json::from_value(Value::Array(Vec::new())))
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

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
use runtara_agent_kit::{
    Empty2xx, ProxyErrorHints, decode_proxy_error, default_decode_error, format_http_message,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

/// SendGrid `POST` endpoints that only read state and are safe to retry on
/// network errors or 5xx responses.
const READ_PATHS: &[&str] = &[
    "/v3/marketing/contacts/search",
    "/v3/marketing/contacts/search/emails",
];

const PROXY_HINTS: ProxyErrorHints = ProxyErrorHints {
    ignore_if_keys: &["errors"],
    auth_permanent: "Check the SendGrid API key and region configured on the connection",
    auth_transient: "Credentials could not be resolved, so nothing was sent to SendGrid",
};

pub struct SendGrid;
pub type Request = runtara_agent_kit::Request<SendGrid>;

impl Protocol for SendGrid {
    const EMPTY_2XX: Empty2xx = Empty2xx::NullOrObjectOrArray;
    const RESPONSE_TOO_LARGE_HINT: Option<&'static str> =
        Some("Ask for fewer entries (`page_size` or `limit`)");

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

    fn format_error_body(_status: u16, body: &[u8]) -> String {
        parse_sendgrid_errors(body)
            .map(|d| d.summary)
            .unwrap_or_else(|| String::from_utf8_lossy(body).trim().to_owned())
            .chars()
            .take(ERROR_BODY_LIMIT)
            .collect()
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
        let detail = parse_sendgrid_errors(&response.body);
        let mut err = if matches!(status, 401 | 403 | 404) {
            let body_text: String = detail
                .as_ref()
                .map(|d| d.summary.clone())
                .unwrap_or_else(|| String::from_utf8_lossy(&response.body).trim().to_owned())
                .chars()
                .take(ERROR_BODY_LIMIT)
                .collect();
            let message = format_http_message(prefix, status, path, &body_text);
            let err = match status {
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
                _ => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message),
            };
            err.with_attr("status_code", status.to_string())
                .with_attr("path", path)
        } else {
            default_decode_error::<Self>(response, method, path, prefix, resendable)
        };
        if let Some(field) = detail.and_then(|d| d.first_field) {
            err = err.with_attr("error_field", field);
        }
        err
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
    runtara_agent_kit::network_error::<SendGrid>(method, path, prefix, cause, is_read(method, path))
}

/// Maps a non-2xx HTTP response from either the host proxy or SendGrid into an
/// [`AgentError`].
pub fn decode_error(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> AgentError {
    SendGrid::decode_error(response, method, path, prefix, is_read(method, path))
}

/// Decodes a SendGrid HTTP response into the capability's output type.
pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    SendGrid::decode(response, method, path, prefix, is_read(method, path))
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

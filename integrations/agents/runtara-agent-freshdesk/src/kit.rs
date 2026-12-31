// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Request builder and error mapping shared by generated Freshdesk API v2
//! capabilities.
//!
//! Requests go through `runtara-http` with the step's connection ID so the host
//! resolves credentials (`Authorization: Basic base64(<api_key>:X)`) and pins
//! the helpdesk origin (`https://<subdomain>.freshdesk.com`); the component
//! never sees the API key.
//!
//! Freshdesk API v2 quirks handled here:
//!
//! - Search endpoints (`/api/v2/search/tickets`, `/api/v2/search/contacts`,
//!   `/api/v2/search/companies`) require the `query` parameter to be wrapped in
//!   literal double quotes (e.g. `"status:2 AND priority:1"`). [`Request::query`]
//!   wraps unquoted search queries automatically while preserving already-quoted
//!   ones.
//! - Validation and conflict errors (`400`, `409`) return
//!   `{"description": "...", "errors": [{"field", "message", "code"}]}`;
//!   auth/access/not-found errors (`401`, `403`, `404`) return
//!   `{"code": "...", "message": "..."}` or an empty body.
//! - HTTP `401` maps to `FRESHDESK_UNAUTHORIZED` (invalid/revoked key or plan
//!   without API access) while HTTP `403` maps to `FRESHDESK_FORBIDDEN` (valid
//!   key missing agent permissions).
//! - All writes (`POST`, `PUT`, `DELETE`) fail as permanent
//!   `FRESHDESK_OUTCOME_UNKNOWN` on timeouts, network errors, 5xx, or unreadable
//!   2xx bodies so durable retries never create duplicate tickets, replies, or
//!   notes.
//! - Empty 2xx responses (`204 No Content` on soft deletes) decode cleanly as
//!   `null`, an empty object, or an empty array depending on `T`.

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

const PROXY_HINTS: ProxyErrorHints = ProxyErrorHints {
    ignore_if_keys: &["errors"],
    auth_permanent: "Check the Freshdesk subdomain and API key configured on the connection",
    auth_transient: "Credentials could not be resolved, so nothing was sent to Freshdesk",
};

/// Freshdesk's `/api/v2/search/*` endpoints require the `query` parameter to be
/// wrapped in literal double quotes (e.g. `"status:2 AND priority:1"`). Wrap
/// unquoted non-empty values automatically while keeping already-quoted ones as
/// written.
fn normalize_search_query(path: &str, name: &str, value: String) -> String {
    if path.starts_with("/api/v2/search/") && name == "query" {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
                return trimmed.to_owned();
            }
            return format!("\"{trimmed}\"");
        }
    }
    value
}

pub struct Freshdesk;
pub type Request = runtara_agent_kit::Request<Freshdesk>;

impl Protocol for Freshdesk {
    const EMPTY_2XX: Empty2xx = Empty2xx::NullOrObjectOrArray;
    const RESPONSE_TOO_LARGE_HINT: Option<&'static str> =
        Some("Ask for fewer entries (`per_page`)");

    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (a ticket created, a reply sent, a contact updated); check before sending it again"
    }

    fn normalize_query_value(path: &str, name: &str, value: String) -> String {
        normalize_search_query(path, name, value)
    }

    fn format_error_body(_status: u16, body: &[u8]) -> String {
        parse_freshdesk_errors(body)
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
        let detail = parse_freshdesk_errors(&response.body);
        let mut err = if matches!(status, 401 | 403 | 404 | 409) {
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
                        "{message}. Check that the Freshdesk API key and subdomain are valid and that \
                         API access is enabled on your plan"
                    ),
                ),
                403 => AgentError::permanent(
                    format!("{prefix}_FORBIDDEN"),
                    format!(
                        "{message}. The agent linked to this API key lacks permission for this operation \
                         or the feature is unavailable on your Freshdesk plan"
                    ),
                ),
                404 => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message),
                _ => AgentError::permanent(format!("{prefix}_CONFLICT"), message),
            };
            err.with_attr("status_code", status.to_string())
                .with_attr("path", path)
        } else {
            default_decode_error::<Self>(response, method, path, prefix, resendable)
        };
        if let Some(d) = detail {
            if let Some(field) = d.first_field {
                err = err.with_attr("error_field", field);
            }
            if let Some(code) = d.first_code {
                err = err.with_attr("error_code", code);
            }
        }
        err
    }
}

/// Whether this Freshdesk request only reads state and is safe to retry on
/// network errors or 5xx responses.
pub fn is_read(method: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
}

/// A request that got no HTTP response (a network error, timeout, or host
/// transport limit such as `HTTP_TOO_LARGE`). Only reads are retried; writes
/// fail as permanent `OUTCOME_UNKNOWN`.
pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    runtara_agent_kit::network_error::<Freshdesk>(method, path, prefix, cause, is_read(method))
}

/// Maps a non-2xx HTTP response from either the host proxy or Freshdesk into an
/// [`AgentError`].
pub fn decode_error(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> AgentError {
    Freshdesk::decode_error(response, method, path, prefix, is_read(method))
}

/// Decodes a Freshdesk HTTP response into the capability's output type.
pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    Freshdesk::decode(response, method, path, prefix, is_read(method))
}

/// Structured details parsed from a Freshdesk JSON error response.
#[derive(Debug, Default)]
pub struct FreshdeskErrorDetail {
    pub summary: String,
    pub first_field: Option<String>,
    pub first_code: Option<String>,
}

/// Extracts human-readable error details from Freshdesk API v2 JSON error
/// bodies:
///
/// - Validation/conflict envelope:
///   `{"description": "Validation failed", "errors": [{"field", "message", "code"}]}`
/// - Simple error envelope:
///   `{"code": "invalid_credentials", "message": "..."}`
/// - Description-only or message-only objects.
///
/// Returns `None` for non-JSON or unrecognized bodies.
pub fn parse_freshdesk_errors(body: &[u8]) -> Option<FreshdeskErrorDetail> {
    let parsed: Value = serde_json::from_slice(body).ok()?;
    let description = parsed
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(errors) = parsed.get("errors").and_then(Value::as_array) {
        let mut parts = Vec::new();
        let mut first_field = None;
        let mut first_code = None;
        for entry in errors {
            let msg = entry
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|m| !m.is_empty());
            let field = entry
                .get("field")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|f| !f.is_empty());
            let code = entry
                .get("code")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|c| !c.is_empty());
            if let Some(f) = field
                && first_field.is_none()
            {
                first_field = Some(f.to_string());
            }
            if let Some(c) = code
                && first_code.is_none()
            {
                first_code = Some(c.to_string());
            }
            let item = match (field, msg, code) {
                (Some(f), Some(m), Some(c)) => format!("{f}: {m} ({c})"),
                (Some(f), Some(m), None) => format!("{f}: {m}"),
                (None, Some(m), Some(c)) => format!("{m} ({c})"),
                (None, Some(m), None) => m.to_string(),
                (Some(f), None, Some(c)) => format!("{f} ({c})"),
                (Some(f), None, None) => f.to_string(),
                (None, None, Some(c)) => c.to_string(),
                (None, None, None) => continue,
            };
            parts.push(item);
        }
        if !parts.is_empty() {
            let summary = match description {
                Some(desc) => format!("{desc} — {}", parts.join("; ")),
                None => parts.join("; "),
            };
            return Some(FreshdeskErrorDetail {
                summary,
                first_field,
                first_code,
            });
        }
    }

    let message = parsed
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty());
    let code = parsed
        .get("code")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|c| !c.is_empty());
    match (message.or(description), code) {
        (Some(msg), Some(c)) => Some(FreshdeskErrorDetail {
            summary: format!("{msg} ({c})"),
            first_field: None,
            first_code: Some(c.to_string()),
        }),
        (Some(msg), None) => Some(FreshdeskErrorDetail {
            summary: msg.to_string(),
            first_field: None,
            first_code: None,
        }),
        (None, Some(c)) => Some(FreshdeskErrorDetail {
            summary: c.to_string(),
            first_field: None,
            first_code: Some(c.to_string()),
        }),
        (None, None) => None,
    }
}

// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request builder and error envelope generated capabilities call.
//!
//! Requests go through `runtara-http` with the step's connection id, so the
//! host resolves credentials and the store origin; the component never sees a
//! secret.
//!
//! PrestaShop 9 Admin API habits the spec does not state:
//!
//! - Every request sends `Accept: application/json` so API Platform responds
//!   with plain JSON rather than Hydra JSON-LD.
//! - Errors follow RFC 7807 / Symfony Problem Details (`title`, `detail`, and
//!   optional `violations: [{"propertyPath", "message"}]`) or OAuth2 errors
//!   (`error`, `error_description`, `hint`). Stores in debug mode attach a
//!   large PHP `trace`, which [`prestashop_error_message`] strips.
//! - HTTP 401 (bad/expired credentials) is reported separately from HTTP 403
//!   (valid credentials missing a required scope or blocked by policy).
//! - Non-idempotent writes (POST, PATCH, PUT, DELETE) are never marked
//!   transient on timeouts, 5xx, or unreadable responses: PrestaShop has no
//!   idempotency key, so durable retries would duplicate records or fail on
//!   already-applied mutations. See [`outcome_unknown`].

pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, ParamValue, Protocol, RawConnection,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub struct PrestaShop;
pub type Request = runtara_agent_kit::Request<PrestaShop>;

impl Protocol for PrestaShop {
    const INDEXED_QUERY_LISTS: bool = true;
    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (a product created, an order status changed, stock updated); check before sending it again"
    }

    fn can_resend(
        method: &str,
        path: &str,
        _headers: &[(String, String)],
        _graphql: Option<runtara_agent_kit::Graphql>,
    ) -> bool {
        is_read(method, path)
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

/// Only `GET` requests are pure reads in PrestaShop's Admin API.
pub fn is_read(method: &str, _path: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
}

/// A request that got no response (a network error, timeout, or host transport
/// limit such as `HTTP_TOO_LARGE`). Only reads are transient; writes may
/// already have been applied.
pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    let message = format!("{prefix} {method} {path} failed: {cause}");
    if cause.contains("HTTP_TOO_LARGE") {
        if is_read(method, path) {
            return AgentError::permanent(
                format!("{prefix}_RESPONSE_TOO_LARGE"),
                format!("{message}. Reduce `limit` to request fewer records per page"),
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

/// A non-read request that got no answer, a 5xx, or an unreadable response:
/// PrestaShop may or may not have carried it out. Permanent so durable retries
/// never duplicate writes.
pub fn outcome_unknown(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!(
            "{message}. PrestaShop may have applied the change; check the store before retrying"
        ),
    )
}

/// Extracts a concise message from a PrestaShop / API Platform error body,
/// dropping Symfony debug stack traces.
///
/// Handles:
/// - Symfony / API Platform validation envelopes (`violations: [{propertyPath, message}]`)
/// - RFC 7807 / Symfony Problem Details (`detail` / `title` / `message`)
/// - OAuth2 token errors (`error`, `error_description`, `hint`)
pub fn prestashop_error_message(body: &[u8]) -> Option<String> {
    let body: Value = serde_json::from_slice(body).ok()?;
    let obj = body.as_object()?;

    if let Some(violations) = obj.get("violations").and_then(Value::as_array) {
        let parts: Vec<String> = violations
            .iter()
            .filter_map(|v| {
                let msg = v.get("message").and_then(Value::as_str)?.trim();
                if msg.is_empty() {
                    return None;
                }
                match v
                    .get("propertyPath")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                {
                    Some(path) => Some(format!("{path}: {msg}")),
                    None => Some(msg.to_string()),
                }
            })
            .collect();
        if !parts.is_empty() {
            return Some(parts.join("; "));
        }
    }

    if let Some(detail) = ["detail", "message", "error_description"]
        .iter()
        .find_map(|key| {
            obj.get(*key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
    {
        if let Some(hint) = obj
            .get("hint")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != detail)
        {
            return Some(format!("{detail} ({hint})"));
        }
        return Some(detail.to_string());
    }

    if let Some(title) = ["title", "error"].iter().find_map(|key| {
        obj.get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }) {
        return Some(title.to_string());
    }

    None
}

/// An error answered by the host outbound proxy rather than PrestaShop itself:
/// its JSON body carries `code` + string `error` without RFC 7807 `detail`/`title`.
fn proxy_error(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Option<AgentError> {
    let body: Value = serde_json::from_slice(&response.body).ok()?;
    if body.get("detail").is_some()
        || body.get("title").is_some()
        || !body.get("error").is_some_and(Value::is_string)
    {
        return None;
    }
    let status = response.status;
    let said = body["error"].as_str().unwrap_or_default().trim();
    let message = format_http_message(prefix, status, path, said);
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
                        "{message}. PrestaShop refused the API client credentials or requested scopes; check Client ID, Client Secret, and Scope in Advanced Parameters > Admin API"
                    ),
                )
            } else {
                AgentError::transient(
                    format!("{prefix}_AUTH_UNAVAILABLE"),
                    format!(
                        "{message}. Could not mint an access token from /admin-api/access_token, so nothing was sent to the endpoint"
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
            format!("{message}. Reduce `limit` to request fewer records per page"),
        ),
        _ => return None,
    };
    Some(
        err.with_attr("status_code", status.to_string())
            .with_attr("path", path),
    )
}

fn format_http_message(prefix: &str, status: u16, path: &str, detail: &str) -> String {
    let detail = detail.trim();
    if detail.is_empty() {
        format!("{prefix} HTTP {status} at {path}")
    } else {
        format!("{prefix} HTTP {status} at {path}: {detail}")
    }
}

/// Turns an HTTP response into the capability's typed output.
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
        let body: String = prestashop_error_message(&response.body)
            .unwrap_or_else(|| String::from_utf8_lossy(&response.body).trim().to_string())
            .chars()
            .take(ERROR_BODY_LIMIT)
            .collect();
        let message = format_http_message(prefix, status, path, &body);
        let err = match status {
            429 => AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
                .with_retry_after_ms(retry_after_ms(&response.headers)),
            500..=599 if is_read(method, path) => {
                AgentError::transient(format!("{prefix}_UPSTREAM_ERROR"), message)
            }
            500..=599 => outcome_unknown(prefix, message),
            401 => AgentError::permanent(
                format!("{prefix}_UNAUTHORIZED"),
                format!(
                    "{message}. Check the API client credentials in Advanced Parameters > Admin API"
                ),
            ),
            403 => AgentError::permanent(
                format!("{prefix}_FORBIDDEN"),
                format!(
                    "{message}. The API client or connection Scope does not grant permission for this endpoint"
                ),
            ),
            404 => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message),
            _ => AgentError::permanent(format!("{prefix}_REQUEST_FAILED"), message),
        };
        return Err(err
            .with_attr("status_code", status.to_string())
            .with_attr("path", path));
    }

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

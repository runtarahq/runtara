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
//!   already-applied mutations.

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
    ignore_if_keys: &["detail", "title"],
    auth_permanent: "PrestaShop refused the API client credentials or requested scopes; check Client ID, Client Secret, and Scope in Advanced Parameters > Admin API",
    auth_transient: "Could not mint an access token from /admin-api/access_token, so nothing was sent to the endpoint",
};

pub struct PrestaShop;
pub type Request = runtara_agent_kit::Request<PrestaShop>;

impl Protocol for PrestaShop {
    const INDEXED_QUERY_LISTS: bool = true;
    const EMPTY_2XX: Empty2xx = Empty2xx::NullOrArray;
    const RESPONSE_TOO_LARGE_HINT: Option<&'static str> =
        Some("Reduce `limit` to request fewer records per page");

    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (a product created, an order status changed, stock updated); check before sending it again"
    }

    fn format_error_body(_status: u16, body: &[u8]) -> String {
        prestashop_error_message(body)
            .unwrap_or_else(|| String::from_utf8_lossy(body).trim().to_string())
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
        if matches!(status, 401 | 403 | 404) {
            let body = Self::format_error_body(status, &response.body);
            let message = format_http_message(prefix, status, path, &body);
            let err = match status {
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
                _ => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message),
            };
            return err
                .with_attr("status_code", status.to_string())
                .with_attr("path", path);
        }
        default_decode_error::<Self>(response, method, path, prefix, resendable)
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
    runtara_agent_kit::network_error::<PrestaShop>(
        method,
        path,
        prefix,
        cause,
        is_read(method, path),
    )
}

/// Turns an HTTP response into the capability's typed output.
pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    PrestaShop::decode(response, method, path, prefix, is_read(method, path))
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

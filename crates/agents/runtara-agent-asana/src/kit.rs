// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Request builder and error mapping shared by generated Asana REST API v1
//! capabilities.
//!
//! Requests go through `runtara-http` with the step's connection ID so the host
//! resolves credentials (`Authorization: Bearer <token>`, via either
//! `asana_access_token` or `asana_oauth`) and pins `https://app.asana.com`; the
//! component never sees any token or client secret.
//!
//! Asana REST API v1 quirks handled here:
//!
//! - Request bodies for `POST`/`PUT` wrap fields inside `{"data": {...}}` via
//!   [`Body::envelope`].
//! - Error responses return `{"errors": [{"message", "help", "phrase"}]}` (and
//!   may include a numeric `retry_after` field on HTTP `429` alongside the
//!   `Retry-After` header).
//! - HTTP `401` maps to `ASANA_UNAUTHORIZED`, HTTP `402` to
//!   `ASANA_PAYMENT_REQUIRED` (for paid-tier endpoints like workspace task
//!   search on Free workspaces), HTTP `403` to `ASANA_FORBIDDEN`, HTTP `404`
//!   to `ASANA_NOT_FOUND`, and HTTP `429` to transient `ASANA_RATE_LIMITED`.
//! - All writes (`POST`, `PUT`, `DELETE`) fail as permanent
//!   `ASANA_OUTCOME_UNKNOWN` on timeouts, network errors, 5xx, or unreadable
//!   2xx bodies so durable retries never duplicate tasks, projects, sections,
//!   comments, or tags.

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
    auth_permanent: "Check the Asana access token or re-authorize the OAuth connection",
    auth_transient: "Credentials could not be resolved, so nothing was sent to Asana",
};

pub struct Asana;
pub type Request = runtara_agent_kit::Request<Asana>;

impl Protocol for Asana {
    const EMPTY_2XX: Empty2xx = Empty2xx::NullOrObjectOrArray;
    const RESPONSE_TOO_LARGE_HINT: Option<&'static str> =
        Some("Ask for fewer entries (`limit`) or narrower `opt_fields`");

    fn outcome_unknown_hint() -> &'static str {
        "Asana may have already accepted the request (for example created a task, project, or comment); verify state before retrying"
    }

    fn format_error_body(_status: u16, body: &[u8]) -> String {
        parse_asana_errors(body)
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
        let detail = parse_asana_errors(&response.body);
        let mut err = if matches!(status, 401 | 402 | 403 | 404 | 409 | 429) {
            let body_text: String = detail
                .as_ref()
                .map(|d| d.summary.clone())
                .unwrap_or_else(|| String::from_utf8_lossy(&response.body).trim().to_owned())
                .chars()
                .take(ERROR_BODY_LIMIT)
                .collect();
            let message = format_http_message(prefix, status, path, &body_text);
            let err = match status {
                429 => AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
                    .with_retry_after_ms(
                        retry_after_ms(&response.headers)
                            .or_else(|| detail.as_ref().and_then(|d| d.retry_after_ms)),
                    ),
                401 => AgentError::permanent(
                    format!("{prefix}_UNAUTHORIZED"),
                    format!(
                        "{message}. Check that the Asana access token is valid or re-authorize the OAuth connection"
                    ),
                ),
                402 => AgentError::permanent(
                    format!("{prefix}_PAYMENT_REQUIRED"),
                    format!(
                        "{message}. This Asana operation (such as workspace task search) requires a paid Asana plan"
                    ),
                ),
                403 => AgentError::permanent(
                    format!("{prefix}_FORBIDDEN"),
                    format!(
                        "{message}. The Asana token or OAuth scopes do not permit this operation on the requested resource"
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
        if let Some(phrase) = detail.and_then(|d| d.phrase) {
            err = err.with_attr("asana_phrase", phrase);
        }
        err
    }
}

/// Whether this Asana request only reads state and is safe to retry on
/// network errors or 5xx responses.
pub fn is_read(method: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
}

/// A request that got no HTTP response (a network error, timeout, or host
/// transport limit such as `HTTP_TOO_LARGE`). Only reads are retried; writes
/// fail as permanent `OUTCOME_UNKNOWN`.
pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    runtara_agent_kit::network_error::<Asana>(method, path, prefix, cause, is_read(method))
}

/// Maps a non-2xx HTTP response from either the host proxy or Asana into an
/// [`AgentError`].
pub fn decode_error(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> AgentError {
    Asana::decode_error(response, method, path, prefix, is_read(method))
}

/// Decodes an Asana HTTP response into the capability's output type.
pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    Asana::decode(response, method, path, prefix, is_read(method))
}

/// Structured details parsed from an Asana JSON error response.
#[derive(Debug, Default)]
pub struct AsanaErrorDetail {
    pub summary: String,
    pub phrase: Option<String>,
    pub retry_after_ms: Option<u64>,
}

/// Extracts human-readable error details from Asana JSON error bodies:
///
/// - Standard Asana envelope:
///   `{"errors": [{"message": "...", "help": "...", "phrase": "..."}], "retry_after": 30}`
/// - Singular error envelope (for example OAuth or gateway errors):
///   `{"error": "...", "error_description": "..."}` or `{"message": "..."}`
///
/// Returns `None` for non-JSON or unrecognized bodies.
pub fn parse_asana_errors(body: &[u8]) -> Option<AsanaErrorDetail> {
    let parsed: Value = serde_json::from_slice(body).ok()?;
    let retry_after_ms = parsed
        .get("retry_after")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_f64().filter(|n| *n >= 0.0).map(|n| n.ceil() as u64))
        })
        .map(|seconds| seconds.saturating_mul(1000));

    if let Some(errors) = parsed.get("errors").and_then(Value::as_array) {
        let mut parts = Vec::new();
        let mut phrase = None;
        for entry in errors {
            let msg = entry
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|m| !m.is_empty());
            let entry_phrase = entry
                .get("phrase")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|p| !p.is_empty());
            if let Some(p) = entry_phrase
                && phrase.is_none()
            {
                phrase = Some(p.to_string());
            }
            if let Some(m) = msg {
                parts.push(m.to_string());
            }
        }
        if !parts.is_empty() {
            return Some(AsanaErrorDetail {
                summary: parts.join("; "),
                phrase,
                retry_after_ms,
            });
        }
    }

    let message = parsed
        .get("error_description")
        .or_else(|| parsed.get("message"))
        .or_else(|| parsed.get("error"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some(AsanaErrorDetail {
        summary: message.to_string(),
        phrase: None,
        retry_after_ms,
    })
}

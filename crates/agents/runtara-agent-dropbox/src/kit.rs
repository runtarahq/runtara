// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Request builder, Dropbox header encoding, and error mapping shared by
//! generated RPC capabilities and hand-written content capabilities.
//!
//! Every request goes through `runtara-http` with the step's connection ID so
//! the host resolves credentials and destination (`https://api.dropboxapi.com`
//! by default, or `https://content.dropboxapi.com` via `.endpoint("content")`).
//!
//! Dropbox API v2 uses `POST` for every RPC and content endpoint, including
//! reads. [`is_read`] names the read paths explicitly so transient timeouts or
//! 5xx answers are retried only on safe reads, while ambiguous writes fail as
//! permanent `DROPBOX_OUTCOME_UNKNOWN`.
//!
//! Dropbox domain errors (not found, conflicts, invalid paths) return HTTP 409
//! with `{"error_summary": "...", "error": {".tag": ...}}`; [`decode_error`]
//! maps those to semantic codes while first distinguishing host-proxy errors
//! (token failures, missing connection, oversized response).

pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, ParamValue, Protocol, RawConnection, encode_path, header,
    is_json, nullable, require_connection, retry_after_ms_float as retry_after_ms,
};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashMap;

pub const CONTENT_TIMEOUT_MS: u64 = 60_000;
pub const MAX_CONTENT_TIMEOUT_MS: u64 = 120_000;

/// Serializes a JSON value for Dropbox's `Dropbox-API-Arg` HTTP header.
///
/// Dropbox requires HTTP header JSON to be strict ASCII: every character at or
/// above `0x7F` must be escaped as `\uXXXX` (with UTF-16 surrogate pairs for
/// code points above `U+FFFF`).
pub fn encode_dropbox_api_arg(value: &Value, prefix: &str) -> Result<String, AgentError> {
    let raw = serde_json::to_string(value)
        .map_err(|e| AgentError::permanent(format!("{prefix}_INVALID_REQUEST"), e.to_string()))?;
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        let code = ch as u32;
        if code < 0x7f {
            out.push(ch);
        } else if code <= 0xffff {
            out.push_str(&format!("\\u{code:04x}"));
        } else {
            let mut buf = [0u16; 2];
            for unit in ch.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    Ok(out)
}

pub struct Dropbox;
pub type Request = runtara_agent_kit::Request<Dropbox>;

impl Protocol for Dropbox {
    const ACCEPT_JSON: bool = false;
    const EXPLODE_QUERY_LISTS: bool = true;

    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (a file uploaded, moved, deleted, or shared); check before sending it again"
    }

    fn endpoint_timeout_ms(_endpoint: &str) -> Option<u64> {
        Some(CONTENT_TIMEOUT_MS)
    }

    fn can_resend(
        method: &str,
        path: &str,
        _headers: &[(String, String)],
        _graphql: Option<runtara_agent_kit::Graphql>,
    ) -> bool {
        is_read(method, path)
    }

    fn retry_after_ms(headers: &HashMap<String, String>) -> Option<u64> {
        retry_after_ms(headers)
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

/// Dropbox read endpoints (all sent as `POST` in API v2).
const READ_PATHS: &[&str] = &[
    "/2/files/list_folder",
    "/2/files/list_folder/continue",
    "/2/files/get_metadata",
    "/2/files/search_v2",
    "/2/files/search/continue_v2",
    "/2/files/list_revisions",
    "/2/files/get_temporary_link",
    "/2/files/save_url/check_job_status",
    "/2/files/download",
    "/2/sharing/list_shared_links",
    "/2/users/get_current_account",
    "/2/users/get_space_usage",
];

/// Whether this Dropbox request only reads state and is safe to retry on
/// network errors or 5xx responses.
pub fn is_read(method: &str, path: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
        || (method.eq_ignore_ascii_case("POST") && READ_PATHS.contains(&path))
}

/// A request that got no HTTP response (a network error, timeout, or host
/// transport limit such as `HTTP_TOO_LARGE`). Only reads are retried on
/// transient transport failures; size-limit rejections are always permanent,
/// and ambiguous writes fail as permanent `OUTCOME_UNKNOWN`.
pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    let message = format!("{prefix} {method} {path} failed: {cause}");
    if cause.contains("HTTP_TOO_LARGE") {
        if is_read(method, path) {
            return AgentError::permanent(
                format!("{prefix}_RESPONSE_TOO_LARGE"),
                format!(
                    "{message}. Ask for fewer entries (`limit`) or use `get-temporary-link` for \
                     large files"
                ),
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
/// Permanent so durable retries do not duplicate uploads, copies, or folders.
pub fn outcome_unknown(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!(
            "{message}. Dropbox may have already carried it out; inspect the target path before \
             retrying"
        ),
    )
}

/// An error the host outbound proxy returned itself, not Dropbox.
///
/// The proxy envelope carries string `error` and string `code` (whereas Dropbox
/// 409 JSON errors carry an object `error` and string `error_summary`).
fn proxy_error(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Option<AgentError> {
    let body: Value = serde_json::from_slice(&response.body).ok()?;
    if body.get("error_summary").is_some() || !body.get("error").is_some_and(Value::is_string) {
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
                        "{message}. Dropbox rejected the connection's authorization — authorize \
                         the connection again"
                    ),
                )
            } else {
                AgentError::transient(
                    format!("{prefix}_AUTH_UNAVAILABLE"),
                    format!(
                        "{message}. No access token could be obtained, so nothing was sent to \
                         Dropbox"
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
            format!(
                "{message}. Ask for fewer entries (`limit`) or use `get-temporary-link` for large \
                 files"
            ),
        ),
        _ => return None,
    };
    Some(
        err.with_attr("status_code", status.to_string())
            .with_attr("path", path),
    )
}

/// Structured fields extracted from a Dropbox error JSON response.
#[derive(Debug, Default)]
struct DropboxErrorDetail {
    summary: Option<String>,
    user_message: Option<String>,
    retry_after_secs: Option<u64>,
    required_scope: Option<String>,
}

fn parse_dropbox_error(body: &[u8]) -> Option<DropboxErrorDetail> {
    let parsed: Value = serde_json::from_slice(body).ok()?;
    let summary = parsed
        .get("error_summary")
        .and_then(Value::as_str)
        .map(str::to_string);
    let user_message = parsed
        .pointer("/user_message/text")
        .and_then(Value::as_str)
        .map(str::to_string);
    let retry_after_secs = parsed
        .pointer("/error/retry_after")
        .and_then(Value::as_u64)
        .or_else(|| parsed.get("retry_after").and_then(Value::as_u64));
    let required_scope = parsed
        .pointer("/error/required_scope")
        .or_else(|| parsed.pointer("/error/missing_scope/required_scope"))
        .and_then(Value::as_str)
        .map(str::to_string);
    if summary.is_none()
        && user_message.is_none()
        && retry_after_secs.is_none()
        && required_scope.is_none()
    {
        return None;
    }
    Some(DropboxErrorDetail {
        summary,
        user_message,
        retry_after_secs,
        required_scope,
    })
}

fn summary_has_segment(summary: &str, segment: &str) -> bool {
    summary
        .split('/')
        .any(|part| part.eq_ignore_ascii_case(segment))
}

/// Maps a non-2xx HTTP response from either the host proxy or Dropbox into an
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
    let detail = parse_dropbox_error(&response.body);
    let summary = detail.as_ref().and_then(|d| d.summary.as_deref());
    let required_scope = detail.as_ref().and_then(|d| d.required_scope.as_deref());
    let retry_ms = retry_after_ms(&response.headers).or_else(|| {
        detail
            .as_ref()
            .and_then(|d| d.retry_after_secs)
            .map(|secs| secs.saturating_mul(1000))
    });

    let body_text: String = match &detail {
        Some(d) => match (&d.summary, &d.user_message) {
            (Some(s), Some(u)) => format!("{s}: {u}"),
            (Some(s), None) => s.clone(),
            (None, Some(u)) => u.clone(),
            (None, None) => String::from_utf8_lossy(&response.body).into_owned(),
        },
        None => String::from_utf8_lossy(&response.body).into_owned(),
    }
    .chars()
    .take(ERROR_BODY_LIMIT)
    .collect();

    let message = format!("{prefix} HTTP {status} at {path}: {body_text}");
    let mut err = match status {
        429 => AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
            .with_retry_after_ms(retry_ms),
        500..=599 if is_read(method, path) => {
            AgentError::transient(format!("{prefix}_UPSTREAM_ERROR"), message)
        }
        500..=599 => outcome_unknown(prefix, message),
        // Dropbox reports missing OAuth scopes on HTTP 401 (`AuthError.missing_scope`),
        // not 403. Surface them as FORBIDDEN with the required scope name so workflows
        // and users know to update app permissions/scopes rather than merely re-authing.
        401 if summary.is_some_and(|s| summary_has_segment(s, "missing_scope"))
            || required_scope.is_some() =>
        {
            let hint = match required_scope {
                Some(scope) => format!(
                    "Required Dropbox scope `{scope}` is missing — enable `{scope}` on your \
                     Dropbox app's Permissions tab, include it in the connection's Scopes field, \
                     and re-authorize the connection"
                ),
                None => "Required Dropbox scope is missing — enable the needed scope on your \
                         Dropbox app's Permissions tab, include it in the connection's Scopes \
                         field, and re-authorize the connection"
                    .to_string(),
            };
            AgentError::permanent(format!("{prefix}_FORBIDDEN"), format!("{message}. {hint}"))
        }
        401 => AgentError::permanent(
            format!("{prefix}_UNAUTHORIZED"),
            format!("{message}. Check or re-authorize the Dropbox connection in the console"),
        ),
        403 => AgentError::permanent(
            format!("{prefix}_FORBIDDEN"),
            format!(
                "{message}. Dropbox denied access to this resource — check account permissions or \
                 team policies"
            ),
        ),
        409 => match summary {
            Some(s)
                if summary_has_segment(s, "too_many_write_operations")
                    || summary_has_segment(s, "too_many_requests") =>
            {
                AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
                    .with_retry_after_ms(retry_ms)
            }
            Some(s)
                if summary_has_segment(s, "not_found")
                    || summary_has_segment(s, "shared_link_not_found") =>
            {
                AgentError::permanent(format!("{prefix}_NOT_FOUND"), message)
            }
            Some(s)
                if summary_has_segment(s, "conflict")
                    || summary_has_segment(s, "shared_link_already_exists") =>
            {
                AgentError::permanent(format!("{prefix}_CONFLICT"), message)
            }
            Some(s) if summary_has_segment(s, "insufficient_space") => {
                AgentError::permanent(format!("{prefix}_INSUFFICIENT_SPACE"), message)
            }
            Some(s) if summary_has_segment(s, "malformed_path") => {
                AgentError::permanent(format!("{prefix}_INVALID_PATH"), message)
            }
            _ => AgentError::permanent(format!("{prefix}_REQUEST_FAILED"), message),
        },
        _ => AgentError::permanent(format!("{prefix}_REQUEST_FAILED"), message),
    };

    if let Some(s) = summary {
        err = err.with_attr("error_summary", s);
    }
    if let Some(scope) = required_scope {
        err = err.with_attr("required_scope", scope);
    }
    err.with_attr("status_code", status.to_string())
        .with_attr("path", path)
}

/// Decodes a 2xx Dropbox JSON response (or empty/`null` response).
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
            return AgentError::permanent(format!("{prefix}_INVALID_RESPONSE"), message);
        }
        outcome_unknown(prefix, message)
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

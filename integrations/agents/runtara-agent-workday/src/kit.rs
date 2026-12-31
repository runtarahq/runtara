// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Request builder and error mapping shared by Workday capabilities.
//!
//! Requests go through `runtara-http` with the step's connection ID so the host
//! resolves OAuth 2.0 tokens through `seal` and pins requests to the regional
//! Workday Cloud Platform API Gateway (`https://api.<region>.wcp.workday.com`);
//! the component never sees any secret.
//!
//! Workday API quirks handled here:
//!
//! - `POST /wql/v1/data` is a read-only WQL query and is safe to retry on
//!   timeouts or 5xx responses (see [`is_read`]). All other mutating requests
//!   fail as permanent `WORKDAY_OUTCOME_UNKNOWN` on ambiguous failures so
//!   durable retries never duplicate expense reports, requisitions, or
//!   business process approvals/denials.
//! - Workday error code `S38` (*Post Update Transaction Timeout*, typically
//!   HTTP 504) indicates that the underlying update succeeded before the
//!   gateway timed out; it always maps to permanent `WORKDAY_OUTCOME_UNKNOWN`.
//! - Workday REST errors follow `{"error": "...", "errors": [{"error": "...",
//!   "code": "S21", "field": "...", "path": "...", "severity": "Critical"}]}`
//!   or `{"error": "...", "code": "..."}`. HTTP 401 maps to
//!   `WORKDAY_UNAUTHORIZED`, 403 to `WORKDAY_FORBIDDEN`, 404 to
//!   `WORKDAY_NOT_FOUND`, and 429 to transient `WORKDAY_RATE_LIMITED`.
//! - Array query parameters are repeated (`style: form`, `explode: true`).

pub use runtara_agent_kit::{
    AgentError, Body, DEFAULT_TIMEOUT_MS as TIMEOUT_MS, ERROR_BODY_LIMIT, ParamValue, Protocol,
    RawConnection, default_retry_after_ms as retry_after_ms, encode_path, header, is_json,
    nullable, require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub struct Workday;
pub type Request = runtara_agent_kit::Request<Workday>;

impl Protocol for Workday {
    const EXPLODE_QUERY_LISTS: bool = true;

    fn outcome_unknown_hint() -> &'static str {
        "Workday may have already carried out the operation (such as creating a requisition or expense report, or acting on a business process step); check state in Workday before retrying"
    }

    fn check_path(method: &str, path: &str, prefix: &str) -> Result<(), AgentError> {
        runtara_agent_kit::check_path(method, path, prefix)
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

/// Whether this Workday request only reads state and is safe to retry on
/// network errors or 5xx responses.
pub fn is_read(method: &str, path: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
        || (method.eq_ignore_ascii_case("POST") && path == "/wql/v1/data")
}

/// A write (or Workday `S38` post-update timeout) whose outcome is unknown.
/// Permanent so durable retries never duplicate mutations in Workday.
pub fn outcome_unknown(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!("{message}. {}", Workday::outcome_unknown_hint()),
    )
}

/// Structured details parsed from a Workday JSON error response.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct WorkdayErrorDetail {
    pub summary: String,
    pub first_code: Option<String>,
    pub first_field: Option<String>,
    /// True if the top-level code or any entry in `errors[]` is Workday's `S38`
    /// (*Post Update Transaction Timeout*), meaning the mutation may already
    /// have committed.
    pub has_post_update_timeout: bool,
}

fn is_s38(code: Option<&str>) -> bool {
    code.is_some_and(|c| c.eq_ignore_ascii_case("S38"))
}

/// Extracts human-readable error details from Workday REST JSON error payloads:
///
/// - `{"error": "...", "errors": [{"error": "...", "code": "S21", "field": "...", "path": "..."}]}`
/// - `{"error": "...", "code": "S21"}`
/// - OAuth/gateway `{"error": "...", "error_description": "..."}`
pub fn parse_workday_errors(body: &[u8]) -> Option<WorkdayErrorDetail> {
    let parsed: Value = serde_json::from_slice(body).ok()?;
    let top_error = parsed
        .get("error")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let top_code = parsed
        .get("code")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let top_field = parsed
        .get("field")
        .or_else(|| parsed.get("path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut has_post_update_timeout = is_s38(top_code);

    if let Some(errors) = parsed.get("errors").and_then(Value::as_array) {
        let mut parts = Vec::new();
        let mut first_code = top_code.map(str::to_owned);
        let mut first_field = top_field.map(str::to_owned);
        for entry in errors {
            let msg = entry
                .get("error")
                .or_else(|| entry.get("message"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let code = entry
                .get("code")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let field = entry
                .get("field")
                .or_else(|| entry.get("path"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if is_s38(code) {
                has_post_update_timeout = true;
            }
            if first_code.is_none()
                && let Some(c) = code
            {
                first_code = Some(c.to_string());
            }
            if first_field.is_none()
                && let Some(f) = field
            {
                first_field = Some(f.to_string());
            }
            let Some(msg) = msg else {
                continue;
            };
            let formatted = match (code, field) {
                (Some(c), Some(f)) => format!("[{c}] {f}: {msg}"),
                (Some(c), None) => format!("[{c}] {msg}"),
                (None, Some(f)) => format!("{f}: {msg}"),
                (None, None) => msg.to_string(),
            };
            parts.push(formatted);
        }
        if !parts.is_empty() {
            let summary = match top_error {
                Some(top) if !parts.iter().any(|p| p.contains(top)) => {
                    format!("{top}: {}", parts.join("; "))
                }
                _ => parts.join("; "),
            };
            return Some(WorkdayErrorDetail {
                summary,
                first_code,
                first_field,
                has_post_update_timeout,
            });
        }
    }

    let oauth_desc = parsed
        .get("error_description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let alt_message = parsed
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match (top_error, oauth_desc, alt_message, top_code) {
        (Some(err), Some(d), _, _) if !d.eq_ignore_ascii_case(err) => Some(WorkdayErrorDetail {
            summary: format!("{err}: {d}"),
            first_code: top_code.or(Some(err)).map(str::to_owned),
            first_field: top_field.map(str::to_owned),
            has_post_update_timeout: has_post_update_timeout || is_s38(Some(err)),
        }),
        (Some(err), None, Some(d), _) if !d.eq_ignore_ascii_case(err) => Some(WorkdayErrorDetail {
            summary: format!("{err}: {d}"),
            first_code: top_code.map(str::to_owned),
            first_field: top_field.map(str::to_owned),
            has_post_update_timeout,
        }),
        (Some(err), _, _, Some(code)) => Some(WorkdayErrorDetail {
            summary: format!("[{code}] {err}"),
            first_code: Some(code.to_string()),
            first_field: top_field.map(str::to_owned),
            has_post_update_timeout,
        }),
        (Some(err), _, _, None) => Some(WorkdayErrorDetail {
            summary: err.to_string(),
            first_code: None,
            first_field: top_field.map(str::to_owned),
            has_post_update_timeout,
        }),
        (None, Some(d), _, code) | (None, None, Some(d), code) => Some(WorkdayErrorDetail {
            summary: d.to_string(),
            first_code: code.map(str::to_owned),
            first_field: top_field.map(str::to_owned),
            has_post_update_timeout,
        }),
        (None, None, None, _) => None,
    }
}

/// An error returned by Runtara's outbound proxy itself (never Workday).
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
                        "{message}. Re-authorize the Workday OAuth 2.0 connection and verify the \
                         configured Region matches your Workday Developer Site Profile"
                    ),
                )
            } else {
                AgentError::transient(
                    format!("{prefix}_AUTH_UNAVAILABLE"),
                    format!(
                        "{message}. Credentials could not be resolved, so nothing was sent to \
                         Workday"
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
            format!("{message}. Ask for fewer entries (`limit`)"),
        ),
        _ => return None,
    };
    Some(
        err.with_attr("status_code", status.to_string())
            .with_attr("path", path),
    )
}

/// Maps a non-2xx HTTP response from either the host proxy or Workday into an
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
    let detail = parse_workday_errors(&response.body);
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

    // Workday error code S38 (Post Update Transaction Timeout) means the
    // update succeeded before the gateway timed out; never retry automatically.
    let is_post_update_timeout = detail.as_ref().is_some_and(|d| d.has_post_update_timeout);

    let mut err = if is_post_update_timeout {
        outcome_unknown(prefix, message)
    } else {
        match status {
            429 => AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
                .with_retry_after_ms(retry_after_ms(&response.headers)),
            500..=599 if is_read(method, path) => {
                AgentError::transient(format!("{prefix}_UPSTREAM_ERROR"), message)
            }
            500..=599 => outcome_unknown(prefix, message),
            401 => AgentError::permanent(
                format!("{prefix}_UNAUTHORIZED"),
                format!(
                    "{message}. Re-authorize the Workday OAuth 2.0 connection and confirm the \
                     Region matches your Workday account's API Gateway"
                ),
            ),
            403 => AgentError::permanent(
                format!("{prefix}_FORBIDDEN"),
                format!(
                    "{message}. Ensure the Workday API Client has the required Functional Area \
                     scope enabled and the authorized Workday user has domain security access"
                ),
            ),
            404 => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message),
            _ => AgentError::permanent(format!("{prefix}_REQUEST_FAILED"), message),
        }
    };
    if let Some(ref d) = detail {
        if let Some(code) = &d.first_code {
            err = err.with_attr("vendor_code", code.clone());
        }
        if let Some(field) = &d.first_field {
            err = err.with_attr("error_field", field.clone());
        }
    }
    err.with_attr("status_code", status.to_string())
        .with_attr("path", path)
}

/// Decodes a Workday HTTP response into the capability's output type.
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

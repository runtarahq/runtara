// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Request builder and error mapping shared by Zapier capabilities.
//!
//! Requests go through `runtara-http` with the step's connection ID so the host
//! resolves OAuth2 client-credentials tokens through `seal` and pins requests
//! to `https://api.zapier.com`; the component never sees any secret.
//!
//! Zapier API quirks handled here:
//!
//! - `POST /tables/v2/tables/{table_id}/records/query` is a `POST` read and is
//!   safe to retry on timeouts or 5xx responses (see [`is_read`]). All other
//!   writes fail as permanent `ZAPIER_OUTCOME_UNKNOWN` on ambiguous failures so
//!   durable retries never duplicate action runs, table records, or trigger
//!   inbox leases.
//! - Errors follow JSON:API (`{"errors": [{"status", "code", "title", "detail",
//!   "source"}]}`) on the Actions, Tables, and Trigger Inbox APIs, or
//!   FastAPI/Pydantic `{"detail": ...}` / OAuth `{"error": ...}` envelopes.
//!   HTTP 401 maps to `ZAPIER_UNAUTHORIZED`, 402 to `ZAPIER_PAYMENT_REQUIRED`,
//!   403 to `ZAPIER_FORBIDDEN`, 404 to `ZAPIER_NOT_FOUND`, and 429 to
//!   transient `ZAPIER_RATE_LIMITED`.
//! - Empty 2xx responses (such as `204 No Content` on deletions and `202
//!   Accepted` while an action run is still in progress) decode as `null`, an
//!   empty object, or an empty array depending on `T`.

pub use runtara_agent_kit::{
    AgentError, Body, DEFAULT_TIMEOUT_MS as TIMEOUT_MS, ERROR_BODY_LIMIT, ParamValue, Protocol,
    RawConnection, default_retry_after_ms as retry_after_ms, encode_path, header, is_json,
    nullable, require_connection,
};
use runtara_agent_kit::{
    Empty2xx, ProxyErrorHints, decode_proxy_error, default_decode_error, format_http_message,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

const MAX_WAIT_SECONDS: u64 = 30;

const PROXY_HINTS: ProxyErrorHints = ProxyErrorHints {
    ignore_if_keys: &["errors"],
    auth_permanent: "Check the Zapier SDK Client ID and Client Secret configured on the connection",
    auth_transient: "Credentials could not be resolved, so nothing was sent to Zapier",
};

pub struct Zapier;
pub type Request = runtara_agent_kit::Request<Zapier>;

impl Protocol for Zapier {
    const EMPTY_2XX: Empty2xx = Empty2xx::NullOrObjectOrArray;
    const RESPONSE_TOO_LARGE_HINT: Option<&'static str> = Some("Ask for fewer entries (`limit`)");

    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (an action run, a record written, a Zap changed); check before sending it again"
    }

    fn request_timeout_ms(
        _method: &str,
        _path: &str,
        query: &[(String, String)],
        explicit: Option<u64>,
    ) -> u64 {
        if let Some(ms) = explicit {
            return ms;
        }
        let extra_secs = query
            .iter()
            .rev()
            .find(|(name, _)| name == "wait_seconds")
            .and_then(|(_, value)| value.trim().parse::<u64>().ok())
            .map(|secs| secs.min(MAX_WAIT_SECONDS))
            .unwrap_or(0);
        TIMEOUT_MS.saturating_add(extra_secs.saturating_mul(1_000))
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
        parse_zapier_errors(body)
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
        let detail = parse_zapier_errors(&response.body);
        let mut err = if matches!(status, 401..=404) {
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
                        "{message}. Check that the Zapier SDK client credentials are valid and have not \
                         been deleted"
                    ),
                ),
                402 => AgentError::permanent(
                    format!("{prefix}_PAYMENT_REQUIRED"),
                    format!("{message}. Check the Zapier account plan or monthly task limit"),
                ),
                403 => AgentError::permanent(
                    format!("{prefix}_FORBIDDEN"),
                    format!(
                        "{message}. The Zapier credentials lack permission or scope for this operation"
                    ),
                ),
                _ => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message),
            };
            err.with_attr("status_code", status.to_string())
                .with_attr("path", path)
        } else {
            default_decode_error::<Self>(response, method, path, prefix, resendable)
        };
        if let Some(ref d) = detail {
            if let Some(code) = &d.first_code {
                err = err.with_attr("vendor_code", code.clone());
            }
            if let Some(source) = &d.first_source {
                err = err.with_attr("error_source", source.clone());
            }
        }
        err
    }
}

/// Whether this Zapier request only reads state and is safe to retry on network
/// errors or 5xx responses.
pub fn is_read(method: &str, path: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
        || (method.eq_ignore_ascii_case("POST")
            && path
                .strip_prefix("/tables/v2/tables/")
                .and_then(|rest| rest.strip_suffix("/records/query"))
                .is_some_and(|table_id| !table_id.is_empty() && !table_id.contains('/')))
}

/// A request that got no HTTP response (a network error, timeout, or host
/// transport limit such as `HTTP_TOO_LARGE`). Only reads are retried; writes
/// fail as permanent `OUTCOME_UNKNOWN`.
pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    runtara_agent_kit::network_error::<Zapier>(method, path, prefix, cause, is_read(method, path))
}

/// Maps a non-2xx HTTP response from either the host proxy or Zapier into an
/// [`AgentError`].
pub fn decode_error(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> AgentError {
    Zapier::decode_error(response, method, path, prefix, is_read(method, path))
}

/// Decodes a Zapier HTTP response into the capability's output type.
pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    Zapier::decode(response, method, path, prefix, is_read(method, path))
}

/// Structured details parsed from a Zapier JSON error response.
#[derive(Debug, Default)]
pub struct ZapierErrorDetail {
    pub summary: String,
    pub first_code: Option<String>,
    pub first_source: Option<String>,
}

/// Extracts human-readable error details from Zapier JSON error responses:
///
/// - JSON:API `{"errors": [{"code", "title", "detail", "source": {"pointer"|"parameter"|"header"}}]}`
/// - FastAPI/Pydantic `{"detail": "..."}` or `{"detail": [{"loc": [...], "msg": "..."}]}`
/// - OAuth/simple `{"error": "...", "error_description": "..."}`
pub fn parse_zapier_errors(body: &[u8]) -> Option<ZapierErrorDetail> {
    let parsed: Value = serde_json::from_slice(body).ok()?;
    if let Some(errors) = parsed.get("errors").and_then(Value::as_array) {
        let mut parts = Vec::new();
        let mut first_code = None;
        let mut first_source = None;
        for entry in errors {
            let code = entry
                .get("code")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty());
            let title = entry
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty());
            let detail = entry
                .get("detail")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty());
            let message_field = entry
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty());
            let source = entry
                .get("source")
                .and_then(Value::as_object)
                .and_then(|s| {
                    ["pointer", "parameter", "header"]
                        .iter()
                        .find_map(|key| s.get(*key).and_then(Value::as_str))
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                });
            if first_code.is_none()
                && let Some(c) = code
            {
                first_code = Some(c.to_string());
            }
            if first_source.is_none()
                && let Some(src) = source
            {
                first_source = Some(src.to_string());
            }
            let text = match (title, detail.or(message_field)) {
                (Some(t), Some(d)) if !d.eq_ignore_ascii_case(t) => format!("{t}: {d}"),
                (_, Some(d)) => d.to_string(),
                (Some(t), None) => t.to_string(),
                (None, None) => continue,
            };
            if let Some(src) = source {
                parts.push(format!("{src}: {text}"));
            } else {
                parts.push(text);
            }
        }
        if !parts.is_empty() {
            return Some(ZapierErrorDetail {
                summary: parts.join("; "),
                first_code,
                first_source,
            });
        }
    }

    if let Some(detail) = parsed.get("detail") {
        if let Some(msg) = detail.as_str().map(str::trim).filter(|m| !m.is_empty()) {
            return Some(ZapierErrorDetail {
                summary: msg.to_string(),
                first_code: None,
                first_source: None,
            });
        }
        if let Some(items) = detail.as_array() {
            let mut parts = Vec::new();
            let mut first_source = None;
            for item in items {
                let Some(msg) = item
                    .get("msg")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                else {
                    continue;
                };
                let loc = item.get("loc").and_then(Value::as_array).map(|arr| {
                    arr.iter()
                        .filter_map(|seg| match seg {
                            Value::String(s) => Some(s.clone()),
                            Value::Number(n) => Some(n.to_string()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join(".")
                });
                if let Some(loc) = loc.filter(|l| !l.is_empty()) {
                    if first_source.is_none() {
                        first_source = Some(loc.clone());
                    }
                    parts.push(format!("{loc}: {msg}"));
                } else {
                    parts.push(msg.to_string());
                }
            }
            if !parts.is_empty() {
                return Some(ZapierErrorDetail {
                    summary: parts.join("; "),
                    first_code: None,
                    first_source,
                });
            }
        }
    }

    let err = parsed
        .get("error")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty());
    let desc = parsed
        .get("error_description")
        .or_else(|| parsed.get("message"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty());
    match (err, desc) {
        (Some(e), Some(d)) => Some(ZapierErrorDetail {
            summary: format!("{e}: {d}"),
            first_code: Some(e.to_string()),
            first_source: None,
        }),
        (Some(e), None) => Some(ZapierErrorDetail {
            summary: e.to_string(),
            first_code: Some(e.to_string()),
            first_source: None,
        }),
        (None, Some(d)) => Some(ZapierErrorDetail {
            summary: d.to_string(),
            first_code: None,
            first_source: None,
        }),
        (None, None) => None,
    }
}

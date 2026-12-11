// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request builder and error envelope generated capabilities call.
//!
//! Requests go through `runtara-http` with the step's connection id, so the
//! host resolves credentials and the destination (the business's account,
//! `https://api.freshbooks.com/accounting/account/<id>`); the component never
//! sees a secret.
//!
//! FreshBooks habits the spec does not state: an error answers
//! `{"response": {"errors": [{"errno", "field", "message", "object", "value"}]}}`
//! under a status of FreshBooks' choosing (404 for an unknown record, 422 for
//! a missing or invalid field, 413 for one too long, 400 for a body it cannot
//! read), which [`freshbooks_errors`] reads; and a list in the query repeats
//! its key with `[]` (`include[]=lines`, `search[invoiceids][]=1`): an indexed
//! key (`[0]`) is refused.

pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, ParamValue, Protocol, QueryObjectStyle, RawConnection,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use runtara_agent_kit::{
    Empty2xx, ProxyErrorHints, decode_proxy_error, default_decode_error, default_decode_success,
    format_http_message,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

/// FreshBooks' errnos for a record that does not exist: 1012 (unknown) and
/// 1011 (deleted, and so not to be used).
const NOT_FOUND_ERRNOS: [i64; 2] = [1012, 1011];

const PROXY_HINTS: ProxyErrorHints = ProxyErrorHints {
    ignore_if_keys: &["response"],
    auth_permanent: "FreshBooks no longer takes the connection's authorization (it was revoked, or the login and app were authorized again for another connection): authorize the connection again",
    auth_transient: "No access token could be had, so nothing was sent to FreshBooks",
};

pub struct FreshBooks;
pub type Request = runtara_agent_kit::Request<FreshBooks>;

impl Protocol for FreshBooks {
    const QUERY_OBJECT_STYLE: QueryObjectStyle = QueryObjectStyle::Unindexed;
    const EXPLODE_QUERY_LISTS: bool = true;
    const EMPTY_2XX: Empty2xx = Empty2xx::NullOrArray;
    const RESPONSE_TOO_LARGE_HINT: Option<&'static str> = Some("Ask for less: a lower `per_page`");

    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (an invoice created, a payment recorded, a client changed); check before sending it again"
    }

    fn format_error_body(_status: u16, body: &[u8]) -> String {
        let errors = serde_json::from_slice::<Value>(body)
            .ok()
            .map(|parsed| freshbooks_errors(&parsed))
            .unwrap_or_default();
        let said = if errors.is_empty() {
            String::from_utf8_lossy(body).into_owned()
        } else {
            errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ")
        };
        said.chars().take(ERROR_BODY_LIMIT).collect()
    }

    fn write_record_id(body: &[u8]) -> Option<(&'static str, String)> {
        let parsed: Value = serde_json::from_slice(body).ok()?;
        let result = parsed.pointer("/response/result")?.as_object()?;
        let [(_, record)] = result.iter().collect::<Vec<_>>()[..] else {
            return None;
        };
        let id = match record.get("id")? {
            Value::String(id) => id.clone(),
            Value::Number(id) => id.to_string(),
            _ => return None,
        };
        Some(("id", id))
    }

    fn decode_error(
        response: &runtara_http::HttpResponse,
        method: &str,
        path: &str,
        prefix: &str,
        resendable: bool,
    ) -> AgentError {
        if !(200..300).contains(&response.status)
            && let Some(err) = proxy_error(response, path, prefix, resendable)
        {
            return err;
        }
        let parsed = serde_json::from_slice::<Value>(&response.body).ok();
        let errors = parsed.as_ref().map(freshbooks_errors).unwrap_or_default();
        let status = response.status;
        let not_found = status == 404
            || errors.iter().any(|error| {
                error
                    .errno
                    .is_some_and(|errno| NOT_FOUND_ERRNOS.contains(&errno))
            });
        let mut err =
            if not_found || matches!(status, 200..=299 | 400 | 401 | 403 | 409 | 413 | 422) {
                let said: String = if errors.is_empty() {
                    String::from_utf8_lossy(&response.body).into_owned()
                } else {
                    errors
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join("; ")
                }
                .chars()
                .take(ERROR_BODY_LIMIT)
                .collect();
                let message = format_http_message(prefix, status, path, &said);
                let err = match status {
                    _ if not_found => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message),
                    409 => AgentError::transient(format!("{prefix}_CONFLICT"), message),
                    401 | 403 => AgentError::permanent(
                        format!("{prefix}_UNAUTHORIZED"),
                        format!(
                            "{message}. The connection's scopes may not cover this resource (the \
                         connection's Scopes, which the FreshBooks app must also have), or the \
                         FreshBooks login may not have access to it in this business"
                        ),
                    ),
                    _ => AgentError::permanent(format!("{prefix}_VALIDATION_FAILED"), message),
                };
                err.with_attr("status_code", status.to_string())
                    .with_attr("path", path)
            } else {
                default_decode_error::<Self>(response, method, path, prefix, resendable)
            };
        if let Some(first) = errors.first() {
            if let Some(field) = &first.field {
                err = err.with_attr("field", field.clone());
            }
            if let Some(errno) = first.errno {
                err = err.with_attr("errno", errno.to_string());
            }
        }
        err
    }

    fn decode_success<T: DeserializeOwned>(
        response: &runtara_http::HttpResponse,
        method: &str,
        path: &str,
        prefix: &str,
        resendable: bool,
    ) -> Result<T, AgentError> {
        if let Ok(parsed) = serde_json::from_slice::<Value>(&response.body)
            && !freshbooks_errors(&parsed).is_empty()
        {
            return Err(Self::decode_error(
                response, method, path, prefix, resendable,
            ));
        }
        default_decode_success::<Self, T>(response, method, path, prefix, resendable)
    }
}

/// A request that got no response (a network error or the timeout). Only a
/// read is worth retrying; anything else may have been carried out.
pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    runtara_agent_kit::network_error::<FreshBooks>(
        method,
        path,
        prefix,
        cause,
        method.eq_ignore_ascii_case("GET"),
    )
}

/// Turns a response into the capability's output.
pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    FreshBooks::decode(
        response,
        method,
        path,
        prefix,
        method.eq_ignore_ascii_case("GET"),
    )
}

/// One error FreshBooks listed in its answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FreshBooksError {
    pub errno: Option<i64>,
    pub field: Option<String>,
    pub message: String,
}

impl std::fmt::Display for FreshBooksError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)?;
        match (&self.field, self.errno) {
            (Some(field), Some(errno)) => write!(f, " (field {field}, errno {errno})"),
            (Some(field), None) => write!(f, " (field {field})"),
            (None, Some(errno)) => write!(f, " (errno {errno})"),
            (None, None) => Ok(()),
        }
    }
}

/// The errors a FreshBooks answer lists under `response.errors`; empty for a
/// body that lists none (an HTML page from a proxy, say, or a result).
pub fn freshbooks_errors(body: &Value) -> Vec<FreshBooksError> {
    body.pointer("/response/errors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|error| {
            let message = error.get("message")?.as_str()?.to_string();
            let field = error
                .get("field")
                .and_then(Value::as_str)
                .filter(|field| !field.is_empty())
                .map(str::to_string);
            Some(FreshBooksError {
                errno: error.get("errno").and_then(Value::as_i64),
                field,
                message,
            })
        })
        .collect()
}

/// An error the host's proxy answered itself, which FreshBooks never saw (but
/// for an answer too large to hand over): its code in `code`, or as `error`
/// (`{"error": "CONNECTION_BASE_URL_REQUIRED", …}`). `None` for anything
/// else, FreshBooks' own errors included.
fn proxy_error(
    response: &runtara_http::HttpResponse,
    path: &str,
    prefix: &str,
    resendable: bool,
) -> Option<AgentError> {
    if let Some(err) =
        decode_proxy_error::<FreshBooks>(response, path, prefix, resendable, &PROXY_HINTS)
    {
        return Some(err);
    }
    let body: Value = serde_json::from_slice(&response.body).ok()?;
    if body.get("response").is_some() {
        return None;
    }
    let code = body.get("code").and_then(Value::as_str).or_else(|| {
        body.get("error")
            .and_then(Value::as_str)
            .filter(|code| code.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'))
    })?;
    let status = response.status;
    let message = format_http_message(prefix, status, path, code);
    let err = match code {
        "CONNECTION_BASE_URL_REQUIRED"
        | "CONNECTION_BASE_URL_INVALID"
        | "CONNECTION_BASE_URL_NOT_HTTPS" => AgentError::permanent(
            format!("{prefix}_ACCOUNT_REQUIRED"),
            format!(
                "{message}. Nothing was sent to FreshBooks: the connection has no business \
                 account to send it to. Authorize the connection in the console (again, if it \
                 was authorized before)"
            ),
        ),
        "PATH_OUTSIDE_BASE" | "INVALID_REQUEST_URL" => AgentError::permanent(
            format!("{prefix}_INVALID_REQUEST"),
            format!("{message}. Nothing was sent to FreshBooks"),
        ),
        _ => return None,
    };
    Some(
        err.with_attr("status_code", status.to_string())
            .with_attr("path", path),
    )
}

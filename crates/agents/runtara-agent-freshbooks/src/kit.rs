// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request builder and error envelope generated capabilities call.
//!
//! Requests go through `runtara-http` with the step's connection id, so the
//! host resolves credentials and the destination (the business's account,
//! `https://api.freshbooks.com/accounting/account/<id>`); the component never
//! sees a secret. The error envelope and `RawConnection` mirror the shims
//! hand-written agents (e.g. `runtara-agent-stripe`) carry. Meant to move into
//! a crate shared by every generated agent.
//!
//! A request that is not a read is never reported as worth retrying when its
//! outcome is unknown: FreshBooks has no idempotency key, and creating an
//! invoice or a payment again after a timeout or a 5xx makes a second one.
//! Only a GET is sent again. A write whose answer cannot be read counts as
//! unknown too, because it was carried out. See [`outcome_unknown`].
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
use serde::de::DeserializeOwned;
use serde_json::Value;

pub struct FreshBooks;
pub type Request = runtara_agent_kit::Request<FreshBooks>;

impl Protocol for FreshBooks {
    const QUERY_OBJECT_STYLE: QueryObjectStyle = QueryObjectStyle::Unindexed;
    const EXPLODE_QUERY_LISTS: bool = true;

    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (an invoice created, a payment recorded, a client changed); check before sending it again"
    }

    fn can_resend(
        method: &str,
        _path: &str,
        _headers: &[(String, String)],
        _graphql: Option<runtara_agent_kit::Graphql>,
    ) -> bool {
        is_read(method)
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

/// A request that got no response (a network error or the timeout). Only a
/// read is worth retrying; anything else may have been carried out.
pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    let message = format!("{prefix} {method} {path} failed: {cause}");
    if is_read(method) {
        AgentError::transient(format!("{prefix}_NETWORK_ERROR"), message)
    } else {
        outcome_unknown(prefix, message)
    }
}

/// Every operation of this agent that changes nothing is a GET.
fn is_read(method: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
}

/// A request that is not a read and got no answer, or a 5xx: FreshBooks may
/// or may not have carried it out. Permanent, so the step is not sent again;
/// the workflow decides (look the invoice or the payment up) before retrying.
pub fn outcome_unknown(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!(
            "{message}. It may have been carried out (an invoice, a payment or a client \
             created or changed); check before sending it again"
        ),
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

/// FreshBooks' errnos for a record that does not exist: 1012 (unknown) and
/// 1011 (deleted, and so not to be used).
const NOT_FOUND_ERRNOS: [i64; 2] = [1012, 1011];

/// An error the host's proxy answered itself, which FreshBooks never saw (but
/// for an answer too large to hand over): its code in `code`, or as `error`
/// (`{"error": "CONNECTION_BASE_URL_REQUIRED", …}`). `None` for anything
/// else, FreshBooks' own errors included.
fn proxy_error(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Option<AgentError> {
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
    let message = format!("{prefix} HTTP {status} at {path}: {code}");
    let err = match code {
        // The connection has no business account (it was never authorized,
        // or its account lookup failed), so it has nowhere to send to.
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
        // No access token, so nothing was sent: FreshBooks refused the
        // connection's authorization (permanent), or could not be asked
        // (worth trying again, a write too).
        "CREDENTIAL_RESOLUTION_FAILED" => {
            if body
                .get("permanent")
                .and_then(Value::as_bool)
                .unwrap_or(true)
            {
                AgentError::permanent(
                    format!("{prefix}_UNAUTHORIZED"),
                    format!(
                        "{message}. FreshBooks no longer takes the connection's authorization \
                         (it was revoked, or the login and app were authorized again for another \
                         connection): authorize the connection again"
                    ),
                )
            } else {
                AgentError::transient(
                    format!("{prefix}_AUTH_UNAVAILABLE"),
                    format!(
                        "{message}. No access token could be had, so nothing was sent to \
                         FreshBooks"
                    ),
                )
            }
        }
        "CONNECTION_NOT_FOUND" => AgentError::permanent(
            format!("{prefix}_MISSING_CONNECTION"),
            format!("{message}. The step's connection does not exist"),
        ),
        "PATH_OUTSIDE_BASE" | "INVALID_REQUEST_URL" => AgentError::permanent(
            format!("{prefix}_INVALID_REQUEST"),
            format!("{message}. Nothing was sent to FreshBooks"),
        ),
        // FreshBooks answered, so a write was carried out.
        "RESPONSE_TOO_LARGE" if !is_read(method) => outcome_unknown(prefix, message),
        "RESPONSE_TOO_LARGE" => AgentError::permanent(
            format!("{prefix}_RESPONSE_TOO_LARGE"),
            format!("{message}. Ask for less: a lower `per_page`"),
        ),
        _ => return None,
    };
    Some(
        err.with_attr("status_code", status.to_string())
            .with_attr("path", path),
    )
}

/// Turns a response into the capability's output.
///
/// - An error the host's proxy answered itself ([`proxy_error`]) is told
///   apart from FreshBooks' first: mostly, nothing was sent to FreshBooks.
/// - A non-2xx status is an error, its message FreshBooks' errors
///   ([`freshbooks_errors`]) when the body lists them:
///   - 404, or an unknown or deleted record's errno, is `<PREFIX>_NOT_FOUND`;
///   - 400, 413 and 422 are `<PREFIX>_VALIDATION_FAILED` (FreshBooks read the
///     request and refused it), with the first error's `field` and `errno`;
///   - 401 and 403 are `<PREFIX>_UNAUTHORIZED`;
///   - 409 is transient: another request was changing the same record, so
///     FreshBooks did nothing and the request can be sent again;
///   - 429 is transient, as FreshBooks' rate limit refused the request;
///   - a 5xx is transient for a read and [`outcome_unknown`] otherwise;
///   - the rest are permanent.
/// - A 2xx answer that lists errors is `<PREFIX>_VALIDATION_FAILED` too:
///   FreshBooks refused the request.
/// - An empty 2xx body decodes as JSON `null`, so an operation without a
///   response body returns `Value::Null`.
/// - A 2xx body that is not JSON (text, binary) decodes as a JSON string of its
///   text, which suits operations whose output is `Value`.
pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    let status = response.status;
    if !(200..300).contains(&status)
        && let Some(err) = proxy_error(response, method, path, prefix)
    {
        return Err(err);
    }
    let parsed = serde_json::from_slice::<Value>(&response.body).ok();
    let errors = parsed.as_ref().map(freshbooks_errors).unwrap_or_default();
    if !(200..300).contains(&status) || !errors.is_empty() {
        let said: String = if errors.is_empty() {
            String::from_utf8_lossy(&response.body).into_owned()
        } else {
            errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ")
        };
        let said: String = said.chars().take(ERROR_BODY_LIMIT).collect();
        let message = format!("{prefix} HTTP {status} at {path}: {said}");
        let not_found = status == 404
            || errors.iter().any(|error| {
                error
                    .errno
                    .is_some_and(|errno| NOT_FOUND_ERRNOS.contains(&errno))
            });
        let err = match status {
            _ if not_found => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message),
            429 => AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
                .with_retry_after_ms(retry_after_ms(&response.headers)),
            409 => AgentError::transient(format!("{prefix}_CONFLICT"), message),
            500..=599 if is_read(method) => {
                AgentError::transient(format!("{prefix}_UPSTREAM_ERROR"), message)
            }
            500..=599 => outcome_unknown(prefix, message),
            401 | 403 => AgentError::permanent(
                format!("{prefix}_UNAUTHORIZED"),
                format!(
                    "{message}. The connection's scopes may not cover this resource (the \
                     connection's Scopes, which the FreshBooks app must also have), or the \
                     FreshBooks login may not have access to it in this business"
                ),
            ),
            200..=299 | 400 | 413 | 422 => {
                AgentError::permanent(format!("{prefix}_VALIDATION_FAILED"), message)
            }
            _ => AgentError::permanent(format!("{prefix}_REQUEST_FAILED"), message),
        };
        let mut err = err
            .with_attr("status_code", status.to_string())
            .with_attr("path", path);
        if let Some(first) = errors.first() {
            if let Some(field) = &first.field {
                err = err.with_attr("field", field.clone());
            }
            if let Some(errno) = first.errno {
                err = err.with_attr("errno", errno.to_string());
            }
        }
        return Err(err);
    }

    let invalid = |e: serde_json::Error| {
        let message = format!("{prefix} {method} {path}: {e}");
        if is_read(method) {
            return AgentError::permanent(format!("{prefix}_INVALID_RESPONSE"), message);
        }
        // FreshBooks carried the write out; the record's id is what lets a
        // workflow find it.
        match parsed.as_ref().and_then(record_id) {
            Some(id) => outcome_unknown(prefix, message).with_attr("id", id),
            None => outcome_unknown(prefix, message),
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

/// The id of the record a write answered with, as text: the `id` of the one
/// record under `response.result` (`{"invoice": {"id": 269111, …}}`).
fn record_id(body: &Value) -> Option<String> {
    let result = body.pointer("/response/result")?.as_object()?;
    let [(_, record)] = result.iter().collect::<Vec<_>>()[..] else {
        return None;
    };
    match record.get("id")? {
        Value::String(id) => Some(id.clone()),
        Value::Number(id) => Some(id.to_string()),
        _ => None,
    }
}

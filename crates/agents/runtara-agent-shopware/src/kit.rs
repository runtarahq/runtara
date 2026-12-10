// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request builder and error envelope generated capabilities call.
//!
//! Requests go through `runtara-http` with the step's connection id, so the
//! host resolves credentials and the destination; the component never sees a
//! secret. The error envelope and `RawConnection` mirror the shims hand-written
//! agents (e.g. `runtara-agent-stripe`) carry. Meant to move into a crate shared
//! by every generated agent.
//!
//! Shopware habits the spec does not state:
//!
//! - The `Accept` header picks the format: `application/json` is plain JSON,
//!   which the generated types describe; `*/*` is JSON:API, and no `Accept`
//!   at all is refused (415). Every request asks for JSON.
//! - A create or an update answers 204 and no body unless the query asks for
//!   the record (`_response`), which [`Request::new`] does for every write to a
//!   record.
//! - A search is a POST of its criteria, and only reads (see [`is_read`]).
//! - An error answers `{"errors": [{"code", "detail", "source": {"pointer"}}]}`,
//!   which [`shopware_error_message`] puts together; an update of a record that
//!   does not exist is refused as a create would be, with a 400 that
//!   [`decode`] reports as not found.
//!
//! A request that is not a read is never reported as worth retrying when its
//! outcome is unknown: Shopware has no idempotency key, and sending a create
//! again after a timeout or a 5xx makes a second record, or fails on the first
//! one's number. An update is no safer: a line item or an address it carries
//! without an `id` is added again. Only a read is sent again, and a request
//! Shopware never carried out: one refused with a 429, or one the host could
//! get no access token for (see `proxy_error`). A write whose answer
//! cannot be read counts as unknown too, because it may have been carried
//! out. See [`outcome_unknown`].

pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, ParamValue, Protocol, RawConnection,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

/// The Admin API's paths, under the store's address.
const API: &str = "/api/";
/// What [`Request::new`] asks a write to a record to answer with: the record.
pub const RESPONSE_PARAMETER: (&str, &str) = ("_response", "detail");

pub struct Shopware;
pub type Request = runtara_agent_kit::Request<Shopware>;

impl Protocol for Shopware {
    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (a record created, updated, or deleted, an order state changed); check before sending it again"
    }

    fn initial_query(method: &str, path: &str) -> Vec<(String, String)> {
        if writes_a_record(method, path) {
            let (name, value) = RESPONSE_PARAMETER;
            vec![(name.to_string(), value.to_string())]
        } else {
            Vec::new()
        }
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

/// A create or an update of a record (`POST /api/product`,
/// `PATCH /api/order/{id}`), which answers the record only when asked to. A
/// search and an action (`/api/search/…`, `/api/_action/…`) answer what they
/// answer whatever the query says.
pub fn writes_a_record(method: &str, path: &str) -> bool {
    let Some(rest) = path.strip_prefix(API) else {
        return false;
    };
    (method.eq_ignore_ascii_case("POST") || method.eq_ignore_ascii_case("PATCH"))
        && !rest.starts_with('_')
        && !rest.starts_with("search/")
        && !rest.starts_with("search-ids/")
}

/// A request that changes nothing: a GET, or a search, which is a POST of its
/// criteria.
pub fn is_read(method: &str, path: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
        || (method.eq_ignore_ascii_case("POST")
            && path
                .strip_prefix(API)
                .is_some_and(|rest| rest.starts_with("search/") || rest.starts_with("search-ids/")))
}

/// A request that got no response (a network error or the timeout). Only a
/// read is worth retrying; anything else may have been carried out.
pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    let message = format!("{prefix} {method} {path} failed: {cause}");
    if is_read(method, path) {
        AgentError::transient(format!("{prefix}_NETWORK_ERROR"), message)
    } else {
        outcome_unknown(prefix, message)
    }
}

/// A request that is not a read and got no answer, or a 5xx: Shopware may or
/// may not have carried it out. Permanent, so the step is not sent again; the
/// workflow decides (look the record up: a create given an `id` of its own can
/// be found by it) before retrying.
pub fn outcome_unknown(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!(
            "{message}. It may have been carried out (a product or a customer created, \
             an order's state changed); check before sending it again"
        ),
    )
}

/// What a Shopware error says: each error's `code` and `detail` (its `title`
/// when it has none), with the field it is about (`source.pointer`, such as
/// `/0/taxId`), as in `/0/taxId: This value should not be blank.
/// (c1051bb4-…)`. The `trace` a store in its dev environment adds is left out.
/// `None` for a body that is no such error (an HTML page from a proxy, say).
pub fn shopware_error_message(body: &[u8]) -> Option<String> {
    let body: Value = serde_json::from_slice(body).ok()?;
    let errors = body.get("errors")?.as_array()?;
    let parts: Vec<String> = errors
        .iter()
        .filter_map(|error| {
            let text = error
                .get("detail")
                .or_else(|| error.get("title"))
                .and_then(Value::as_str)?;
            let mut part = match error.pointer("/source/pointer").and_then(Value::as_str) {
                Some(pointer) => format!("{pointer}: {text}"),
                None => text.to_string(),
            };
            if let Some(code) = error.get("code").and_then(Value::as_str) {
                part.push_str(&format!(" ({code})"));
            }
            Some(part)
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join("; "))
}

/// The `code`s of a Shopware error body.
fn error_codes(body: &[u8]) -> Vec<String> {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|body| body.get("errors").and_then(Value::as_array).cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|error| {
            error
                .get("code")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect()
}

/// Shopware's answer to an update of a record that does not exist: it would
/// be a create (`Expected command for "product" to be "UpdateCommand"`).
const UPDATE_OF_NO_RECORD: &str = "FRAMEWORK__WRITE_TYPE_INTEND_ERROR";

/// An error the host's proxy answered itself, not Shopware: its body has a
/// `code` and an `error` of its own (and no `errors`). `None` for anything else.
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
        // No token, so nothing was sent to Shopware: the store refused the
        // integration's key (permanent), or could not be asked (worth trying
        // again, a write too).
        "CREDENTIAL_RESOLUTION_FAILED" => {
            if body
                .get("permanent")
                .and_then(Value::as_bool)
                .unwrap_or(true)
            {
                AgentError::permanent(
                    format!("{prefix}_UNAUTHORIZED"),
                    format!(
                        "{message}. The store refused the connection's access key ID and secret \
                         access key: check them in Settings > System > Integrations"
                    ),
                )
            } else {
                AgentError::transient(
                    format!("{prefix}_AUTH_UNAVAILABLE"),
                    format!(
                        "{message}. No access token could be had, so nothing was sent to the store"
                    ),
                )
            }
        }
        "CONNECTION_NOT_FOUND" => AgentError::permanent(
            format!("{prefix}_MISSING_CONNECTION"),
            format!("{message}. The step's connection does not exist"),
        ),
        // Shopware answered, so a write was carried out.
        "RESPONSE_TOO_LARGE" if !is_read(method, path) => outcome_unknown(prefix, message),
        "RESPONSE_TOO_LARGE" => AgentError::permanent(
            format!("{prefix}_RESPONSE_TOO_LARGE"),
            format!("{message}. Ask for less: a lower `limit`, or `includes`"),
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
/// - An error the host's proxy answered itself (`proxy_error`) is told apart
///   from Shopware's first: a failed token request sent nothing to Shopware.
/// - A non-2xx status is an error, its message Shopware's
///   ([`shopware_error_message`]) when the body is one: 404 is
///   `<PREFIX>_NOT_FOUND` (no record with that id), and so is an update of a
///   record that does not exist; 429 is transient (something in front of the
///   store refused the request); a 5xx is transient for a read and
///   [`outcome_unknown`] otherwise; 401 and 403 are `<PREFIX>_UNAUTHORIZED`;
///   the rest are `<PREFIX>_REQUEST_FAILED`.
/// - An empty 2xx body decodes as JSON `null`, so an operation without a
///   response body (a delete) returns `Value::Null`.
/// - A 2xx body that is not JSON (text, binary) decodes as a JSON string of its
///   text, which suits operations whose output is `Value`.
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
        let body: String = shopware_error_message(&response.body)
            .unwrap_or_else(|| String::from_utf8_lossy(&response.body).into_owned())
            .chars()
            .take(ERROR_BODY_LIMIT)
            .collect();
        let message = format!("{prefix} HTTP {status} at {path}: {body}");
        let err = match status {
            429 => AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
                .with_retry_after_ms(retry_after_ms(&response.headers)),
            500..=599 if is_read(method, path) => {
                AgentError::transient(format!("{prefix}_UPSTREAM_ERROR"), message)
            }
            500..=599 => outcome_unknown(prefix, message),
            401 | 403 => AgentError::permanent(
                format!("{prefix}_UNAUTHORIZED"),
                format!(
                    "{message}. Check the connection's access key ID and secret access key, and \
                     that the integration may do this: Settings > System > Integrations, \
                     Administrator or a role with this permission"
                ),
            ),
            404 => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message),
            400 if method.eq_ignore_ascii_case("PATCH")
                && error_codes(&response.body)
                    .iter()
                    .any(|code| code == UPDATE_OF_NO_RECORD) =>
            {
                AgentError::permanent(
                    format!("{prefix}_NOT_FOUND"),
                    format!("{message}. There is no record with that ID to update"),
                )
            }
            _ => AgentError::permanent(format!("{prefix}_REQUEST_FAILED"), message),
        };
        return Err(err
            .with_attr("status_code", status.to_string())
            .with_attr("path", path));
    }

    let invalid = |e: serde_json::Error| {
        let message = format!("{prefix} {method} {path}: {e}");
        if is_read(method, path) {
            return AgentError::permanent(format!("{prefix}_INVALID_RESPONSE"), message);
        }
        // Shopware carried the write out; the record's id is what lets a
        // workflow find it.
        let id = serde_json::from_slice::<Value>(&response.body)
            .ok()
            .and_then(|body| record_id(&body));
        match id {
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

/// The `id` of the record a write answered with (`{"data": {"id": …}}`).
fn record_id(body: &Value) -> Option<String> {
    Some(body.pointer("/data/id")?.as_str()?.to_string())
}

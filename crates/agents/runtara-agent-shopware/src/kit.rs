// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request builder and error envelope generated capabilities call.
//!
//! Requests go through `runtara-http` with the step's connection id, so the
//! host resolves credentials and the destination; the component never sees a
//! secret.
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

/// The Admin API's paths, under the store's address.
const API: &str = "/api/";
/// What [`Request::new`] asks a write to a record to answer with: the record.
pub const RESPONSE_PARAMETER: (&str, &str) = ("_response", "detail");
/// Shopware's answer to an update of a record that does not exist: it would
/// be a create (`Expected command for "product" to be "UpdateCommand"`).
const UPDATE_OF_NO_RECORD: &str = "FRAMEWORK__WRITE_TYPE_INTEND_ERROR";

const PROXY_HINTS: ProxyErrorHints = ProxyErrorHints {
    ignore_if_keys: &["errors"],
    auth_permanent: "The store refused the connection's access key ID and secret access key: check them in Settings > System > Integrations",
    auth_transient: "No access token could be had, so nothing was sent to the store",
};

pub struct Shopware;
pub type Request = runtara_agent_kit::Request<Shopware>;

impl Protocol for Shopware {
    const EMPTY_2XX: Empty2xx = Empty2xx::NullOrArray;
    const RESPONSE_TOO_LARGE_HINT: Option<&'static str> =
        Some("Ask for less: a lower `limit`, or `includes`");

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

    fn format_error_body(_status: u16, body: &[u8]) -> String {
        shopware_error_message(body)
            .unwrap_or_else(|| String::from_utf8_lossy(body).into_owned())
            .chars()
            .take(ERROR_BODY_LIMIT)
            .collect()
    }

    fn write_record_id(body: &[u8]) -> Option<(&'static str, String)> {
        let parsed: Value = serde_json::from_slice(body).ok()?;
        Some(("id", parsed.pointer("/data/id")?.as_str()?.to_string()))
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
        let is_missing_patch = status == 400
            && method.eq_ignore_ascii_case("PATCH")
            && error_codes(&response.body)
                .iter()
                .any(|code| code == UPDATE_OF_NO_RECORD);
        if matches!(status, 401 | 403 | 404) || is_missing_patch {
            let body = Self::format_error_body(status, &response.body);
            let message = format_http_message(prefix, status, path, &body);
            let err = match status {
                401 | 403 => AgentError::permanent(
                    format!("{prefix}_UNAUTHORIZED"),
                    format!(
                        "{message}. Check the connection's access key ID and secret access key, and \
                         that the integration may do this: Settings > System > Integrations, \
                         Administrator or a role with this permission"
                    ),
                ),
                404 => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message),
                _ => AgentError::permanent(
                    format!("{prefix}_NOT_FOUND"),
                    format!("{message}. There is no record with that ID to update"),
                ),
            };
            return err
                .with_attr("status_code", status.to_string())
                .with_attr("path", path);
        }
        default_decode_error::<Self>(response, method, path, prefix, resendable)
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
    runtara_agent_kit::network_error::<Shopware>(method, path, prefix, cause, is_read(method, path))
}

/// Turns a response into the capability's output.
pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    Shopware::decode(response, method, path, prefix, is_read(method, path))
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

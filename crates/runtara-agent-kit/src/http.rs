// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::collections::HashMap;
use std::marker::PhantomData;
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::{AgentError, Body, ParamValue, RawConnection, encode_form};

pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
pub const ERROR_BODY_LIMIT: usize = 512;

/// How [`Request::query_object`] formats array items inside nested query objects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryObjectStyle {
    /// `name[k][0]=v` (default: PrestaShop, Pipedrive, WooCommerce).
    Indexed,
    /// `name[k][0]=v`, emitting `(name, "")` if the object has no non-null fields (Magento).
    IndexedOrEmpty,
    /// `name[k][]=v` (FreshBooks).
    Unindexed,
}

/// What [`default_decode_success`] accepts for an empty (or whitespace-only)
/// 2xx response body (e.g. HTTP 204).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Empty2xx {
    /// Decode empty 2xx as JSON `null` only.
    NullOnly,
    /// Try JSON `null`, then `[]` (for list endpoints returning 204).
    NullOrArray,
    /// Try JSON `null`, then `{}` (for object outputs returning 204).
    NullOrObject,
    /// Try JSON `null`, then `{}`, then `[]`.
    NullOrObjectOrArray,
}

/// Connector-specific hints for decoding host outbound-proxy JSON error bodies
/// via [`decode_proxy_error`].
#[derive(Debug, Clone, Copy)]
pub struct ProxyErrorHints {
    /// Top-level JSON keys that identify an upstream vendor envelope rather
    /// than a host proxy error (e.g. `&["errors"]`, `&["detail", "title"]`).
    pub ignore_if_keys: &'static [&'static str],
    /// Guidance appended when the proxy reports permanent
    /// `CREDENTIAL_RESOLUTION_FAILED`.
    pub auth_permanent: &'static str,
    /// Guidance appended when the proxy reports transient
    /// `CREDENTIAL_RESOLUTION_FAILED`.
    pub auth_transient: &'static str,
}

/// What a GraphQL request needs to read its answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Graphql {
    /// The response key of the operation's one top-level field.
    pub field: &'static str,
    /// A query: sending it again changes nothing.
    pub read: bool,
}

/// Vendor-specific HTTP behavior plugged into [`Request<P>`].
///
/// Every method except [`outcome_unknown_hint`](Protocol::outcome_unknown_hint)
/// has a standard REST default so an agent only overrides what is genuinely
/// vendor-specific.
pub trait Protocol: Sized {
    /// Default request timeout in milliseconds.
    const TIMEOUT_MS: u64 = DEFAULT_TIMEOUT_MS;
    /// Whether `Accept: application/json` is added automatically to requests.
    const ACCEPT_JSON: bool = true;
    /// `Content-Type` header sent with JSON bodies.
    const JSON_CONTENT_TYPE: &'static str = "application/json";
    /// How [`Request::query_object`] serializes arrays and empty objects.
    const QUERY_OBJECT_STYLE: QueryObjectStyle = QueryObjectStyle::Indexed;
    /// Static headers attached to every request (e.g. `Braintree-Version`).
    const EXTRA_HEADERS: &'static [(&'static str, &'static str)] = &[];
    /// Whether `Request::query` repeats array values as separate query pairs.
    const EXPLODE_QUERY_LISTS: bool = false;
    /// Whether exploded query lists use PHP indexed keys (`name[0]=a`, `name[1]=b`).
    const INDEXED_QUERY_LISTS: bool = false;
    /// Fallback decoding shapes for empty 2xx responses in [`default_decode_success`].
    const EMPTY_2XX: Empty2xx = Empty2xx::NullOnly;
    /// Optional hint appended to `*_RESPONSE_TOO_LARGE` errors on reads when
    /// the host rejects a response exceeding its byte budget.
    const RESPONSE_TOO_LARGE_HINT: Option<&'static str> = None;

    /// Vendor-specific guidance appended to `outcome_unknown` messages after
    /// `"{message}. "`.
    fn outcome_unknown_hint() -> &'static str;

    /// Optional `(attribute_name, record_id)` extracted from a raw 2xx write
    /// response whose typed deserialization failed, attached to the resulting
    /// `*_OUTCOME_UNKNOWN` error so a workflow can locate the created record.
    fn write_record_id(_body: &[u8]) -> Option<(&'static str, String)> {
        None
    }

    /// Initial query parameters added by [`Request::new`] (e.g. Shopware's
    /// `_response=basic` on writes).
    fn initial_query(_method: &str, _path: &str) -> Vec<(String, String)> {
        Vec::new()
    }

    /// Initial headers added by [`Request::new`] (e.g. PayPal's `Prefer` on
    /// order captures).
    fn initial_headers(_method: &str, _path: &str) -> Vec<(String, String)> {
        Vec::new()
    }

    /// Whether [`Request::header`] should store a caller-supplied header (e.g.
    /// PayPal protects `Prefer` on order captures).
    fn accept_header(_method: &str, _path: &str, _name: &str) -> bool {
        true
    }

    /// Optional timeout override when [`Request::endpoint`] is selected (e.g.
    /// Dropbox content endpoint).
    fn endpoint_timeout_ms(_endpoint: &str) -> Option<u64> {
        None
    }

    /// Normalizes a query parameter value before storing it (e.g. Freshdesk
    /// search query quoting).
    fn normalize_query_value(_path: &str, _name: &str, value: String) -> String {
        value
    }

    /// Effective timeout for a request before sending (e.g. Zapier long-poll
    /// `wait_seconds`).
    fn request_timeout_ms(
        _method: &str,
        _path: &str,
        _query: &[(String, String)],
        explicit: Option<u64>,
    ) -> u64 {
        explicit.unwrap_or(Self::TIMEOUT_MS)
    }

    /// Optional path validation before sending (e.g. rejecting empty or `.`/`..`
    /// segments).
    fn check_path(_method: &str, _path: &str, _prefix: &str) -> Result<(), AgentError> {
        Ok(())
    }

    /// Whether a request can safely be retried when its outcome is unknown.
    fn can_resend(
        method: &str,
        _path: &str,
        _headers: &[(String, String)],
        graphql: Option<Graphql>,
    ) -> bool {
        match graphql {
            Some(g) => g.read,
            None => is_default_read(method),
        }
    }

    /// Retry delay hint extracted from response headers.
    fn retry_after_ms(headers: &HashMap<String, String>) -> Option<u64> {
        default_retry_after_ms(headers)
    }

    /// Formats a non-2xx response body for the default error message.
    fn format_error_body(_status: u16, body: &[u8]) -> String {
        truncate_body(body)
    }

    /// Turns a non-2xx HTTP response into an [`AgentError`].
    fn decode_error(
        response: &runtara_http::HttpResponse,
        method: &str,
        path: &str,
        prefix: &str,
        resendable: bool,
    ) -> AgentError {
        default_decode_error::<Self>(response, method, path, prefix, resendable)
    }

    /// Turns a 2xx HTTP response into `T`.
    fn decode_success<T: DeserializeOwned>(
        response: &runtara_http::HttpResponse,
        method: &str,
        path: &str,
        prefix: &str,
        resendable: bool,
    ) -> Result<T, AgentError> {
        default_decode_success::<Self, T>(response, method, path, prefix, resendable)
    }

    /// Turns a GraphQL HTTP response (any status) into `T`.
    fn decode_graphql<T: DeserializeOwned>(
        response: &runtara_http::HttpResponse,
        graphql: Graphql,
        path: &str,
        prefix: &str,
    ) -> Result<T, AgentError> {
        Self::decode(response, "POST", path, prefix, graphql.read)
    }

    /// Turns any HTTP response into `T` (dispatches non-2xx to
    /// [`decode_error`](Protocol::decode_error) and 2xx to
    /// [`decode_success`](Protocol::decode_success)).
    fn decode<T: DeserializeOwned>(
        response: &runtara_http::HttpResponse,
        method: &str,
        path: &str,
        prefix: &str,
        resendable: bool,
    ) -> Result<T, AgentError> {
        if !(200..300).contains(&response.status) {
            return Err(Self::decode_error(
                response, method, path, prefix, resendable,
            ));
        }
        Self::decode_success(response, method, path, prefix, resendable)
    }
}

/// Default read-method check: `GET`, `HEAD`, and `OPTIONS`.
pub fn is_default_read(method: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
        || method.eq_ignore_ascii_case("HEAD")
        || method.eq_ignore_ascii_case("OPTIONS")
}

/// Truncates a response body to [`ERROR_BODY_LIMIT`] Unicode scalar values.
pub fn truncate_body(body: &[u8]) -> String {
    String::from_utf8_lossy(body)
        .chars()
        .take(ERROR_BODY_LIMIT)
        .collect()
}

/// Case-insensitive header lookup, trimmed.
pub fn header<'a>(headers: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim())
}

/// Whether `Content-Type` is absent or indicates JSON.
pub fn is_json(headers: &HashMap<String, String>) -> bool {
    header(headers, "content-type").is_none_or(|value| value.to_ascii_lowercase().contains("json"))
}

/// Standard retry hint: `retry-after-ms` (host rate limiter), otherwise
/// whole-second `retry-after`.
pub fn default_retry_after_ms(headers: &HashMap<String, String>) -> Option<u64> {
    header(headers, "retry-after-ms")
        .and_then(|value| value.parse::<u64>().ok())
        .or_else(|| {
            header(headers, "retry-after")
                .and_then(|value| value.parse::<u64>().ok())
                .map(|seconds| seconds.saturating_mul(1000))
        })
}

/// Float-capable retry hint: `retry-after-ms`, otherwise `retry-after` parsed
/// as finite non-negative fractional seconds (rounded up to milliseconds).
pub fn retry_after_ms_float(headers: &HashMap<String, String>) -> Option<u64> {
    header(headers, "retry-after-ms")
        .and_then(|value| value.parse::<u64>().ok())
        .or_else(|| {
            header(headers, "retry-after")
                .and_then(|value| value.parse::<f64>().ok())
                .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
                .map(|seconds| {
                    let ms = (seconds * 1000.0).ceil();
                    if ms >= u64::MAX as f64 {
                        u64::MAX
                    } else {
                        ms as u64
                    }
                })
        })
}

/// Formats `"{prefix} HTTP {status} at {path}"`, appending `": {detail}"` only
/// when `detail` is non-empty after trimming.
pub fn format_http_message(prefix: &str, status: u16, path: &str, detail: &str) -> String {
    let detail = detail.trim();
    if detail.is_empty() {
        format!("{prefix} HTTP {status} at {path}")
    } else {
        format!("{prefix} HTTP {status} at {path}: {detail}")
    }
}

/// Standard permanent `*_OUTCOME_UNKNOWN` error for a write whose result cannot
/// be determined.
pub fn outcome_unknown<P: Protocol>(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!(
            "{}. {}",
            message.trim_end_matches('.'),
            P::outcome_unknown_hint()
        ),
    )
}

/// Maps a transport error (network failure, timeout, or host `HTTP_TOO_LARGE`)
/// to a permanent `*_RESPONSE_TOO_LARGE` / transient `*_NETWORK_ERROR` when
/// `resendable`, or [`outcome_unknown`] otherwise.
pub fn network_error<P: Protocol>(
    method: &str,
    path: &str,
    prefix: &str,
    cause: &str,
    resendable: bool,
) -> AgentError {
    let message = format!("{prefix} {method} {path} failed: {cause}");
    if cause.contains("HTTP_TOO_LARGE") {
        if resendable {
            let full = match P::RESPONSE_TOO_LARGE_HINT {
                Some(hint) => format!("{message}. {hint}"),
                None => message,
            };
            return AgentError::permanent(format!("{prefix}_RESPONSE_TOO_LARGE"), full);
        }
        return outcome_unknown::<P>(prefix, message);
    }
    if resendable {
        AgentError::transient(format!("{prefix}_NETWORK_ERROR"), message)
    } else {
        outcome_unknown::<P>(prefix, message)
    }
}

fn is_transient_seal_code(code: &str) -> bool {
    matches!(
        code,
        "SEAL_UPSTREAM_CONNECT"
            | "SEAL_UPSTREAM_TLS"
            | "SEAL_UPSTREAM_TIMEOUT"
            | "SEAL_UPSTREAM_RESET"
            | "SEAL_LIMIT_EXCEEDED"
            | "SEAL_KEYS_UNAVAILABLE"
            | "SEAL_TRANSPORT"
    )
}

/// Decodes an error emitted by the host outbound HTTP proxy itself (rather
/// than the upstream vendor): `SEAL_*`, `CREDENTIAL_RESOLUTION_FAILED`,
/// `CONNECTION_NOT_FOUND`, and `RESPONSE_TOO_LARGE`.
pub fn decode_proxy_error<P: Protocol>(
    response: &runtara_http::HttpResponse,
    path: &str,
    prefix: &str,
    resendable: bool,
    hints: &ProxyErrorHints,
) -> Option<AgentError> {
    if (200..300).contains(&response.status) {
        return None;
    }
    let body: Value = serde_json::from_slice(&response.body).ok()?;
    if hints.ignore_if_keys.iter().any(|k| body.get(*k).is_some())
        || !body.get("error").is_some_and(Value::is_string)
    {
        return None;
    }
    let status = response.status;
    let said = body["error"].as_str().unwrap_or_default().trim();
    let message = format_http_message(prefix, status, path, said);
    let mut err = match body.get("code")?.as_str()? {
        "CREDENTIAL_RESOLUTION_FAILED" => {
            if body
                .get("permanent")
                .and_then(Value::as_bool)
                .unwrap_or(true)
            {
                AgentError::permanent(
                    format!("{prefix}_UNAUTHORIZED"),
                    format!("{message}. {}", hints.auth_permanent),
                )
            } else {
                AgentError::transient(
                    format!("{prefix}_AUTH_UNAVAILABLE"),
                    format!("{message}. {}", hints.auth_transient),
                )
            }
        }
        "CONNECTION_NOT_FOUND" => AgentError::permanent(
            format!("{prefix}_MISSING_CONNECTION"),
            format!("{message}. The step's connection does not exist"),
        ),
        "CONNECTION_DENIED" => {
            AgentError::permanent(format!("{prefix}_CONNECTION_DENIED"), message)
        }
        "HTTP_DESTINATION_DENIED" => {
            AgentError::permanent(format!("{prefix}_DESTINATION_DENIED"), message)
        }
        "RESPONSE_TOO_LARGE" if !resendable => outcome_unknown::<P>(prefix, message),
        "RESPONSE_TOO_LARGE" => {
            let full = match P::RESPONSE_TOO_LARGE_HINT {
                Some(hint) => format!("{message}. {hint}"),
                None => message,
            };
            AgentError::permanent(format!("{prefix}_RESPONSE_TOO_LARGE"), full)
        }
        code if code
            .strip_prefix("SEAL_")
            .is_some_and(|rest| !rest.is_empty()) =>
        {
            let prefixed = format!("{prefix}_{code}");
            if is_transient_seal_code(code) {
                AgentError::transient(prefixed, message)
            } else {
                AgentError::permanent(prefixed, message)
            }
        }
        _ => return None,
    };
    if err.category == "transient"
        && let Some(ms) = body
            .get("retry_after_ms")
            .and_then(Value::as_u64)
            .or_else(|| P::retry_after_ms(&response.headers))
    {
        err = err.with_retry_after_ms(ms);
    }
    Some(
        err.with_attr("status_code", status.to_string())
            .with_attr("path", path),
    )
}

/// Standard non-2xx HTTP response mapping.
pub fn default_decode_error<P: Protocol>(
    response: &runtara_http::HttpResponse,
    _method: &str,
    path: &str,
    prefix: &str,
    resendable: bool,
) -> AgentError {
    let status = response.status;
    let body = P::format_error_body(status, &response.body);
    let message = format_http_message(prefix, status, path, &body);
    let err = match status {
        429 => AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
            .with_retry_after_ms(P::retry_after_ms(&response.headers)),
        500..=599 if resendable => {
            AgentError::transient(format!("{prefix}_UPSTREAM_ERROR"), message)
        }
        500..=599 => outcome_unknown::<P>(prefix, message),
        401 | 403 => AgentError::permanent(format!("{prefix}_UNAUTHORIZED"), message),
        _ => AgentError::permanent(format!("{prefix}_REQUEST_FAILED"), message),
    };
    err.with_attr("status_code", status.to_string())
        .with_attr("path", path)
}

/// Standard 2xx HTTP response decoder:
/// - empty body -> configured [`Protocol::EMPTY_2XX`] fallback
/// - JSON body -> `T`
/// - non-JSON body -> JSON string of UTF-8 text
/// - malformed JSON -> `*_INVALID_RESPONSE` if `resendable`, else
///   `*_OUTCOME_UNKNOWN` (with [`Protocol::write_record_id`] attached if present)
pub fn default_decode_success<P: Protocol, T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
    resendable: bool,
) -> Result<T, AgentError> {
    let invalid = |e: serde_json::Error| {
        let message = format!("{prefix} {method} {path}: {e}");
        if resendable {
            return AgentError::permanent(format!("{prefix}_INVALID_RESPONSE"), message);
        }
        let err = outcome_unknown::<P>(prefix, message);
        match P::write_record_id(&response.body) {
            Some((attr, id)) => err.with_attr(attr, id),
            None => err,
        }
    };
    let text = String::from_utf8_lossy(&response.body);
    if text.trim().is_empty() {
        return match P::EMPTY_2XX {
            Empty2xx::NullOnly => serde_json::from_value(Value::Null),
            Empty2xx::NullOrArray => serde_json::from_value(Value::Null)
                .or_else(|_| serde_json::from_value(Value::Array(Vec::new()))),
            Empty2xx::NullOrObject => {
                serde_json::from_value(Value::Null).or_else(|_| serde_json::from_value(json!({})))
            }
            Empty2xx::NullOrObjectOrArray => serde_json::from_value(Value::Null)
                .or_else(|_| serde_json::from_value(json!({})))
                .or_else(|_| serde_json::from_value(Value::Array(Vec::new()))),
        }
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

/// One HTTP request to a vendor's API, parameterized by its [`Protocol`].
pub struct Request<P> {
    method: &'static str,
    path: String,
    endpoint: Option<&'static str>,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    content_type: Option<&'static str>,
    timeout_ms: Option<u64>,
    max_response_bytes: Option<u64>,
    graphql: Option<Graphql>,
    _protocol: PhantomData<fn() -> P>,
}

impl<P> std::fmt::Debug for Request<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request")
            .field("method", &self.method)
            .field("path", &self.path)
            .field("endpoint", &self.endpoint)
            .field("query", &self.query)
            .field("headers", &self.headers)
            .field("body", &self.body)
            .field("content_type", &self.content_type)
            .field("timeout_ms", &self.timeout_ms)
            .field("max_response_bytes", &self.max_response_bytes)
            .field("graphql", &self.graphql)
            .finish()
    }
}

impl<P> Clone for Request<P> {
    fn clone(&self) -> Self {
        Self {
            method: self.method,
            path: self.path.clone(),
            endpoint: self.endpoint,
            query: self.query.clone(),
            headers: self.headers.clone(),
            body: self.body.clone(),
            content_type: self.content_type,
            timeout_ms: self.timeout_ms,
            max_response_bytes: self.max_response_bytes,
            graphql: self.graphql,
            _protocol: PhantomData,
        }
    }
}

impl<P: Protocol> Request<P> {
    /// `path` is relative to the connection's base URL (or selected `endpoint`).
    pub fn new(method: &'static str, path: String) -> Self {
        let query = P::initial_query(method, &path);
        let headers = P::initial_headers(method, &path);
        Self {
            method,
            path,
            endpoint: None,
            query,
            headers,
            body: None,
            content_type: None,
            timeout_ms: None,
            max_response_bytes: None,
            graphql: None,
            _protocol: PhantomData,
        }
    }

    pub fn method(&self) -> &'static str {
        self.method
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn selected_endpoint(&self) -> Option<&str> {
        self.endpoint
    }

    pub fn query_pairs(&self) -> &[(String, String)] {
        &self.query
    }

    pub fn header_pairs(&self) -> &[(String, String)] {
        &self.headers
    }

    pub fn content_type(&self) -> Option<&'static str> {
        self.content_type
    }

    pub fn max_response_bytes_limit(&self) -> Option<u64> {
        self.max_response_bytes
    }

    pub fn configured_timeout_ms(&self) -> u64 {
        P::request_timeout_ms(self.method, &self.path, &self.query, self.timeout_ms)
    }

    pub fn body_bytes(&self) -> Option<&[u8]> {
        self.body.as_deref()
    }

    /// The JSON body, if one is set and its content type is JSON.
    pub fn body_json(&self) -> Option<Value> {
        if self.content_type.is_some_and(|ct| !ct.contains("json")) {
            return None;
        }
        self.body
            .as_ref()
            .and_then(|bytes| serde_json::from_slice(bytes).ok())
    }

    /// The form-encoded body as UTF-8, if one is set.
    pub fn body_form(&self) -> Option<&str> {
        if self.content_type != Some("application/x-www-form-urlencoded") {
            return None;
        }
        self.body
            .as_deref()
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
    }

    pub fn graphql_call(&self) -> Option<Graphql> {
        self.graphql
    }

    /// Whether sending this request again leaves the same result as sending it once.
    pub fn resendable(&self) -> bool {
        P::can_resend(self.method, &self.path, &self.headers, self.graphql)
    }

    /// Selects a named endpoint declared on the connection type.
    pub fn endpoint(mut self, name: &'static str) -> Self {
        self.endpoint = Some(name);
        if self.timeout_ms.is_none()
            && let Some(ms) = P::endpoint_timeout_ms(name)
        {
            self.timeout_ms = Some(ms);
        }
        self
    }

    /// Overrides the per-request timeout in milliseconds.
    pub fn timeout_ms(mut self, ms: u64) -> Self {
        self.timeout_ms = Some(ms);
        self
    }

    /// Caps the response body size the host will accept.
    pub fn max_response_bytes(mut self, limit: u64) -> Self {
        self.max_response_bytes = Some(limit);
        self
    }

    pub fn query<T: ParamValue + ?Sized>(mut self, name: &str, value: &T) -> Self {
        if P::EXPLODE_QUERY_LISTS
            && let Some(items) = value.list_items()
        {
            for (index, item) in items.into_iter().enumerate() {
                let key = if P::INDEXED_QUERY_LISTS {
                    format!("{name}[{index}]")
                } else {
                    name.to_string()
                };
                let formatted = P::normalize_query_value(&self.path, name, item);
                self.query.push((key, formatted));
            }
            return self;
        }
        let formatted = P::normalize_query_value(&self.path, name, value.to_param());
        self.query.push((name.to_string(), formatted));
        self
    }

    pub fn query_opt<T: ParamValue>(self, name: &str, value: &Option<T>) -> Self {
        match value {
            Some(value) => self.query(name, value),
            None => self,
        }
    }

    /// An exploded array parameter: one `name=value` pair per item.
    pub fn query_each<T: ParamValue>(mut self, name: &str, values: &[T]) -> Self {
        for (index, value) in values.iter().enumerate() {
            let key = if P::INDEXED_QUERY_LISTS {
                format!("{name}[{index}]")
            } else {
                name.to_string()
            };
            let formatted = P::normalize_query_value(&self.path, name, value.to_param());
            self.query.push((key, formatted));
        }
        self
    }

    pub fn query_each_opt<T: ParamValue>(self, name: &str, values: &Option<Vec<T>>) -> Self {
        match values {
            Some(values) => self.query_each(name, values),
            None => self,
        }
    }

    /// A deep-object query parameter (`name[field]=value`).
    pub fn query_object<T: Serialize>(mut self, name: &str, value: &T) -> Self {
        fn push(
            query: &mut Vec<(String, String)>,
            key: String,
            value: &Value,
            style: QueryObjectStyle,
        ) {
            match value {
                Value::Null => {}
                Value::Object(fields) => {
                    for (field, value) in fields {
                        push(query, format!("{key}[{field}]"), value, style);
                    }
                }
                Value::Array(items) => match style {
                    QueryObjectStyle::Unindexed => {
                        for item in items {
                            push(query, format!("{key}[]"), item, style);
                        }
                    }
                    QueryObjectStyle::Indexed | QueryObjectStyle::IndexedOrEmpty => {
                        for (index, item) in items.iter().enumerate() {
                            push(query, format!("{key}[{index}]"), item, style);
                        }
                    }
                },
                Value::String(text) => query.push((key, text.clone())),
                other => query.push((key, other.to_string())),
            }
        }
        if let Ok(value @ Value::Object(_)) = serde_json::to_value(value) {
            let before = self.query.len();
            push(
                &mut self.query,
                name.to_string(),
                &value,
                P::QUERY_OBJECT_STYLE,
            );
            if P::QUERY_OBJECT_STYLE == QueryObjectStyle::IndexedOrEmpty
                && self.query.len() == before
            {
                self.query.push((name.to_string(), String::new()));
            }
        }
        self
    }

    pub fn query_object_opt<T: Serialize>(self, name: &str, value: &Option<T>) -> Self {
        match value {
            Some(value) => self.query_object(name, value),
            None => self,
        }
    }

    pub fn header<T: ParamValue + ?Sized>(mut self, name: &str, value: &T) -> Self {
        if !P::accept_header(self.method, &self.path, name) {
            return self;
        }
        self.headers.push((name.to_string(), value.to_param()));
        self
    }

    pub fn header_opt<T: ParamValue>(self, name: &str, value: &Option<T>) -> Self {
        match value {
            Some(value) => self.header(name, value),
            None => self,
        }
    }

    pub fn json<T: Serialize>(mut self, body: &T, prefix: &str) -> Result<Self, AgentError> {
        let bytes = serde_json::to_vec(body).map_err(|e| {
            AgentError::permanent(format!("{prefix}_INVALID_REQUEST"), e.to_string())
        })?;
        self.body = Some(bytes);
        self.content_type = Some(P::JSON_CONTENT_TYPE);
        Ok(self)
    }

    pub fn json_opt<T: Serialize>(
        self,
        body: &Option<T>,
        prefix: &str,
    ) -> Result<Self, AgentError> {
        match body {
            Some(body) => self.json(body, prefix),
            None => Ok(self),
        }
    }

    /// Sends a JSON body assembled from flattened step inputs.
    pub fn json_body(self, body: Body, prefix: &str) -> Result<Self, AgentError> {
        let value = body.build(prefix)?;
        self.json(&value, prefix)
    }

    /// Sets an `application/x-www-form-urlencoded` body from any serializable object.
    pub fn form<T: Serialize>(mut self, body: &T, prefix: &str) -> Result<Self, AgentError> {
        let value = serde_json::to_value(body).map_err(|e| {
            AgentError::permanent(format!("{prefix}_INVALID_REQUEST"), e.to_string())
        })?;
        self.body = Some(encode_form(&value, prefix)?);
        self.content_type = Some("application/x-www-form-urlencoded");
        Ok(self)
    }

    pub fn form_opt<T: Serialize>(
        self,
        body: &Option<T>,
        prefix: &str,
    ) -> Result<Self, AgentError> {
        match body {
            Some(body) => self.form(body, prefix),
            None => Ok(self),
        }
    }

    /// Sets an `application/x-www-form-urlencoded` body from flattened step inputs.
    pub fn form_body(mut self, body: Body, prefix: &str) -> Result<Self, AgentError> {
        let value = body.build(prefix)?;
        self.body = Some(encode_form(&value, prefix)?);
        self.content_type = Some("application/x-www-form-urlencoded");
        Ok(self)
    }

    /// Sets a raw binary request body with an explicit `Content-Type`.
    pub fn raw_body(mut self, bytes: Vec<u8>, content_type: &'static str) -> Self {
        self.body = Some(bytes);
        self.content_type = Some(content_type);
        self
    }

    /// A GraphQL operation: `document` and its `variables` as the JSON body,
    /// the answer read from `data.<field>`.
    pub fn graphql(
        mut self,
        document: &str,
        field: &'static str,
        read: bool,
        variables: Body,
        prefix: &str,
    ) -> Result<Self, AgentError> {
        let body = json!({ "query": document, "variables": variables.build(prefix)? });
        let bytes = serde_json::to_vec(&body).map_err(|e| {
            AgentError::permanent(format!("{prefix}_INVALID_REQUEST"), e.to_string())
        })?;
        self.body = Some(bytes);
        self.content_type = Some(P::JSON_CONTENT_TYPE);
        self.graphql = Some(Graphql { field, read });
        Ok(self)
    }

    async fn execute(
        &self,
        connection: &RawConnection,
        prefix: &str,
        resendable: bool,
    ) -> Result<runtara_http::HttpResponse, AgentError> {
        P::check_path(self.method, &self.path, prefix)?;
        let timeout = self.configured_timeout_ms();
        let client = runtara_http::HttpClient::with_timeout(Duration::from_millis(timeout));
        let mut builder = client
            .request(self.method, &self.path)
            .connection_id(&connection.connection_id);
        if P::ACCEPT_JSON {
            builder = builder.header("Accept", "application/json");
        }
        for &(name, value) in P::EXTRA_HEADERS {
            builder = builder.header(name, value);
        }
        if let Some(endpoint) = self.endpoint {
            builder = builder.endpoint(endpoint);
        }
        if let Some(limit) = self.max_response_bytes {
            builder = builder.max_response_bytes(limit);
        }
        for (name, value) in &self.query {
            builder = builder.query(name, value);
        }
        for (name, value) in &self.headers {
            builder = builder.header(name, value);
        }
        if let Some(content_type) = self.content_type {
            builder = builder.header("Content-Type", content_type);
        }
        if let Some(body) = &self.body {
            builder = builder.body_bytes(body);
        }
        builder.call_agent_async().await.map_err(|e| {
            network_error::<P>(self.method, &self.path, prefix, &e.to_string(), resendable)
        })
    }

    /// Sends the request through the connection and returns the raw 2xx
    /// [`runtara_http::HttpResponse`], mapping non-2xx statuses through
    /// [`Protocol::decode_error`].
    pub async fn send_raw(
        self,
        connection: &RawConnection,
        prefix: &str,
    ) -> Result<runtara_http::HttpResponse, AgentError> {
        let resendable = self.resendable();
        let response = self.execute(connection, prefix, resendable).await?;
        if !(200..300).contains(&response.status) {
            return Err(P::decode_error(
                &response,
                self.method,
                &self.path,
                prefix,
                resendable,
            ));
        }
        Ok(response)
    }

    /// Sends the request through the connection and decodes the response.
    pub async fn send<T: DeserializeOwned>(
        self,
        connection: &RawConnection,
        prefix: &str,
    ) -> Result<T, AgentError> {
        let resendable = self.resendable();
        let response = self.execute(connection, prefix, resendable).await?;
        match self.graphql {
            Some(graphql) => P::decode_graphql(&response, graphql, &self.path, prefix),
            None => P::decode(&response, self.method, &self.path, prefix, resendable),
        }
    }
}

/// Small helpers for agent unit/integration tests.
pub mod testing {
    use std::collections::HashMap;
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    use serde_json::Value;

    use crate::{AgentError, Protocol, RawConnection, Request};

    /// Constructs a synthetic [`runtara_http::HttpResponse`] from a UTF-8 body.
    pub fn response(
        status: u16,
        body: &str,
        headers: &[(&str, &str)],
    ) -> runtara_http::HttpResponse {
        response_bytes(status, body.as_bytes(), headers)
    }

    /// Constructs a synthetic [`runtara_http::HttpResponse`] from raw bytes.
    pub fn response_bytes(
        status: u16,
        body: impl AsRef<[u8]>,
        headers: &[(&str, &str)],
    ) -> runtara_http::HttpResponse {
        let headers: HashMap<String, String> = headers
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect();
        runtara_http::HttpResponse {
            status,
            headers,
            body: body.as_ref().to_vec(),
        }
    }

    /// What `Request::send` reports when its request gets no response: outside
    /// the host, a request through a connection fails at once, so one poll
    /// finishes it.
    pub fn send_without_a_response<P: Protocol>(
        request: Request<P>,
        integration_id: &str,
        prefix: &str,
    ) -> AgentError {
        let connection = RawConnection {
            connection_id: "connection".into(),
            connection_subtype: None,
            integration_id: integration_id.into(),
            parameters: Value::Null,
            metadata: None,
            rate_limit_config: None,
        };
        let mut send = std::pin::pin!(request.send::<Value>(&connection, prefix));
        match send.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(result) => result.unwrap_err(),
            Poll::Pending => panic!("the request was left waiting"),
        }
    }

    /// Every way a request can end without a usable answer, as `Protocol::decode`,
    /// `Protocol::network_error`, and `Request::send` report them.
    pub fn unanswered<P: Protocol>(
        method: &'static str,
        path: &str,
        integration_id: &str,
        prefix: &str,
    ) -> Vec<AgentError> {
        let resendable = P::can_resend(method, path, &[], None);
        let mut errors: Vec<_> = [500, 502, 503]
            .into_iter()
            .map(|status| {
                P::decode::<Value>(
                    &response(status, "busy", &[]),
                    method,
                    path,
                    prefix,
                    resendable,
                )
                .unwrap_err()
            })
            .collect();
        errors.push(crate::network_error::<P>(
            method,
            path,
            prefix,
            "timed out",
            resendable,
        ));
        errors.push(send_without_a_response(
            Request::<P>::new(method, path.into()),
            integration_id,
            prefix,
        ));
        errors
    }

    /// Asserts that every unanswered outcome for `method path` is marked
    /// permanent `<PREFIX>_OUTCOME_UNKNOWN` rather than retried.
    pub fn assert_not_retried<P: Protocol>(
        method: &'static str,
        path: &str,
        integration_id: &str,
        prefix: &str,
    ) {
        let expected_code = format!("{prefix}_OUTCOME_UNKNOWN");
        for err in unanswered::<P>(method, path, integration_id, prefix) {
            assert_eq!(
                (err.code.as_str(), err.category),
                (expected_code.as_str(), "permanent"),
                "{method} {path}: {}",
                err.message
            );
            assert!(
                err.message.contains("check before sending it again"),
                "{}",
                err.message
            );
        }
    }

    /// Asserts that every unanswered outcome for `method path` is retried as a
    /// transient network or upstream error.
    pub fn assert_retried<P: Protocol>(
        method: &'static str,
        path: &str,
        integration_id: &str,
        prefix: &str,
    ) {
        let net_code = format!("{prefix}_NETWORK_ERROR");
        let up_code = format!("{prefix}_UPSTREAM_ERROR");
        for err in unanswered::<P>(method, path, integration_id, prefix) {
            assert_eq!(
                err.category, "transient",
                "{method} {path}: {}",
                err.message
            );
            assert!(
                err.code == net_code || err.code == up_code,
                "{method} {path}: {}",
                err.code
            );
        }
    }
}

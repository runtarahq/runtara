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

use std::collections::HashMap;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const TIMEOUT_MS: u64 = 30_000;
const MAX_WAIT_SECONDS: u64 = 30;
const ERROR_BODY_LIMIT: usize = 512;

/// The JSON envelope the `#[capability]` macro passes back to the host.
#[derive(Debug, Clone, Serialize)]
pub struct AgentError {
    pub code: String,
    pub message: String,
    pub category: &'static str,
    pub severity: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_ms: Option<u64>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub attributes: HashMap<String, Value>,
}

impl AgentError {
    pub fn permanent(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(code, message, "permanent", "error")
    }

    pub fn transient(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(code, message, "transient", "warning")
    }

    fn new(
        code: impl Into<String>,
        message: impl Into<String>,
        category: &'static str,
        severity: &'static str,
    ) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            category,
            severity,
            retry_after_ms: None,
            attributes: HashMap::new(),
        }
    }

    pub fn with_attr(mut self, key: &str, value: impl Into<String>) -> Self {
        self.attributes
            .insert(key.to_string(), Value::String(value.into()));
        self
    }

    pub fn with_retry_after_ms(mut self, ms: Option<u64>) -> Self {
        self.retry_after_ms = ms;
        self
    }
}

impl From<AgentError> for String {
    fn from(err: AgentError) -> Self {
        serde_json::to_string(&err).unwrap_or_else(|_| format!("[{}] {}", err.code, err.message))
    }
}

/// What the component's `invoke` wrapper injects under the input's
/// `_connection` key.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawConnection {
    #[serde(default)]
    pub connection_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connection_subtype: Option<String>,
    pub integration_id: String,
    pub parameters: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_limit_config: Option<Value>,
}

pub fn require_connection<'a>(
    connection: &'a Option<RawConnection>,
    prefix: &str,
) -> Result<&'a RawConnection, AgentError> {
    connection.as_ref().ok_or_else(|| {
        AgentError::permanent(
            format!("{prefix}_MISSING_CONNECTION"),
            format!(
                "{prefix} capability invoked without a connection — add one in the step configuration"
            ),
        )
    })
}

/// `deserialize_with` for a nullable optional input: an explicit `null`
/// becomes `Some(None)` instead of collapsing into an absent field (`None`).
pub fn nullable<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Percent-encodes one path segment. `.` and `..` are encoded too so URL
/// resolution never collapses them into the current or parent segment.
pub fn encode_path<T: ParamValue>(value: &T) -> String {
    let raw = value.to_param();
    if raw == "." || raw == ".." {
        return raw.replace('.', "%2E");
    }
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Formats a Rust value as a URL path, query, or header string.
pub trait ParamValue {
    fn to_param(&self) -> String;

    fn list_items(&self) -> Option<Vec<String>> {
        None
    }
}

impl ParamValue for String {
    fn to_param(&self) -> String {
        self.clone()
    }
}

impl ParamValue for str {
    fn to_param(&self) -> String {
        self.to_string()
    }
}

macro_rules! display_param {
    ($($ty:ty),*) => {
        $(impl ParamValue for $ty {
            fn to_param(&self) -> String {
                self.to_string()
            }
        })*
    };
}

display_param!(i32, i64, u32, u64, f32, f64, bool);

/// A list is comma-separated when flattened into a single parameter.
impl<T: ParamValue> ParamValue for Vec<T> {
    fn to_param(&self) -> String {
        self.iter()
            .map(ParamValue::to_param)
            .collect::<Vec<_>>()
            .join(",")
    }

    fn list_items(&self) -> Option<Vec<String>> {
        Some(self.iter().map(ParamValue::to_param).collect())
    }
}

impl ParamValue for Value {
    fn to_param(&self) -> String {
        match self {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        }
    }
}

/// A JSON object body built from flattened step inputs. Unset optional fields
/// are omitted.
#[derive(Default)]
pub struct Body {
    fields: serde_json::Map<String, Value>,
    error: Option<serde_json::Error>,
}

impl Body {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn field<T: Serialize>(mut self, name: &str, value: &T) -> Self {
        if self.error.is_none() {
            match serde_json::to_value(value) {
                Ok(value) => {
                    self.fields.insert(name.to_string(), value);
                }
                Err(e) => {
                    self.error = Some(e);
                }
            }
        }
        self
    }

    pub fn field_opt<T: Serialize>(self, name: &str, value: &Option<T>) -> Self {
        match value {
            Some(value) => self.field(name, value),
            None => self,
        }
    }

    /// Moves the fields set so far into one object: `{"data": {...}}` for
    /// Zapier's Stored Actions endpoints that wrap request bodies in `data`.
    pub fn envelope(mut self, name: &str) -> Self {
        let fields = std::mem::take(&mut self.fields);
        self.fields.insert(name.to_string(), Value::Object(fields));
        self
    }

    fn build(self, prefix: &str) -> Result<Value, AgentError> {
        match self.error {
            Some(e) => Err(AgentError::permanent(
                format!("{prefix}_INVALID_REQUEST"),
                e.to_string(),
            )),
            None => Ok(Value::Object(self.fields)),
        }
    }
}

#[derive(Debug)]
pub struct Request {
    method: &'static str,
    path: String,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
}

impl Request {
    /// `path` is relative to `https://api.zapier.com`.
    pub fn new(method: &'static str, path: String) -> Self {
        Self {
            method,
            path,
            query: Vec::new(),
            headers: Vec::new(),
            body: None,
        }
    }

    pub fn method(&self) -> &str {
        self.method
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn query_pairs(&self) -> &[(String, String)] {
        &self.query
    }

    pub fn header_pairs(&self) -> &[(String, String)] {
        &self.headers
    }

    /// The JSON body, if one is set.
    pub fn body_json(&self) -> Option<Value> {
        self.body
            .as_ref()
            .and_then(|bytes| serde_json::from_slice(bytes).ok())
    }

    pub fn query<T: ParamValue>(mut self, name: &str, value: &T) -> Self {
        self.query.push((name.to_string(), value.to_param()));
        self
    }

    pub fn query_opt<T: ParamValue>(self, name: &str, value: &Option<T>) -> Self {
        match value {
            Some(value) => self.query(name, value),
            None => self,
        }
    }

    pub fn query_each<T: ParamValue>(mut self, name: &str, values: &[T]) -> Self {
        for value in values {
            self.query.push((name.to_string(), value.to_param()));
        }
        self
    }

    pub fn query_each_opt<T: ParamValue>(self, name: &str, values: &Option<Vec<T>>) -> Self {
        match values {
            Some(values) => self.query_each(name, values),
            None => self,
        }
    }

    pub fn header<T: ParamValue>(mut self, name: &str, value: &T) -> Self {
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

    /// Sends a body assembled from flattened step inputs.
    pub fn json_body(self, body: Body, prefix: &str) -> Result<Self, AgentError> {
        let value = body.build(prefix)?;
        self.json(&value, prefix)
    }

    /// Effective HTTP timeout in milliseconds. Adds Zapier's server-side
    /// long-poll `wait_seconds` (capped at 30 s per Zapier's API contract) on
    /// top of the base request timeout so `get-action-run-result` never races
    /// the client deadline.
    pub fn timeout_ms(&self) -> u64 {
        let extra_secs = self
            .query
            .iter()
            .rev()
            .find(|(name, _)| name == "wait_seconds")
            .and_then(|(_, value)| value.trim().parse::<u64>().ok())
            .map(|secs| secs.min(MAX_WAIT_SECONDS))
            .unwrap_or(0);
        TIMEOUT_MS.saturating_add(extra_secs.saturating_mul(1_000))
    }

    /// Sends the request through the connection and returns the raw HTTP
    /// response after checking for host-proxy and Zapier error statuses.
    pub async fn send_raw(
        self,
        connection: &RawConnection,
        prefix: &str,
    ) -> Result<runtara_http::HttpResponse, AgentError> {
        let client =
            runtara_http::HttpClient::with_timeout(Duration::from_millis(self.timeout_ms()));
        let mut builder = client
            .request(self.method, &self.path)
            .header("Accept", "application/json")
            .connection_id(&connection.connection_id);
        for (name, value) in &self.query {
            builder = builder.query(name, value);
        }
        for (name, value) in &self.headers {
            builder = builder.header(name, value);
        }
        if let Some(body) = &self.body {
            builder = builder
                .header("Content-Type", "application/json")
                .body_bytes(body);
        }
        let response = builder
            .call_agent_async()
            .await
            .map_err(|e| network_error(self.method, &self.path, prefix, &e.to_string()))?;

        if !(200..300).contains(&response.status) {
            return Err(decode_error(&response, self.method, &self.path, prefix));
        }
        Ok(response)
    }

    /// Sends the request through the connection and [`decode`]s the response.
    pub async fn send<T: DeserializeOwned>(
        self,
        connection: &RawConnection,
        prefix: &str,
    ) -> Result<T, AgentError> {
        let method = self.method;
        let path = self.path.clone();
        let response = self.send_raw(connection, prefix).await?;
        decode_success(&response, method, &path, prefix)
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
    let message = format!("{prefix} {method} {path} failed: {cause}");
    if cause.contains("HTTP_TOO_LARGE") {
        if is_read(method, path) {
            return AgentError::permanent(
                format!("{prefix}_RESPONSE_TOO_LARGE"),
                format!("{message}. Ask for fewer entries (`limit`)"),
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
/// Permanent so durable retries never duplicate action runs, table records, or
/// trigger inbox leases.
pub fn outcome_unknown(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!(
            "{message}. Zapier may have already accepted the request (for example started an \
             action run or written table records); verify state before retrying"
        ),
    )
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

/// An error the host outbound proxy returned itself, not Zapier: its body has
/// a string `error` and string `code` (and no `errors` array).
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
                        "{message}. Check the Zapier SDK Client ID and Client Secret configured on \
                         the connection"
                    ),
                )
            } else {
                AgentError::transient(
                    format!("{prefix}_AUTH_UNAVAILABLE"),
                    format!(
                        "{message}. Credentials could not be resolved, so nothing was sent to \
                         Zapier"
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

/// Maps a non-2xx HTTP response from either the host proxy or Zapier into an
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
    let detail = parse_zapier_errors(&response.body);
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
    let mut err = match status {
        429 => AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
            .with_retry_after_ms(retry_after_ms(&response.headers)),
        500..=599 if is_read(method, path) => {
            AgentError::transient(format!("{prefix}_UPSTREAM_ERROR"), message)
        }
        500..=599 => outcome_unknown(prefix, message),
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
        404 => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message),
        _ => AgentError::permanent(format!("{prefix}_REQUEST_FAILED"), message),
    };
    if let Some(ref d) = detail {
        if let Some(code) = &d.first_code {
            err = err.with_attr("vendor_code", code.clone());
        }
        if let Some(source) = &d.first_source {
            err = err.with_attr("error_source", source.clone());
        }
    }
    err.with_attr("status_code", status.to_string())
        .with_attr("path", path)
}

/// Decodes a Zapier HTTP response into the capability's output type.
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

/// Looks up an HTTP response header case-insensitively and returns its trimmed value.
pub fn header<'a>(headers: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim())
        .filter(|value| !value.is_empty())
}

fn is_json(headers: &HashMap<String, String>) -> bool {
    header(headers, "content-type").is_none_or(|value| value.to_ascii_lowercase().contains("json"))
}

/// The host's `retry-after-ms` (set by its rate limiter) when present,
/// otherwise `Retry-After` in whole seconds; HTTP-date values are left to the
/// host's default backoff.
fn retry_after_ms(headers: &HashMap<String, String>) -> Option<u64> {
    header(headers, "retry-after-ms")
        .and_then(|value| value.parse::<u64>().ok())
        .or_else(|| {
            header(headers, "retry-after")
                .and_then(|value| value.parse::<u64>().ok())
                .map(|seconds| seconds.saturating_mul(1000))
        })
}

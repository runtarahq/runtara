// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request builder and error envelope generated capabilities call.
//!
//! Requests go through `runtara-http` with the step's connection id, so the
//! host resolves credentials and the store origin; the component never sees a
//! secret.
//!
//! PrestaShop 9 Admin API habits the spec does not state:
//!
//! - Every request sends `Accept: application/json` so API Platform responds
//!   with plain JSON rather than Hydra JSON-LD.
//! - Errors follow RFC 7807 / Symfony Problem Details (`title`, `detail`, and
//!   optional `violations: [{"propertyPath", "message"}]`) or OAuth2 errors
//!   (`error`, `error_description`, `hint`). Stores in debug mode attach a
//!   large PHP `trace`, which [`prestashop_error_message`] strips.
//! - HTTP 401 (bad/expired credentials) is reported separately from HTTP 403
//!   (valid credentials missing a required scope or blocked by policy).
//! - Non-idempotent writes (POST, PATCH, PUT, DELETE) are never marked
//!   transient on timeouts, 5xx, or unreadable responses: PrestaShop has no
//!   idempotency key, so durable retries would duplicate records or fail on
//!   already-applied mutations. See [`outcome_unknown`].

use std::collections::HashMap;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const TIMEOUT_MS: u64 = 30_000;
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
/// becomes `Some(None)` instead of collapsing into an absent field (`None`),
/// so a step can clear a nullable vendor field rather than leave it unchanged.
pub fn nullable<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Percent-encodes one path segment. `.` and `..` are encoded too: left as is,
/// URL resolution would turn them into "this" or "the parent" resource.
pub fn encode_path<T: ToString>(value: &T) -> String {
    let raw = value.to_string();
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

/// How a parameter value is written into a query string or a header.
pub trait ParamValue {
    fn to_param(&self) -> String;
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

display_param!(String, i32, i64, f32, f64, bool);

/// A list is comma-separated when sent as a single parameter.
impl<T: ParamValue> ParamValue for Vec<T> {
    fn to_param(&self) -> String {
        self.iter()
            .map(ParamValue::to_param)
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// A JSON object body built from the request-body fields a capability takes
/// as top-level inputs. Unset optional fields are left out.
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
        match serde_json::to_value(value) {
            Ok(value) => {
                self.fields.insert(name.to_string(), value);
            }
            Err(e) => {
                self.error.get_or_insert(e);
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

pub struct Request {
    method: &'static str,
    path: String,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
}

impl Request {
    /// `path` is relative to the connection's base URL, the store's address
    /// (every Admin API path begins with `/admin-api/`).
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

    /// Encodes a list as PHP indexed query keys: `name[0]=a`, `name[1]=b`.
    /// Each key is unique so `runtara-http`'s query map preserves every item.
    pub fn query_each<T: ParamValue>(mut self, name: &str, values: &[T]) -> Self {
        for (index, value) in values.iter().enumerate() {
            self.query
                .push((format!("{name}[{index}]"), value.to_param()));
        }
        self
    }

    pub fn query_each_opt<T: ParamValue>(self, name: &str, values: &Option<Vec<T>>) -> Self {
        match values {
            Some(values) => self.query_each(name, values),
            None => self,
        }
    }

    /// A free-form `deepObject` query parameter written the way PHP reads
    /// nested arrays: `filters[name]=t-shirt`, `filters[id][0]=1`. Empty
    /// objects and null values are omitted so PrestaShop applies no filter.
    pub fn query_object<T: Serialize>(mut self, name: &str, value: &T) -> Self {
        fn push(query: &mut Vec<(String, String)>, key: String, value: &Value) {
            match value {
                Value::Null => {}
                Value::Object(fields) => {
                    for (field, value) in fields {
                        push(query, format!("{key}[{field}]"), value);
                    }
                }
                Value::Array(items) => {
                    for (index, item) in items.iter().enumerate() {
                        push(query, format!("{key}[{index}]"), item);
                    }
                }
                Value::String(text) => query.push((key, text.clone())),
                other => query.push((key, other.to_string())),
            }
        }
        if let Ok(value @ Value::Object(_)) = serde_json::to_value(value) {
            push(&mut self.query, name.to_string(), &value);
        }
        self
    }

    pub fn query_object_opt<T: Serialize>(self, name: &str, value: &Option<T>) -> Self {
        match value {
            Some(value) => self.query_object(name, value),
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

    /// Sends the request through the connection and [`decode`]s the response.
    pub async fn send<T: DeserializeOwned>(
        self,
        connection: &RawConnection,
        prefix: &str,
    ) -> Result<T, AgentError> {
        let client = runtara_http::HttpClient::with_timeout(Duration::from_millis(TIMEOUT_MS));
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

        decode(&response, self.method, &self.path, prefix)
    }
}

/// Only `GET` requests are pure reads in PrestaShop's Admin API.
pub fn is_read(method: &str, _path: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
}

/// A request that got no response (a network error, timeout, or host transport
/// limit such as `HTTP_TOO_LARGE`). Only reads are transient; writes may
/// already have been applied.
pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    let message = format!("{prefix} {method} {path} failed: {cause}");
    if cause.contains("HTTP_TOO_LARGE") {
        if is_read(method, path) {
            return AgentError::permanent(
                format!("{prefix}_RESPONSE_TOO_LARGE"),
                format!("{message}. Reduce `limit` to request fewer records per page"),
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

/// A non-read request that got no answer, a 5xx, or an unreadable response:
/// PrestaShop may or may not have carried it out. Permanent so durable retries
/// never duplicate writes.
pub fn outcome_unknown(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!(
            "{message}. PrestaShop may have applied the change; check the store before retrying"
        ),
    )
}

/// Extracts a concise message from a PrestaShop / API Platform error body,
/// dropping Symfony debug stack traces.
///
/// Handles:
/// - Symfony / API Platform validation envelopes (`violations: [{propertyPath, message}]`)
/// - RFC 7807 / Symfony Problem Details (`detail` / `title` / `message`)
/// - OAuth2 token errors (`error`, `error_description`, `hint`)
pub fn prestashop_error_message(body: &[u8]) -> Option<String> {
    let body: Value = serde_json::from_slice(body).ok()?;
    let obj = body.as_object()?;

    if let Some(violations) = obj.get("violations").and_then(Value::as_array) {
        let parts: Vec<String> = violations
            .iter()
            .filter_map(|v| {
                let msg = v.get("message").and_then(Value::as_str)?.trim();
                if msg.is_empty() {
                    return None;
                }
                match v
                    .get("propertyPath")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                {
                    Some(path) => Some(format!("{path}: {msg}")),
                    None => Some(msg.to_string()),
                }
            })
            .collect();
        if !parts.is_empty() {
            return Some(parts.join("; "));
        }
    }

    if let Some(detail) = ["detail", "message", "error_description"]
        .iter()
        .find_map(|key| {
            obj.get(*key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
    {
        if let Some(hint) = obj
            .get("hint")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != detail)
        {
            return Some(format!("{detail} ({hint})"));
        }
        return Some(detail.to_string());
    }

    if let Some(title) = ["title", "error"].iter().find_map(|key| {
        obj.get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }) {
        return Some(title.to_string());
    }

    None
}

/// An error answered by the host outbound proxy rather than PrestaShop itself:
/// its JSON body carries `code` + string `error` without RFC 7807 `detail`/`title`.
fn proxy_error(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Option<AgentError> {
    let body: Value = serde_json::from_slice(&response.body).ok()?;
    if body.get("detail").is_some()
        || body.get("title").is_some()
        || !body.get("error").is_some_and(Value::is_string)
    {
        return None;
    }
    let status = response.status;
    let said = body["error"].as_str().unwrap_or_default().trim();
    let message = format_http_message(prefix, status, path, said);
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
                        "{message}. PrestaShop refused the API client credentials or requested scopes; check Client ID, Client Secret, and Scope in Advanced Parameters > Admin API"
                    ),
                )
            } else {
                AgentError::transient(
                    format!("{prefix}_AUTH_UNAVAILABLE"),
                    format!(
                        "{message}. Could not mint an access token from /admin-api/access_token, so nothing was sent to the endpoint"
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
            format!("{message}. Reduce `limit` to request fewer records per page"),
        ),
        _ => return None,
    };
    Some(
        err.with_attr("status_code", status.to_string())
            .with_attr("path", path),
    )
}

fn format_http_message(prefix: &str, status: u16, path: &str, detail: &str) -> String {
    let detail = detail.trim();
    if detail.is_empty() {
        format!("{prefix} HTTP {status} at {path}")
    } else {
        format!("{prefix} HTTP {status} at {path}: {detail}")
    }
}

/// Turns an HTTP response into the capability's typed output.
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
        let body: String = prestashop_error_message(&response.body)
            .unwrap_or_else(|| String::from_utf8_lossy(&response.body).trim().to_string())
            .chars()
            .take(ERROR_BODY_LIMIT)
            .collect();
        let message = format_http_message(prefix, status, path, &body);
        let err = match status {
            429 => AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
                .with_retry_after_ms(retry_after_ms(&response.headers)),
            500..=599 if is_read(method, path) => {
                AgentError::transient(format!("{prefix}_UPSTREAM_ERROR"), message)
            }
            500..=599 => outcome_unknown(prefix, message),
            401 => AgentError::permanent(
                format!("{prefix}_UNAUTHORIZED"),
                format!(
                    "{message}. Check the API client credentials in Advanced Parameters > Admin API"
                ),
            ),
            403 => AgentError::permanent(
                format!("{prefix}_FORBIDDEN"),
                format!(
                    "{message}. The API client or connection Scope does not grant permission for this endpoint"
                ),
            ),
            404 => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message),
            _ => AgentError::permanent(format!("{prefix}_REQUEST_FAILED"), message),
        };
        return Err(err
            .with_attr("status_code", status.to_string())
            .with_attr("path", path));
    }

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

fn header<'a>(headers: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim())
}

fn is_json(headers: &HashMap<String, String>) -> bool {
    header(headers, "content-type").is_none_or(|value| value.to_ascii_lowercase().contains("json"))
}

fn retry_after_ms(headers: &HashMap<String, String>) -> Option<u64> {
    header(headers, "retry-after-ms")
        .and_then(|value| value.parse::<u64>().ok())
        .or_else(|| {
            header(headers, "retry-after")
                .and_then(|value| value.parse::<u64>().ok())
                .map(|seconds| seconds.saturating_mul(1000))
        })
}

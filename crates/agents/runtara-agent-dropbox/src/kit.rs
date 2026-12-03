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

use std::collections::HashMap;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const TIMEOUT_MS: u64 = 30_000;
pub const CONTENT_TIMEOUT_MS: u64 = 60_000;
pub const MAX_CONTENT_TIMEOUT_MS: u64 = 120_000;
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
/// becomes `Some(None)` instead of collapsing into an absent field (`None`).
pub fn nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Encodes one path segment (percent-encoding everything outside RFC 3986
/// unreserved characters).
pub fn encode_path<T: ParamValue>(value: &T) -> String {
    let raw = value.to_param();
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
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

impl ParamValue for bool {
    fn to_param(&self) -> String {
        self.to_string()
    }
}

macro_rules! impl_display_param {
    ($($t:ty),+) => {
        $(
            impl ParamValue for $t {
                fn to_param(&self) -> String {
                    self.to_string()
                }
            }
        )+
    };
}

impl_display_param!(i32, i64, u32, u64, f32, f64);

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

/// Assembles a JSON object request body from flattened step inputs.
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
                Ok(v) => {
                    self.fields.insert(name.to_string(), v);
                }
                Err(e) => self.error = Some(e),
            }
        }
        self
    }

    pub fn field_opt<T: Serialize>(self, name: &str, value: &Option<T>) -> Self {
        match value {
            Some(v) => self.field(name, v),
            None => self,
        }
    }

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

pub struct Request {
    method: &'static str,
    path: String,
    endpoint: Option<&'static str>,
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    content_type: Option<&'static str>,
    timeout_ms: u64,
    max_response_bytes: Option<u64>,
}

impl Request {
    /// `path` is relative to the connection's base URL (or selected `endpoint`).
    pub fn new(method: &'static str, path: String) -> Self {
        Self {
            method,
            path,
            endpoint: None,
            query: Vec::new(),
            headers: Vec::new(),
            body: None,
            content_type: None,
            timeout_ms: TIMEOUT_MS,
            max_response_bytes: None,
        }
    }

    pub fn method(&self) -> &str {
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

    pub fn content_type(&self) -> Option<&str> {
        self.content_type
    }

    pub fn max_response_bytes_limit(&self) -> Option<u64> {
        self.max_response_bytes
    }

    pub fn configured_timeout_ms(&self) -> u64 {
        self.timeout_ms
    }

    pub fn body_bytes(&self) -> Option<&[u8]> {
        self.body.as_deref()
    }

    /// The JSON body, if one is set.
    pub fn body_json(&self) -> Option<Value> {
        self.body
            .as_ref()
            .and_then(|bytes| serde_json::from_slice(bytes).ok())
    }

    /// Routes the request to a descriptor-declared named endpoint (e.g. `"content"`).
    pub fn endpoint(mut self, name: &'static str) -> Self {
        self.endpoint = Some(name);
        self.timeout_ms = CONTENT_TIMEOUT_MS;
        self
    }

    /// Overrides the per-request timeout in milliseconds.
    pub fn timeout_ms(mut self, ms: u64) -> Self {
        self.timeout_ms = ms;
        self
    }

    /// Limits raw response bytes at the host boundary.
    pub fn max_response_bytes(mut self, limit: u64) -> Self {
        self.max_response_bytes = Some(limit);
        self
    }

    pub fn query<T: ParamValue>(mut self, name: &str, value: &T) -> Self {
        match value.list_items() {
            Some(items) => {
                for item in items {
                    self.query.push((name.to_string(), item));
                }
            }
            None => self.query.push((name.to_string(), value.to_param())),
        }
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
        self.content_type = Some("application/json");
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

    /// Sets a raw binary request body with an explicit `Content-Type`.
    pub fn raw_body(mut self, bytes: Vec<u8>, content_type: &'static str) -> Self {
        self.body = Some(bytes);
        self.content_type = Some(content_type);
        self
    }

    /// Sends the request through the connection and returns the raw HTTP
    /// response after checking for host-proxy and Dropbox error statuses.
    pub async fn send_raw(
        self,
        connection: &RawConnection,
        prefix: &str,
    ) -> Result<runtara_http::HttpResponse, AgentError> {
        let client = runtara_http::HttpClient::with_timeout(Duration::from_millis(self.timeout_ms));
        let mut builder = client
            .request(self.method, &self.path)
            .connection_id(&connection.connection_id);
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
        let response = builder
            .call_agent_async()
            .await
            .map_err(|e| network_error(self.method, &self.path, prefix, &e.to_string()))?;

        if !(200..300).contains(&response.status) {
            return Err(decode_error(&response, self.method, &self.path, prefix));
        }
        Ok(response)
    }

    /// Sends the request through the connection and [`decode`]s the JSON response.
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

/// Looks up a response header case-insensitively.
pub fn header<'a>(headers: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim())
}

fn is_json(headers: &HashMap<String, String>) -> bool {
    header(headers, "content-type")
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        .is_none_or(|media| {
            media.eq_ignore_ascii_case("application/json")
                || media
                    .rsplit_once('+')
                    .is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case("json"))
        })
}

fn retry_after_ms(headers: &HashMap<String, String>) -> Option<u64> {
    if let Some(ms) = header(headers, "retry-after-ms").and_then(|v| v.parse::<u64>().ok()) {
        return Some(ms);
    }
    let value = header(headers, "retry-after")?;
    let seconds: f64 = value.parse().ok()?;
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    let ms = (seconds * 1000.0).ceil();
    if ms >= u64::MAX as f64 {
        Some(u64::MAX)
    } else {
        Some(ms as u64)
    }
}

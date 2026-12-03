// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request builder and error envelope generated capabilities call.
//!
//! Requests go through `runtara-http` with the step's connection id (and, for
//! Lookup v2 / Verify v2 operations, the connection's named endpoint), so the
//! host resolves credentials and destination pinning; the component never sees
//! a secret.
//!
//! Twilio quirks handled here:
//! - Write endpoints take `application/x-www-form-urlencoded` bodies, with
//!   array fields repeated under the same key (`MediaUrl=...&MediaUrl=...`) and
//!   nested JSON objects serialized as JSON strings (`ChannelConfiguration`,
//!   `RateLimits`).
//! - Error responses carry `{"code": 21211, "message": "...", "more_info": "..."}`;
//!   [`twilio_error_info`] extracts those fields and keeps host-proxy errors
//!   (`proxy_error`) separate from upstream Twilio errors.
//! - Twilio has no idempotency key on `POST` writes (sending an SMS, placing a
//!   call, starting an OTP verification), so a timeout, network error, 5xx, or
//!   unreadable response on a non-`GET` request is reported as permanent
//!   `TWILIO_OUTCOME_UNKNOWN` rather than retried automatically.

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

    pub fn with_attr_value(mut self, key: &str, value: Value) -> Self {
        self.attributes.insert(key.to_string(), value);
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
    percent_encode(&raw)
}

/// RFC 3986 unreserved-safe percent encoding, valid for both path segments and
/// `application/x-www-form-urlencoded` keys/values.
fn percent_encode(raw: &str) -> String {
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

impl ParamValue for i32 {
    fn to_param(&self) -> String {
        self.to_string()
    }
}

impl ParamValue for i64 {
    fn to_param(&self) -> String {
        self.to_string()
    }
}

impl ParamValue for f64 {
    fn to_param(&self) -> String {
        self.to_string()
    }
}

impl ParamValue for Value {
    fn to_param(&self) -> String {
        match self {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        }
    }
}

impl<T: ParamValue> ParamValue for Vec<T> {
    fn to_param(&self) -> String {
        self.iter()
            .map(ParamValue::to_param)
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// A request body assembled from flattened step inputs.
#[derive(Debug, Default)]
pub struct Body {
    fields: serde_json::Map<String, Value>,
    envelope: Option<&'static str>,
    error: Option<String>,
}

impl Body {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn field<T: Serialize>(mut self, name: &str, value: &T) -> Self {
        match serde_json::to_value(value) {
            Ok(val) => {
                self.fields.insert(name.to_string(), val);
            }
            Err(e) if self.error.is_none() => self.error = Some(e.to_string()),
            Err(_) => {}
        }
        self
    }

    pub fn field_opt<T: Serialize>(self, name: &str, value: &Option<T>) -> Self {
        match value {
            Some(value) => self.field(name, value),
            None => self,
        }
    }

    pub fn envelope(mut self, name: &'static str) -> Self {
        self.envelope = Some(name);
        self
    }

    pub fn build(self, prefix: &str) -> Result<Value, AgentError> {
        if let Some(error) = self.error {
            return Err(AgentError::permanent(
                format!("{prefix}_INVALID_REQUEST"),
                error,
            ));
        }
        let body = Value::Object(self.fields);
        Ok(match self.envelope {
            Some(name) => serde_json::json!({ name: body }),
            None => body,
        })
    }
}

/// Encodes a JSON object into `application/x-www-form-urlencoded` bytes.
///
/// Array values repeat the key once per item (Twilio's wire format for
/// `MediaUrl`, `PersistentAction`, `StatusCallbackEvent`, etc.); nested JSON
/// objects are serialized as JSON strings (Twilio Verify's format for
/// `ChannelConfiguration` and `RateLimits`).
pub fn encode_form(value: &Value, prefix: &str) -> Result<Vec<u8>, AgentError> {
    let Some(map) = value.as_object() else {
        return Err(AgentError::permanent(
            format!("{prefix}_INVALID_REQUEST"),
            "form request body must be a JSON object",
        ));
    };
    let mut pairs = Vec::new();
    for (key, val) in map {
        push_form_field(&mut pairs, key, val, prefix)?;
    }
    Ok(pairs.join("&").into_bytes())
}

fn push_form_field(
    out: &mut Vec<String>,
    key: &str,
    val: &Value,
    prefix: &str,
) -> Result<(), AgentError> {
    let encoded_key = percent_encode(key);
    match val {
        Value::Null => out.push(format!("{encoded_key}=")),
        Value::String(s) => out.push(format!("{encoded_key}={}", percent_encode(s))),
        Value::Bool(b) => out.push(format!("{encoded_key}={b}")),
        Value::Number(n) => out.push(format!("{encoded_key}={}", percent_encode(&n.to_string()))),
        Value::Array(items) => {
            for item in items {
                push_form_field(out, key, item, prefix)?;
            }
        }
        Value::Object(_) => {
            let encoded = serde_json::to_string(val).map_err(|e| {
                AgentError::permanent(format!("{prefix}_INVALID_REQUEST"), e.to_string())
            })?;
            out.push(format!("{encoded_key}={}", percent_encode(&encoded)));
        }
    }
    Ok(())
}

/// One HTTP request to the vendor's API.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: &'static str,
    pub path: String,
    pub endpoint: Option<&'static str>,
    pub query: Vec<(String, String)>,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub content_type: Option<&'static str>,
}

impl Request {
    pub fn new(method: &'static str, path: String) -> Self {
        Self {
            method,
            path,
            endpoint: None,
            query: Vec::new(),
            headers: Vec::new(),
            body: None,
            content_type: None,
        }
    }

    /// Selects a named endpoint declared on the connection type (e.g. `lookups`, `verify`).
    pub fn endpoint(mut self, name: &'static str) -> Self {
        self.endpoint = Some(name);
        self
    }

    /// The JSON body, if one is set.
    pub fn body_json(&self) -> Option<Value> {
        if self.content_type != Some("application/json") {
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

    pub fn json_body(self, body: Body, prefix: &str) -> Result<Self, AgentError> {
        let value = body.build(prefix)?;
        self.json(&value, prefix)
    }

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

    /// Sends a form-urlencoded body assembled from flattened step inputs.
    pub fn form_body(mut self, body: Body, prefix: &str) -> Result<Self, AgentError> {
        let value = body.build(prefix)?;
        self.body = Some(encode_form(&value, prefix)?);
        self.content_type = Some("application/x-www-form-urlencoded");
        Ok(self)
    }

    /// Sends the request through the connection and [`decode`]s the response.
    pub async fn send<T: DeserializeOwned>(
        self,
        connection: &RawConnection,
        prefix: &str,
    ) -> Result<T, AgentError> {
        check_path(self.method, &self.path, prefix)?;
        let client = runtara_http::HttpClient::with_timeout(Duration::from_millis(TIMEOUT_MS));
        let mut builder = client
            .request(self.method, &self.path)
            .header("Accept", "application/json")
            .connection_id(&connection.connection_id);
        if let Some(endpoint) = self.endpoint {
            builder = builder.endpoint(endpoint);
        }
        for (name, value) in &self.query {
            builder = builder.query(name, value);
        }
        for (name, value) in &self.headers {
            builder = builder.header(name, value);
        }
        if let Some(body) = &self.body {
            if let Some(ct) = self.content_type {
                builder = builder.header("Content-Type", ct);
            }
            builder = builder.body_bytes(body);
        }
        let response = builder
            .call_agent_async()
            .await
            .map_err(|e| network_error(self.method, &self.path, prefix, &e.to_string()))?;

        decode(&response, self.method, &self.path, prefix)
    }
}

/// Refuses a path with an empty segment, or a `.` / `..` segment (including
/// percent-encoded `%2E`), which URL resolution would normalize onto another
/// resource.
pub fn check_path(method: &str, path: &str, prefix: &str) -> Result<(), AgentError> {
    let refuse = |reason: &str| {
        AgentError::permanent(
            format!("{prefix}_INVALID_INPUT"),
            format!("{prefix} {method} {path}: a path parameter is {reason}"),
        )
        .with_attr("path", path)
    };
    for segment in path.split('/').skip(1) {
        if segment.is_empty() || segment == ".json" {
            return Err(refuse("empty"));
        }
        let stem = segment.strip_suffix(".json").unwrap_or(segment);
        let dots = stem.to_ascii_lowercase().replace("%2e", ".");
        if dots == "." || dots == ".." {
            return Err(refuse("`.` or `..`"));
        }
    }
    Ok(())
}

/// A request that got no response (a network error or timeout). Only `GET`
/// reads are retried automatically; writes may have already been carried out.
pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    let message = format!("{prefix} {method} {path} failed: {cause}");
    if is_read(method) {
        AgentError::transient(format!("{prefix}_NETWORK_ERROR"), message)
    } else {
        outcome_unknown(prefix, message)
    }
}

fn is_read(method: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
}

/// A non-read request that got no response, a 5xx, or an unreadable 2xx body:
/// Twilio may have already sent the SMS, placed the call, or triggered an OTP.
/// Permanent, so durable retries never duplicate external messages or charges.
pub fn outcome_unknown(prefix: &str, message: String) -> AgentError {
    AgentError::permanent(
        format!("{prefix}_OUTCOME_UNKNOWN"),
        format!(
            "{message}. Twilio may have already carried out the request (e.g. sent a message, \
             placed a call, or started a verification); inspect existing records before retrying"
        ),
    )
}

/// An error answered by the host outbound proxy itself rather than Twilio.
fn proxy_error(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Option<AgentError> {
    let body: Value = serde_json::from_slice(&response.body).ok()?;
    if !body.get("error").is_some_and(Value::is_string) {
        return None;
    }
    let code = body.get("code")?.as_str()?;
    let status = response.status;
    let said = body["error"].as_str().unwrap_or_default();
    let message = format!("{prefix} HTTP {status} at {path}: {said}");
    let err = match code {
        "CONNECTION_NOT_FOUND" => AgentError::permanent(
            format!("{prefix}_MISSING_CONNECTION"),
            format!("{message}. The step's connection does not exist"),
        ),
        "CREDENTIAL_RESOLUTION_FAILED" => {
            if body
                .get("permanent")
                .and_then(Value::as_bool)
                .unwrap_or(true)
            {
                AgentError::permanent(
                    format!("{prefix}_UNAUTHORIZED"),
                    format!("{message}. Check the Twilio connection's Account SID and Auth Token"),
                )
            } else {
                AgentError::transient(
                    format!("{prefix}_AUTH_UNAVAILABLE"),
                    format!(
                        "{message}. Credentials were unavailable, so nothing was sent to Twilio"
                    ),
                )
            }
        }
        "NAMED_ENDPOINT_REJECTED" => AgentError::permanent(
            format!("{prefix}_ENDPOINT_REJECTED"),
            format!("{message}. Check that the connection is a `twilio_credentials` connection"),
        ),
        "RESPONSE_TOO_LARGE" if !is_read(method) => outcome_unknown(prefix, message),
        "RESPONSE_TOO_LARGE" => AgentError::permanent(
            format!("{prefix}_RESPONSE_TOO_LARGE"),
            format!("{message}. Ask for a smaller `PageSize`"),
        ),
        _ => return None,
    };
    Some(
        err.with_attr("status_code", status.to_string())
            .with_attr("path", path),
    )
}

/// Structured fields from a Twilio JSON error body
/// (`{"code": 21211, "message": "...", "more_info": "..."}`).
struct TwilioErrorInfo {
    code: Option<i64>,
    message: String,
    more_info: Option<String>,
}

fn twilio_error_info(body: &[u8]) -> Option<TwilioErrorInfo> {
    let parsed: Value = serde_json::from_slice(body).ok()?;
    let message = parsed.get("message")?.as_str()?.trim();
    if message.is_empty() {
        return None;
    }
    Some(TwilioErrorInfo {
        code: parsed.get("code").and_then(Value::as_i64),
        message: message.to_owned(),
        more_info: parsed
            .get("more_info")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    })
}

/// Turns a response into the capability's output.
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
        let info = twilio_error_info(&response.body);
        let detail = match &info {
            Some(TwilioErrorInfo {
                code: Some(code),
                message,
                ..
            }) => format!("{message} (Twilio error {code})"),
            Some(TwilioErrorInfo {
                code: None,
                message,
                ..
            }) => message.clone(),
            None => String::from_utf8_lossy(&response.body)
                .chars()
                .take(ERROR_BODY_LIMIT)
                .collect(),
        };
        let message = format!("{prefix} HTTP {status} at {path}: {detail}");
        let twilio_code = info.as_ref().and_then(|i| i.code);
        let err = match status {
            // Twilio Verify uses HTTP 429 for both transient account throttling
            // (20429) and permanent per-verification attempt lockouts (60202
            // max check attempts, 60203 max send attempts).
            429 if matches!(twilio_code, Some(60202 | 60203)) => {
                AgentError::permanent(format!("{prefix}_VERIFY_MAX_ATTEMPTS"), message)
            }
            429 => AgentError::transient(format!("{prefix}_RATE_LIMITED"), message)
                .with_retry_after_ms(retry_after_ms(&response.headers)),
            500..=599 if is_read(method) => {
                AgentError::transient(format!("{prefix}_UPSTREAM_ERROR"), message)
            }
            500..=599 => outcome_unknown(prefix, message),
            401 => AgentError::permanent(format!("{prefix}_UNAUTHORIZED"), message),
            403 => AgentError::permanent(format!("{prefix}_FORBIDDEN"), message),
            404 => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message),
            _ => AgentError::permanent(format!("{prefix}_REQUEST_FAILED"), message),
        };
        let mut err = err
            .with_attr("status_code", status.to_string())
            .with_attr("path", path);
        if let Some(info) = info {
            if let Some(code) = info.code {
                err = err.with_attr_value("twilio_code", Value::from(code));
            }
            if let Some(more_info) = info.more_info {
                err = err.with_attr("more_info", more_info);
            }
        }
        return Err(err);
    }

    let invalid = |e: serde_json::Error| {
        let message = format!("{prefix} {method} {path}: {e}");
        if is_read(method) {
            return AgentError::permanent(format!("{prefix}_INVALID_RESPONSE"), message);
        }
        outcome_unknown(prefix, message)
    };
    let text = String::from_utf8_lossy(&response.body);
    if text.trim().is_empty() {
        return serde_json::from_value(Value::Null)
            .or_else(|_| serde_json::from_value(Value::Object(Default::default())))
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
    header(headers, "content-type").is_none_or(|value| value.contains("json"))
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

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
            format!("{prefix} capability invoked without a connection — add one in the step configuration"),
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

    /// The items of a list, each as text; `None` for a single value. A list
    /// goes into the query as its key once per item (see [`Request::query`]).
    fn list_items(&self) -> Option<Vec<String>> {
        None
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

display_param!(String, i32, i64, f32, f64, bool);

/// A list in a header is comma-separated; in a query, see [`Request::query`].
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

    /// Moves the fields set so far into one object: `{"ticket": {...}}` for a
    /// vendor that wraps its request bodies.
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
    query: Vec<(String, String)>,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
}

impl Request {
    /// `path` is relative to the connection's base URL.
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

    /// A list repeats the key, once per item: `ids=1&ids=2`.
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

    /// An exploded array parameter: the name once per item, as written
    /// (`include[]=lines&include[]=allowed_gateways`).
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

    /// A free-form `deepObject` parameter, as FreshBooks reads its `search`:
    /// `name[key]=value` per key, and `name[key][]=value` per item of a list,
    /// so `{"customerid": 7, "invoiceids": [1, 2]}` is
    /// `search[customerid]=7&search[invoiceids][]=1&search[invoiceids][]=2`.
    /// FreshBooks refuses a list with indexed keys (`[0]`). A nested object
    /// nests its keys the same way. Null values are left out, and an empty
    /// object sends nothing.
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
                    for item in items {
                        push(query, format!("{key}[]"), item);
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

fn header<'a>(headers: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim())
}

fn is_json(headers: &HashMap<String, String>) -> bool {
    header(headers, "content-type").is_none_or(|value| value.contains("json"))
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

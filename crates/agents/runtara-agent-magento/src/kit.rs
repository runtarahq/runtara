// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Magento HTTP request builder and response decoding.

pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, Empty2xx, ParamValue, Protocol, QueryObjectStyle,
    RawConnection, default_retry_after_ms as retry_after_ms, encode_path, header, is_json,
    nullable, require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub struct Magento;
pub type Request = runtara_agent_kit::Request<Magento>;

fn is_read(method: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
}

impl Protocol for Magento {
    const QUERY_OBJECT_STYLE: QueryObjectStyle = QueryObjectStyle::IndexedOrEmpty;
    const EXPLODE_QUERY_LISTS: bool = true;
    const INDEXED_QUERY_LISTS: bool = true;
    const EMPTY_2XX: Empty2xx = Empty2xx::NullOrArray;

    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (an invoice or a shipment created, a refund issued); check before sending it again"
    }

    fn can_resend(
        method: &str,
        _path: &str,
        _headers: &[(String, String)],
        _graphql: Option<runtara_agent_kit::Graphql>,
    ) -> bool {
        is_read(method)
    }

    fn write_record_id(body: &[u8]) -> Option<(&'static str, String)> {
        let parsed: Value = serde_json::from_slice(body).ok()?;
        let id = match &parsed {
            Value::Number(_) | Value::String(_) => &parsed,
            _ => parsed.get("id")?,
        };
        match id {
            Value::String(id) => Some(("id", id.clone())),
            Value::Number(id) => Some(("id", id.to_string())),
            _ => None,
        }
    }

    fn format_error_body(_status: u16, body: &[u8]) -> String {
        magento_error_message(body)
            .unwrap_or_else(|| String::from_utf8_lossy(body).into_owned())
            .chars()
            .take(ERROR_BODY_LIMIT)
            .collect()
    }

    fn decode_error(
        response: &runtara_http::HttpResponse,
        method: &str,
        path: &str,
        prefix: &str,
        resendable: bool,
    ) -> AgentError {
        let status = response.status;
        if matches!(status, 401 | 403 | 404) {
            let body = Self::format_error_body(status, &response.body);
            let message = runtara_agent_kit::format_http_message(prefix, status, path, &body);
            let err = match status {
                401 | 403 => AgentError::permanent(
                    format!("{prefix}_UNAUTHORIZED"),
                    format!(
                        "{message}. The integration may lack access to this resource                          (System > Extensions > Integrations > API), or the store may not take                          integration access tokens as Bearer tokens (Stores > Configuration >                          Services > OAuth > Consumer Settings)"
                    ),
                ),
                _ => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message),
            };
            return err
                .with_attr("status_code", status.to_string())
                .with_attr("path", path);
        }
        runtara_agent_kit::default_decode_error::<Self>(response, method, path, prefix, resendable)
    }

    fn decode_success<T: DeserializeOwned>(
        response: &runtara_http::HttpResponse,
        method: &str,
        path: &str,
        prefix: &str,
        resendable: bool,
    ) -> Result<T, AgentError> {
        match runtara_agent_kit::default_decode_success::<Self, T>(
            response, method, path, prefix, resendable,
        ) {
            Ok(value) => Ok(value),
            Err(err) => {
                // Magento answers a new invoice's, shipment's or credit memo's id as
                // a string (`"6"`), where its schema says integer.
                if let Some(num) = quoted_number(&response.body)
                    && let Ok(value) = serde_json::from_value(num)
                {
                    return Ok(value);
                }
                Err(err)
            }
        }
    }
}

/// What a Magento error says, with its placeholders filled in (`%1`, `%name`)
/// and any developer `trace` dropped.
pub fn magento_error_message(body: &[u8]) -> Option<String> {
    fn fill(message: &str, parameters: Option<&Value>) -> String {
        let mut text = message.to_string();
        let mut named: Vec<(String, String)> = match parameters {
            Some(Value::Array(values)) => values
                .iter()
                .enumerate()
                .map(|(index, value)| (format!("{}", index + 1), plain(value)))
                .collect(),
            Some(Value::Object(fields)) => fields
                .iter()
                .map(|(name, value)| (name.clone(), plain(value)))
                .collect(),
            _ => Vec::new(),
        };
        named.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
        for (name, value) in named {
            text = text.replace(&format!("%{name}"), &value);
        }
        text
    }
    fn plain(value: &Value) -> String {
        match value {
            Value::String(text) => text.clone(),
            other => other.to_string(),
        }
    }
    let body: Value = serde_json::from_slice(body).ok()?;
    let message = body.get("message")?.as_str()?;
    let mut text = fill(message, body.get("parameters"));
    for error in body
        .get("errors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(message) = error.get("message").and_then(Value::as_str) {
            text.push_str("; ");
            text.push_str(&fill(message, error.get("parameters")));
        }
    }
    Some(text)
}

/// The number a body that is one JSON string holds, as `"6"` holds 6.
fn quoted_number(body: &[u8]) -> Option<Value> {
    match serde_json::from_slice::<Value>(body).ok()? {
        Value::String(text) => match serde_json::from_str::<Value>(text.trim()).ok()? {
            number @ Value::Number(_) => Some(number),
            _ => None,
        },
        _ => None,
    }
}

pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    Magento::decode(response, method, path, prefix, is_read(method))
}

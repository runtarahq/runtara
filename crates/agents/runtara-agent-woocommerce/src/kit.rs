// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! WooCommerce HTTP request builder and response decoding.

pub use runtara_agent_kit::{
    AgentError, Body, ERROR_BODY_LIMIT, Empty2xx, ParamValue, Protocol, RawConnection,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub struct WooCommerce;
pub type Request = runtara_agent_kit::Request<WooCommerce>;

fn is_read(method: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
}

impl Protocol for WooCommerce {
    const EXPLODE_QUERY_LISTS: bool = true;
    const INDEXED_QUERY_LISTS: bool = true;
    const EMPTY_2XX: Empty2xx = Empty2xx::NullOrArray;

    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (an order or a product created, a refund issued); check before sending it again"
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
        match parsed.get("id")? {
            Value::String(id) => Some(("id", id.clone())),
            Value::Number(id) => Some(("id", id.to_string())),
            _ => None,
        }
    }

    fn format_error_body(_status: u16, body: &[u8]) -> String {
        woocommerce_error_message(body)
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
                        "{message}. Check the connection's consumer key and secret, that the key's                          permissions allow this (Read/Write for a change; WooCommerce > Settings >                          Advanced > REST API), and that the store URL is HTTPS: WooCommerce ignores                          a key sent over plain HTTP"
                    ),
                ),
                404 if response_code(&response.body).as_deref() == Some("rest_no_route") => {
                    AgentError::permanent(
                        format!("{prefix}_NOT_FOUND"),
                        format!(
                            "{message}. The store has no such API route: check that WooCommerce is                              active and that WordPress > Settings > Permalinks is anything but Plain"
                        ),
                    )
                }
                _ => AgentError::permanent(format!("{prefix}_NOT_FOUND"), message),
            };
            return err
                .with_attr("status_code", status.to_string())
                .with_attr("path", path);
        }
        runtara_agent_kit::default_decode_error::<Self>(response, method, path, prefix, resendable)
    }
}

/// What a WordPress REST error says: its `message` and `code`, followed by the
/// reason given for each refused argument (`data.params`).
pub fn woocommerce_error_message(body: &[u8]) -> Option<String> {
    let body: Value = serde_json::from_slice(body).ok()?;
    let message = body.get("message")?.as_str()?;
    let mut text = match body.get("code").and_then(Value::as_str) {
        Some(code) => format!("{message} ({code})"),
        None => message.to_string(),
    };
    if let Some(Value::Object(params)) = body.pointer("/data/params") {
        for reason in params.values().filter_map(Value::as_str) {
            text.push_str(": ");
            text.push_str(reason);
        }
    }
    Some(text)
}

fn response_code(body: &[u8]) -> Option<String> {
    let body: Value = serde_json::from_slice(body).ok()?;
    Some(body.get("code")?.as_str()?.to_string())
}

pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    WooCommerce::decode(response, method, path, prefix, is_read(method))
}

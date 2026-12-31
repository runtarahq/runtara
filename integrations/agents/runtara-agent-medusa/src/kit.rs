// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Medusa HTTP request builder and response decoding.
//!
//! Every write of the Admin API is a POST (an update too), so only GET is
//! safe to repeat on transport/5xx errors. Unreadable 2xx write responses
//! surface `OUTCOME_UNKNOWN` with the record's `id` attribute when present.

pub use runtara_agent_kit::{
    AgentError, Body, ParamValue, Protocol, RawConnection,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

/// An id as the vendor writes it: a number or a string.
fn id_text(value: &Value) -> Option<String> {
    match value {
        Value::Number(number) => Some(number.to_string()),
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        _ => None,
    }
}

pub struct Medusa;
pub type Request = runtara_agent_kit::Request<Medusa>;

fn is_read(method: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
}

fn safe_to_repeat(method: &str) -> bool {
    is_read(method)
}

impl Protocol for Medusa {
    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (an order fulfilled, shipped or cancelled, a payment captured or refunded, a record created or changed); check before sending it again"
    }

    fn can_resend(
        method: &str,
        _path: &str,
        _headers: &[(String, String)],
        _graphql: Option<runtara_agent_kit::Graphql>,
    ) -> bool {
        safe_to_repeat(method)
    }

    fn write_record_id(body: &[u8]) -> Option<(&'static str, String)> {
        let parsed: Value = serde_json::from_slice(body).ok()?;
        // The record is under its type's name (`order`, `customer`).
        parsed
            .as_object()?
            .values()
            .find_map(|record| record.get("id").and_then(id_text))
            .map(|id| ("id", id))
    }

    fn decode_success<T: DeserializeOwned>(
        response: &runtara_http::HttpResponse,
        method: &str,
        path: &str,
        prefix: &str,
        _resendable: bool,
    ) -> Result<T, AgentError> {
        runtara_agent_kit::default_decode_success::<Self, T>(
            response,
            method,
            path,
            prefix,
            is_read(method),
        )
    }
}

pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    runtara_agent_kit::network_error::<Medusa>(method, path, prefix, cause, safe_to_repeat(method))
}

pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    Medusa::decode(response, method, path, prefix, safe_to_repeat(method))
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Chatwoot HTTP request builder and response decoding.
//!
//! GET, PUT, PATCH and DELETE are safe to repeat on transport/5xx errors; POST
//! (a contact, a conversation or a message created, a status toggled) and
//! unknown methods are never retried. Unreadable 2xx write responses surface
//! `OUTCOME_UNKNOWN` with the record's `id` attribute when present.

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

pub struct Chatwoot;
pub type Request = runtara_agent_kit::Request<Chatwoot>;

fn is_read(method: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
}

fn safe_to_repeat(method: &str) -> bool {
    is_read(method)
        || method.eq_ignore_ascii_case("PUT")
        || method.eq_ignore_ascii_case("PATCH")
        || method.eq_ignore_ascii_case("DELETE")
}

impl Protocol for Chatwoot {
    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (a contact, conversation or message created or changed); check before sending it again"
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
        // A message or a conversation answers itself; a contact, under
        // `payload.contact`.
        ["/id", "/payload/contact/id", "/payload/id"]
            .iter()
            .find_map(|pointer| parsed.pointer(pointer).and_then(id_text))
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
    runtara_agent_kit::network_error::<Chatwoot>(
        method,
        path,
        prefix,
        cause,
        safe_to_repeat(method),
    )
}

pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    Chatwoot::decode(response, method, path, prefix, safe_to_repeat(method))
}

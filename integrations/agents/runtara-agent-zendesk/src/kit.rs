// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Zendesk HTTP request builder and response decoding.
//!
//! Only GET and DELETE are safe to repeat on transport/5xx errors; PUT can
//! append comments or identities, and POST creates records. Unreadable 2xx
//! write responses always surface `OUTCOME_UNKNOWN` with the record `id`.

pub use runtara_agent_kit::{
    AgentError, Body, ParamValue, Protocol, RawConnection,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub struct Zendesk;
pub type Request = runtara_agent_kit::Request<Zendesk>;

fn is_read(method: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
}

fn safe_to_repeat(method: &str) -> bool {
    is_read(method) || method.eq_ignore_ascii_case("DELETE")
}

impl Protocol for Zendesk {
    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (a ticket, user or organization created or changed, a comment added); check before sending it again"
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
        let id = ["ticket", "user", "organization"]
            .iter()
            .find_map(|record| parsed.get(*record)?.get("id")?.as_u64())?;
        Some(("id", id.to_string()))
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
    runtara_agent_kit::network_error::<Zendesk>(method, path, prefix, cause, safe_to_repeat(method))
}

pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    Zendesk::decode(response, method, path, prefix, safe_to_repeat(method))
}

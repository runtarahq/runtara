// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Exa HTTP request builder and response decoding.
//!
//! GET and DELETE, and the POSTs that only read (`/search`, `/contents`,
//! `/answer`), are safe to repeat on transport/5xx errors; creating an agent
//! run (and cancelling one) is never retried. An unreadable 2xx write response
//! surfaces `OUTCOME_UNKNOWN` with the run `id` attribute when present.

pub use runtara_agent_kit::{
    AgentError, Body, ParamValue, Protocol, RawConnection,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub struct Exa;
pub type Request = runtara_agent_kit::Request<Exa>;

const READ_POSTS: &[&str] = &["/search", "/contents", "/answer"];

fn is_read(method: &str, path: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
        || (method.eq_ignore_ascii_case("POST") && READ_POSTS.contains(&path))
}

fn safe_to_repeat(method: &str, path: &str) -> bool {
    is_read(method, path) || method.eq_ignore_ascii_case("DELETE")
}

impl Protocol for Exa {
    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (an agent run started or cancelled); check before sending it again"
    }

    fn can_resend(
        method: &str,
        path: &str,
        _headers: &[(String, String)],
        _graphql: Option<runtara_agent_kit::Graphql>,
    ) -> bool {
        safe_to_repeat(method, path)
    }

    fn write_record_id(body: &[u8]) -> Option<(&'static str, String)> {
        let parsed: Value = serde_json::from_slice(body).ok()?;
        Some(("id", parsed.get("id")?.as_str()?.to_string()))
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
            is_read(method, path),
        )
    }
}

pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    runtara_agent_kit::network_error::<Exa>(
        method,
        path,
        prefix,
        cause,
        safe_to_repeat(method, path),
    )
}

pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    Exa::decode(response, method, path, prefix, safe_to_repeat(method, path))
}

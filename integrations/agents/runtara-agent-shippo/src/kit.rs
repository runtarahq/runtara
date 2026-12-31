// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shippo HTTP request builder and response decoding.
//!
//! Only GET reads are retried when an outcome is unknown: Shippo documents no
//! idempotency key for label purchases.

pub use runtara_agent_kit::{
    AgentError, Body, ParamValue, Protocol, RawConnection,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub struct Shippo;
pub type Request = runtara_agent_kit::Request<Shippo>;

impl Protocol for Shippo {
    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (a label purchased, a pickup scheduled, a refund requested); check before sending it again"
    }

    fn can_resend(
        method: &str,
        _path: &str,
        _headers: &[(String, String)],
        _graphql: Option<runtara_agent_kit::Graphql>,
    ) -> bool {
        method.eq_ignore_ascii_case("GET")
    }

    fn write_record_id(body: &[u8]) -> Option<(&'static str, String)> {
        let parsed: Value = serde_json::from_slice(body).ok()?;
        let id = parsed.get("object_id")?.as_str()?;
        Some(("object_id", id.to_string()))
    }
}

pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    Shippo::decode(
        response,
        method,
        path,
        prefix,
        method.eq_ignore_ascii_case("GET"),
    )
}

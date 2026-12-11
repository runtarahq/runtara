// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The request builder and error envelope generated capabilities call.
//!
//! Requests go through `runtara-http` with the step's connection id, so the
//! host resolves credentials and the destination; the component never sees a
//! secret. Only GET reads are retried when an outcome is unknown, because UPS
//! documents no idempotency key for label/shipment creation.

pub use runtara_agent_kit::{
    AgentError, Body, ParamValue, Protocol, RawConnection,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};

pub struct Ups;
pub type Request = runtara_agent_kit::Request<Ups>;

impl Protocol for Ups {
    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (a shipment created, a pickup scheduled); check before sending it again"
    }

    fn can_resend(
        method: &str,
        _path: &str,
        _headers: &[(String, String)],
        _graphql: Option<runtara_agent_kit::Graphql>,
    ) -> bool {
        method.eq_ignore_ascii_case("GET")
    }
}

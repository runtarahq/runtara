// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Jira HTTP request builder and response decoding.
//!
//! Detects Jira's anonymous-fallback `X-Seraph-LoginReason` rejection even on
//! 2xx responses and treats HTTP 409 conflicts as transient.

use std::collections::HashMap;

pub use runtara_agent_kit::{
    AgentError, Body, ParamValue, Protocol, RawConnection,
    default_retry_after_ms as retry_after_ms, encode_path, header, is_json, nullable,
    require_connection,
};
use serde::de::DeserializeOwned;

pub struct Jira;
pub type Request = runtara_agent_kit::Request<Jira>;

fn is_read(method: &str) -> bool {
    method.eq_ignore_ascii_case("GET")
}

/// Whether Jira rejected the connection's credentials (treating the call as
/// anonymous even when it answers 200).
fn login_failed(headers: &HashMap<String, String>) -> bool {
    header(headers, "x-seraph-loginreason").is_some_and(|reason| {
        reason.contains("AUTHENTICATED_FAILED") || reason.contains("AUTHENTICATION_DENIED")
    })
}

impl Protocol for Jira {
    fn outcome_unknown_hint() -> &'static str {
        "It may have been carried out (an issue, comment or worklog created); check before sending it again"
    }

    fn can_resend(
        method: &str,
        _path: &str,
        _headers: &[(String, String)],
        _graphql: Option<runtara_agent_kit::Graphql>,
    ) -> bool {
        is_read(method)
    }

    fn decode_error(
        response: &runtara_http::HttpResponse,
        method: &str,
        path: &str,
        prefix: &str,
        resendable: bool,
    ) -> AgentError {
        if response.status == 409 {
            let body = runtara_agent_kit::truncate_body(&response.body);
            let message = runtara_agent_kit::format_http_message(prefix, 409, path, &body);
            return AgentError::transient(format!("{prefix}_CONFLICT"), message)
                .with_attr("status_code", "409")
                .with_attr("path", path);
        }
        runtara_agent_kit::default_decode_error::<Self>(response, method, path, prefix, resendable)
    }

    fn decode<T: DeserializeOwned>(
        response: &runtara_http::HttpResponse,
        method: &str,
        path: &str,
        prefix: &str,
        resendable: bool,
    ) -> Result<T, AgentError> {
        if login_failed(&response.headers) {
            return Err(AgentError::permanent(
                format!("{prefix}_UNAUTHORIZED"),
                format!(
                    "{prefix} rejected the connection's credentials at {path}:                      check its email and API token, which may have expired"
                ),
            )
            .with_attr("status_code", response.status.to_string())
            .with_attr("path", path));
        }
        if !(200..300).contains(&response.status) {
            return Err(Self::decode_error(
                response, method, path, prefix, resendable,
            ));
        }
        Self::decode_success(response, method, path, prefix, resendable)
    }
}

pub fn network_error(method: &str, path: &str, prefix: &str, cause: &str) -> AgentError {
    runtara_agent_kit::network_error::<Jira>(method, path, prefix, cause, is_read(method))
}

pub fn decode<T: DeserializeOwned>(
    response: &runtara_http::HttpResponse,
    method: &str,
    path: &str,
    prefix: &str,
) -> Result<T, AgentError> {
    Jira::decode(response, method, path, prefix, is_read(method))
}

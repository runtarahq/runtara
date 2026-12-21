// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Refusals of work a tenant may not start now: over one of its limits
//! ([`crate::limits`]), or not served (its status).
//!
//! Every such refusal goes through [`Refusal`], so its stable `code`, status
//! and JSON body are defined once. REST handlers return it (it implements
//! `IntoResponse`); MCP tools call [`Refusal::to_rmcp_error`], which carries
//! the same body in the error's `data`.

use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::limits::Limit;

/// Default Retry-After delay (in seconds) for transient limit refusals when
/// the limiter does not compute an exact reset interval.
const DEFAULT_RETRY_AFTER_SECONDS: u64 = 30;

/// Stable error codes in the response body.
pub mod codes {
    pub const LIMIT_EXCEEDED: &str = "LIMIT_EXCEEDED";
    pub const TENANT_NOT_READY: &str = "TENANT_NOT_READY";
    pub const TENANT_STATUS_UNAVAILABLE: &str = "TENANT_STATUS_UNAVAILABLE";
}

/// Why work was refused.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Refusal {
    /// The request would go over one of the tenant's limits. Wire `code`:
    /// `LIMIT_EXCEEDED`; HTTP 429 for a rate or the runs in flight, which
    /// pass, else 403.
    LimitExceeded {
        limit: Limit,
        /// The limit's value.
        maximum: u64,
        /// When a rate limit has a token again, in whole seconds.
        retry_after_seconds: Option<u64>,
    },

    /// The tenant's status says it is not served now: not yet provisioned,
    /// or suspended. Wire `code`: `TENANT_NOT_READY`.
    TenantNotReady,

    /// The tenant's status could not be read, so it is not served (fails
    /// closed). Wire `code`: `TENANT_STATUS_UNAVAILABLE`; HTTP 503.
    TenantStatusUnavailable,
}

impl Refusal {
    /// Over `limit`, whose value is `maximum`.
    pub fn limit_exceeded(limit: Limit, maximum: u64) -> Self {
        Refusal::LimitExceeded {
            limit,
            maximum,
            retry_after_seconds: None,
        }
    }

    /// Stable wire `code` string.
    pub const fn code(&self) -> &'static str {
        match self {
            Refusal::LimitExceeded { .. } => codes::LIMIT_EXCEEDED,
            Refusal::TenantNotReady => codes::TENANT_NOT_READY,
            Refusal::TenantStatusUnavailable => codes::TENANT_STATUS_UNAVAILABLE,
        }
    }

    /// The HTTP status it answers with.
    pub fn status(&self) -> StatusCode {
        match self {
            Refusal::LimitExceeded { limit, .. } if limit.is_transient() => {
                StatusCode::TOO_MANY_REQUESTS
            }
            Refusal::TenantStatusUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::FORBIDDEN,
        }
    }

    /// When to try again, in seconds, for a refusal that passes.
    fn retry_after(&self) -> Option<u64> {
        match self {
            Refusal::LimitExceeded {
                limit,
                retry_after_seconds,
                ..
            } if limit.is_transient() => {
                Some(retry_after_seconds.unwrap_or_else(|| DEFAULT_RETRY_AFTER_SECONDS))
            }
            _ => None,
        }
    }

    /// Short summary, the body's `error`.
    pub const fn error_summary(&self) -> &'static str {
        match self {
            Refusal::LimitExceeded { .. } => "Limit exceeded",
            Refusal::TenantNotReady => "Tenant not served",
            Refusal::TenantStatusUnavailable => "Tenant status unavailable",
        }
    }

    /// The body's `message`.
    pub fn message(&self) -> String {
        match self {
            Refusal::LimitExceeded { limit, maximum, .. } => format!(
                "This tenant has reached its {} limit ({maximum}).",
                limit.name()
            ),
            Refusal::TenantNotReady => {
                "This tenant is not served now: it is not ready, or it is suspended.".into()
            }
            Refusal::TenantStatusUnavailable => {
                "This tenant's status cannot be read, so it is not served.".into()
            }
        }
    }

    /// The JSON body: `error`, `code` and `message`, and for a limit its
    /// `limit` and `maximum` (and `retryAfterSeconds` for one that passes).
    pub fn json_body(&self) -> Value {
        let mut body = json!({
            "error": self.error_summary(),
            "code": self.code(),
            "message": self.message(),
        });
        if let Refusal::LimitExceeded { limit, maximum, .. } = self {
            body["limit"] = json!(limit.name());
            body["maximum"] = json!(maximum);
            if let Some(seconds) = self.retry_after() {
                body["retryAfterSeconds"] = json!(seconds);
            }
        }
        body
    }

    /// For an MCP tool: JSON-RPC's own `code` is `INVALID_REQUEST`, and the
    /// body above, with its stable `code`, travels in `data`.
    pub fn to_rmcp_error(&self) -> rmcp::ErrorData {
        let tenant = runtara_store_postgres::tenant_scope::current();
        self.audit_log(
            tenant
                .as_deref()
                .or(crate::config::try_tenant_id())
                .unwrap_or("<unset>"),
        );
        rmcp::ErrorData::new(
            rmcp::model::ErrorCode::INVALID_REQUEST,
            self.message(),
            Some(self.json_body()),
        )
    }

    /// One `warn` line for the refusal.
    pub fn audit_log(&self, tenant_id: &str) {
        let (limit, maximum) = match self {
            Refusal::LimitExceeded { limit, maximum, .. } => (Some(limit.name()), Some(*maximum)),
            _ => (None, None),
        };
        tracing::warn!(
            code = self.code(),
            tenant_id,
            limit = ?limit,
            maximum = ?maximum,
            "work refused"
        );
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let tenant = runtara_store_postgres::tenant_scope::current();
        self.audit_log(
            tenant
                .as_deref()
                .or(crate::config::try_tenant_id())
                .unwrap_or("<unset>"),
        );
        let mut response = (self.status(), Json(self.json_body())).into_response();
        // A 429 without `Retry-After` invites the client to hammer a server
        // that is at its limit.
        if let Some(seconds) = self.retry_after() {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    #[test]
    fn a_tenant_not_served_is_refused_403_and_an_unread_status_503() {
        assert_eq!(Refusal::TenantNotReady.code(), "TENANT_NOT_READY");
        assert_eq!(Refusal::TenantNotReady.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            Refusal::TenantStatusUnavailable.code(),
            "TENANT_STATUS_UNAVAILABLE"
        );
        assert_eq!(
            Refusal::TenantStatusUnavailable.status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        let body = Refusal::TenantNotReady.json_body();
        assert_eq!(body["code"], "TENANT_NOT_READY");
        assert!(body.get("limit").is_none());
    }

    #[test]
    fn a_limit_refusal_names_the_limit_and_its_value() {
        let body = Refusal::limit_exceeded(Limit::MaxApiKeys, 10).json_body();
        assert_eq!(body["error"], "Limit exceeded");
        assert_eq!(body["code"], "LIMIT_EXCEEDED");
        assert_eq!(body["limit"], "maxApiKeys");
        assert_eq!(body["maximum"], 10);
        assert!(body["message"].as_str().unwrap().contains("maxApiKeys"));
        assert!(body.get("retryAfterSeconds").is_none());
    }

    #[tokio::test]
    async fn rates_and_runs_in_flight_are_429_with_retry_after() {
        for (refusal, retry) in [
            (
                Refusal::limit_exceeded(Limit::MaxConcurrentExecutions, 8),
                None,
            ),
            (
                Refusal::LimitExceeded {
                    limit: Limit::ApiRequestsPerMinute,
                    maximum: 60,
                    retry_after_seconds: Some(7),
                },
                Some("7"),
            ),
            (
                Refusal::LimitExceeded {
                    limit: Limit::CompilationsPerHour,
                    maximum: 2,
                    retry_after_seconds: Some(1800),
                },
                Some("1800"),
            ),
        ] {
            let expected = refusal.json_body();
            let response = refusal.into_response();
            assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
            let header = response.headers()[header::RETRY_AFTER].to_str().unwrap();
            if let Some(retry) = retry {
                assert_eq!(header, retry);
            }
            let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body, expected);
            assert_eq!(body["code"], "LIMIT_EXCEEDED");
        }
    }

    #[test]
    fn counts_and_sizes_are_403_without_retry_after() {
        for limit in [Limit::MaxWorkflows, Limit::MaxApiKeys] {
            let response = Refusal::limit_exceeded(limit, 5).into_response();
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{limit:?}");
            assert!(response.headers().get(header::RETRY_AFTER).is_none());
        }
    }

    #[test]
    fn an_mcp_error_carries_the_body_in_its_data() {
        let refusal = Refusal::limit_exceeded(Limit::MaxWorkflows, 100);
        let error = refusal.to_rmcp_error();
        assert_eq!(error.code, rmcp::model::ErrorCode::INVALID_REQUEST);
        assert_eq!(error.data.unwrap(), refusal.json_body());
    }

    #[test]
    fn a_refusal_crosses_between_processes_unchanged() {
        let refusal = Refusal::limit_exceeded(Limit::MaxConcurrentExecutions, 3);
        let wire = serde_json::to_string(&refusal).unwrap();
        assert_eq!(serde_json::from_str::<Refusal>(&wire).unwrap(), refusal);
    }
}

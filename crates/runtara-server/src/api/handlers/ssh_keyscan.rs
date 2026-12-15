// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Engine-side SSRF-guarded SSH host-key scanner endpoint
//! (`POST /api/runtime/connections/ssh-keyscan`).
//!
//! Served exclusively under `Served::Connections` on the engine role so the
//! API role never dials arbitrary remote hosts directly.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use runtara_connections::tenant::TenantId;
use runtara_sftp::{KeyscanOptions, scan_host_keys};
use runtara_sftp_contract::SftpErrorCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;

const DEFAULT_SSH_PORT: u16 = 22;
const KEYSCAN_TIMEOUT: Duration = Duration::from_secs(5);
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
const RATE_LIMIT_MAX_PER_TENANT: usize = 10;
const RATE_LIMIT_MAX_TRACKED_TENANTS: usize = 4096;

#[derive(Debug, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SshKeyscanRequest {
    /// Bare hostname or IP address of the remote SSH/SFTP server.
    pub host: String,
    /// TCP port (defaults to 22).
    #[serde(default)]
    pub port: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SshKeyscanKeyDto {
    /// OpenSSH key algorithm name (e.g. `ssh-ed25519`).
    pub algorithm: String,
    /// Validated `<algorithm> <base64>` string ready to paste into `host_keys`.
    pub public_key: String,
    /// OpenSSH SHA-256 fingerprint (`SHA256:...`) for out-of-band verification.
    pub fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct SshKeyscanResponse {
    pub host: String,
    pub port: u16,
    pub keys: Vec<SshKeyscanKeyDto>,
}

#[derive(Default)]
struct KeyscanRateLimiter {
    hits: HashMap<String, VecDeque<Instant>>,
}

impl KeyscanRateLimiter {
    fn check_and_record(&mut self, tenant_id: &str, now: Instant) -> bool {
        let cutoff = now.checked_sub(RATE_LIMIT_WINDOW).unwrap_or(now);
        if self.hits.len() >= RATE_LIMIT_MAX_TRACKED_TENANTS && !self.hits.contains_key(tenant_id) {
            self.hits.retain(|_, times| {
                while times.front().is_some_and(|t| *t <= cutoff) {
                    times.pop_front();
                }
                !times.is_empty()
            });
        }
        let entries = self.hits.entry(tenant_id.to_string()).or_default();
        while entries.front().is_some_and(|t| *t <= cutoff) {
            entries.pop_front();
        }
        if entries.len() >= RATE_LIMIT_MAX_PER_TENANT {
            return false;
        }
        entries.push_back(now);
        true
    }
}

fn rate_limiter() -> &'static Mutex<KeyscanRateLimiter> {
    static LIMITER: OnceLock<Mutex<KeyscanRateLimiter>> = OnceLock::new();
    LIMITER.get_or_init(Mutex::default)
}

fn error_response(
    status: StatusCode,
    code: &str,
    message: impl Into<String>,
) -> (StatusCode, Json<Value>) {
    let message = message.into();
    (
        status,
        Json(json!({
            "success": false,
            "error": code,
            "code": code,
            "message": message,
        })),
    )
}

/// Fetch an SSH/SFTP server's public host key and SHA-256 fingerprint.
///
/// Connects just far enough to capture the server's offered host key before
/// aborting without authenticating. Private/loopback/metadata addresses are
/// blocked unless explicitly allowlisted by deployment configuration.
#[utoipa::path(
    post,
    path = "/api/runtime/connections/ssh-keyscan",
    request_body = SshKeyscanRequest,
    responses(
        (status = 200, description = "Server host key(s) and SHA-256 fingerprint(s)", body = SshKeyscanResponse),
        (status = 400, description = "Invalid host, port, or blocked private address", body = runtara_connections::types::ErrorResponse),
        (status = 429, description = "Keyscan rate limit exceeded", body = runtara_connections::types::ErrorResponse),
        (status = 502, description = "Remote SSH host unreachable or handshake failed", body = runtara_connections::types::ErrorResponse),
        (status = 504, description = "Timed out connecting to remote SSH host", body = runtara_connections::types::ErrorResponse),
    ),
    tag = "connections-controller"
)]
pub async fn ssh_keyscan_handler(
    TenantId(tenant_id): TenantId,
    payload: Result<Json<SshKeyscanRequest>, JsonRejection>,
) -> Result<Json<SshKeyscanResponse>, (StatusCode, Json<Value>)> {
    let Json(payload) = payload.map_err(|rejection| {
        error_response(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            rejection.body_text(),
        )
    })?;

    {
        let mut limiter = rate_limiter()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !limiter.check_and_record(&tenant_id, Instant::now()) {
            return Err(error_response(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limit_exceeded",
                "too many SSH host-key scans; please wait a moment and try again",
            ));
        }
    }

    let port = payload.port.unwrap_or(DEFAULT_SSH_PORT);
    let allow_private =
        runtara_connections::net::host_is_allowlisted_for_egress(payload.host.trim());
    let result = scan_host_keys(
        &payload.host,
        port,
        KeyscanOptions {
            timeout: KEYSCAN_TIMEOUT,
            allow_private,
        },
    )
    .await
    .map_err(|err| {
        let (status, code) = match err.code {
            SftpErrorCode::InvalidRequest => (StatusCode::BAD_REQUEST, "invalid_request"),
            SftpErrorCode::Timeout => (StatusCode::GATEWAY_TIMEOUT, "ssh_keyscan_timeout"),
            _ => (StatusCode::BAD_GATEWAY, "ssh_keyscan_failed"),
        };
        error_response(status, code, err.message)
    })?;

    Ok(Json(SshKeyscanResponse {
        host: result.host,
        port: result.port,
        keys: result
            .keys
            .into_iter()
            .map(|k| SshKeyscanKeyDto {
                algorithm: k.algorithm,
                public_key: k.public_key,
                fingerprint: k.fingerprint,
            })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limiter_enforces_per_tenant_window() {
        let mut limiter = KeyscanRateLimiter::default();
        let start = Instant::now();
        for _ in 0..RATE_LIMIT_MAX_PER_TENANT {
            assert!(limiter.check_and_record("tenant-a", start));
        }
        assert!(!limiter.check_and_record("tenant-a", start));
        // Another tenant is unaffected.
        assert!(limiter.check_and_record("tenant-b", start));
        // After the window expires, tenant-a is allowed again.
        let later = start + RATE_LIMIT_WINDOW + Duration::from_secs(1);
        assert!(limiter.check_and_record("tenant-a", later));
    }
}

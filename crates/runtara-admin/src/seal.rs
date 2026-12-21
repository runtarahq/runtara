// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Seal allowances, remote seal client helpers, and tenant seal key
//! destruction.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::OnceLock;

pub use runtara_connections::sealed::mode::SealMode;
pub use runtara_connections::sealed::{Allowances, SealedCredentials, ready_from_env};

/// `RUNTARA_STAND_IN_API_BASES`: for end-to-end tests, a stand-in for the
/// API of a connection type whose API is otherwise fixed, by type
/// (`slack_bot=http://127.0.0.1:18996,…`). Unset, nothing is stood in for.
pub fn stand_in_api_bases() -> &'static BTreeMap<String, String> {
    static BASES: OnceLock<BTreeMap<String, String>> = OnceLock::new();
    BASES.get_or_init(|| {
        parse_stand_in_api_bases(&std::env::var("RUNTARA_STAND_IN_API_BASES").unwrap_or_default())
    })
}

/// Parses a comma-separated `integration=url` map, dropping malformed entries.
pub fn parse_stand_in_api_bases(raw: &str) -> BTreeMap<String, String> {
    raw.split(',')
        .filter_map(|entry| {
            let (integration, base) = entry.split_once('=')?;
            let (integration, base) = (integration.trim(), base.trim());
            (!integration.is_empty() && url::Url::parse(base).is_ok()).then(|| {
                (
                    integration.to_owned(),
                    base.trim_end_matches('/').to_owned(),
                )
            })
        })
        .collect()
}

/// Parses `RUNTARA_PROXY_ALLOW_HTTP_HOSTS` (comma-separated lowercased hosts).
pub fn proxy_allow_http_hosts_from_env() -> Vec<String> {
    std::env::var("RUNTARA_PROXY_ALLOW_HTTP_HOSTS")
        .unwrap_or_default()
        .split(',')
        .map(|host| host.trim().to_ascii_lowercase())
        .filter(|host| !host.is_empty())
        .collect()
}

/// Parses `RUNTARA_SEAL_PRIVATE_CIDRS` (comma-separated CIDR ranges).
pub fn seal_private_ranges_from_env() -> Vec<String> {
    std::env::var("RUNTARA_SEAL_PRIVATE_CIDRS")
        .unwrap_or_default()
        .split(',')
        .map(|range| range.trim().to_owned())
        .filter(|range| !range.is_empty())
        .collect()
}

/// Whether `RUNTARA_DATABASE_CONNECTION_GUARD` is explicitly disabled
/// (`false`, `0`, `no`, `off`).
fn private_databases_from_env() -> bool {
    std::env::var("RUNTARA_DATABASE_CONNECTION_GUARD")
        .ok()
        .is_some_and(|raw| {
            matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            )
        })
}

/// Deployment seal allowances read directly from the environment, shared by
/// both `runtara-server` and out-of-process admin tools so sealed OAuth apps
/// and connections agree on destination policy.
pub fn allowances_from_env() -> Allowances {
    Allowances {
        private_hosts: runtara_connections::net::allowed_private_hosts().to_vec(),
        plain_http_hosts: proxy_allow_http_hosts_from_env(),
        private_databases: private_databases_from_env(),
        private_ranges: seal_private_ranges_from_env(),
        api_bases: stand_in_api_bases().clone(),
        ..Default::default()
    }
}

/// Connects to a remote `seal` process over mutual TLS using certificate files
/// (`ca.pem`, `tls.pem`, `tls.key`) in `tls_dir`, reloading them on rotation.
pub fn remote_mtls(
    addresses: Vec<String>,
    tls_dir: PathBuf,
    server_name: String,
    allowances: Allowances,
) -> Result<SealedCredentials, String> {
    let mode = SealMode::Mtls {
        addresses,
        tls_dir,
        server_name,
    };
    let client = mode
        .client()?
        .ok_or_else(|| "SealMode::Mtls produced no client".to_owned())?;
    Ok(SealedCredentials::remote(client, allowances))
}

/// Connects to a remote `seal` process over mutual TLS using PEM credentials
/// already in memory (for example a short-lived admin session whose private
/// key is never written to disk).
pub fn remote_mtls_inline(
    addresses: &[String],
    ca_pem: &str,
    cert_pem: &str,
    key_pem: &str,
    server_name: &str,
    allowances: Allowances,
) -> Result<SealedCredentials, String> {
    let client = runtara_connections::sealed::mode::mtls_client(
        addresses,
        ca_pem,
        cert_pem,
        key_pem,
        server_name,
    )?;
    Ok(SealedCredentials::remote(client, allowances))
}

/// Destroys all seal keys for `tenant_id`. Secrets sealed for `tenant_id` can
/// no longer be opened.
pub async fn destroy_tenant_keys(
    sealed: &SealedCredentials,
    tenant_id: &str,
) -> Result<(), String> {
    sealed
        .destroy_tenant_keys(tenant_id)
        .await
        .map_err(|error| format!("the keys were not destroyed: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stand_in_is_named_by_type() {
        let bases = parse_stand_in_api_bases(
            " slack_bot=http://127.0.0.1:18996/ ,telegram_bot=not a url,=http://x,junk",
        );
        assert_eq!(
            bases.into_iter().collect::<Vec<_>>(),
            [("slack_bot".to_owned(), "http://127.0.0.1:18996".to_owned())]
        );
        assert!(parse_stand_in_api_bases("").is_empty());
    }

    #[test]
    fn inline_mtls_rejects_empty_or_schemed_addresses() {
        assert!(
            remote_mtls_inline(&[], "ca", "cert", "key", "seal", Allowances::default()).is_err()
        );
        assert!(
            remote_mtls_inline(
                &["https://127.0.0.1:7443".to_owned()],
                "ca",
                "cert",
                "key",
                "seal",
                Allowances::default(),
            )
            .is_err()
        );
    }
}

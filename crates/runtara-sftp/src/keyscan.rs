// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! SSRF-guarded SSH host-key scanner (`POST /api/runtime/connections/ssh-keyscan`).
//!
//! Performs an unauthenticated SSH handshake just far enough to capture the
//! server's presented host public key(s) and SHA-256 fingerprint(s), then
//! aborts before any login attempt. The user confirms the fingerprint out of
//! band before pinning the key into the connection's `seal` policy.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use runtara_sftp_contract::{SftpError, SftpErrorCode, SshKeyscanKey, SshKeyscanResult};
use russh::keys::PublicKeyOrCertificate;
use seal_format::policy::SshHostKey;
use tokio::net::TcpStream;

/// Configuration for [`scan_host_keys`].
#[derive(Debug, Clone)]
pub struct KeyscanOptions {
    /// Total connect + SSH handshake timeout.
    pub timeout: Duration,
    /// Whether private/loopback/link-local addresses are allowed (false in
    /// production unless the deployment explicitly permits the host).
    pub allow_private: bool,
}

impl Default for KeyscanOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(5),
            allow_private: false,
        }
    }
}

/// Whether `ip` is a non-public address that SSRF protection blocks by default.
pub fn is_non_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_non_public_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_non_public_v4(mapped);
            }
            let segs = v6.segments();
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                // Unique local (fc00::/7)
                || (segs[0] & 0xfe00) == 0xfc00
                // Link-local unicast (fe80::/10)
                || (segs[0] & 0xffc0) == 0xfe80
                // Documentation (2001:db8::/32)
                || (segs[0] == 0x2001 && segs[1] == 0x0db8)
        }
    }
}

fn is_non_public_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_private()
        || v4.is_loopback()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_documentation()
        || v4.is_unspecified()
        || v4.is_multicast()
        // Shared address space / CGNAT (100.64.0.0/10)
        || (o[0] == 100 && (o[1] & 0xc0) == 64)
        // Current network (0.0.0.0/8)
        || o[0] == 0
        // Benchmarking (198.18.0.0/15)
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        // Reserved (240.0.0.0/4)
        || o[0] >= 240
}

struct CaptureHandler {
    captured: Arc<Mutex<Vec<String>>>,
}

impl russh::client::Handler for CaptureHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = server_public_key else {
            return Ok(false);
        };
        if let Ok(openssh) = key.to_openssh() {
            // Strip any comment beyond `<algorithm> <base64>`.
            let mut parts = openssh.split_whitespace();
            if let (Some(alg), Some(blob)) = (parts.next(), parts.next()) {
                let mut guard = self.captured.lock().unwrap_or_else(|e| e.into_inner());
                guard.push(format!("{alg} {blob}"));
            }
        }
        // Reject after capturing so the handshake stops before any auth step.
        Ok(false)
    }
}

/// Connect to `host:port`, capture the server's offered SSH host key(s), and
/// return them with validated OpenSSH encodings and `SHA256:` fingerprints.
pub async fn scan_host_keys(
    host: &str,
    port: u16,
    options: KeyscanOptions,
) -> Result<SshKeyscanResult, SftpError> {
    let host = host.trim();
    if host.is_empty()
        || host.contains("://")
        || host.contains('/')
        || host.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(SftpError::invalid(
            "`host` must be a bare hostname or IP address",
        ));
    }
    if port == 0 {
        return Err(SftpError::invalid("`port` must be between 1 and 65535"));
    }

    let normalized_host = host.to_ascii_lowercase();
    let addrs: Vec<SocketAddr> = tokio::time::timeout(
        options.timeout,
        tokio::net::lookup_host((normalized_host.as_str(), port)),
    )
    .await
    .map_err(|_| SftpError::timeout("DNS lookup timed out while scanning SSH host key"))?
    .map_err(|e| SftpError::io(format!("could not resolve `{normalized_host}`: {e}")))?
    .collect();

    if addrs.is_empty() {
        return Err(SftpError::io(format!(
            "host `{normalized_host}` resolved to no addresses"
        )));
    }

    let allowed_addr = if options.allow_private {
        addrs[0]
    } else {
        addrs
            .into_iter()
            .find(|addr| !is_non_public_ip(addr.ip()))
            .ok_or_else(|| {
                SftpError::new(
                    SftpErrorCode::PermissionDenied,
                    format!(
                        "host `{normalized_host}` resolves to a private or non-public IP address"
                    ),
                )
            })?
    };

    let captured = Arc::new(Mutex::new(Vec::new()));
    let probe = async {
        let stream = TcpStream::connect(allowed_addr).await.map_err(|e| {
            SftpError::io(format!(
                "TCP connect to `{normalized_host}:{port}` failed: {e}"
            ))
        })?;
        let config = Arc::new(russh::client::Config {
            inactivity_timeout: Some(options.timeout),
            ..Default::default()
        });
        let handler = CaptureHandler {
            captured: captured.clone(),
        };
        // `check_server_key` returns `Ok(false)` once the key is captured,
        // causing `connect_stream` to return `UnknownKey` — that is expected.
        let _ = russh::client::connect_stream(config, stream, handler).await;
        Ok::<(), SftpError>(())
    };

    tokio::time::timeout(options.timeout, probe)
        .await
        .map_err(|_| {
            SftpError::timeout(format!(
                "SSH host-key scan of `{normalized_host}:{port}` timed out"
            ))
        })??;

    let raw_keys = captured.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut keys = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw in raw_keys {
        if let Ok(parsed) = SshHostKey::new(&raw)
            && seen.insert(parsed.as_str().to_owned())
        {
            keys.push(SshKeyscanKey {
                algorithm: parsed.algorithm().to_owned(),
                fingerprint: parsed.fingerprint(),
                public_key: parsed.as_str().to_owned(),
            });
        }
    }

    if keys.is_empty() {
        return Err(SftpError::io(format!(
            "no supported SSH host key was presented by `{normalized_host}:{port}`"
        )));
    }

    Ok(SshKeyscanResult {
        host: normalized_host,
        port,
        keys,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_public_ip_filter_blocks_private_loopback_cgnat_and_metadata() {
        for blocked in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fe80::1",
            "fc00::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
        ] {
            let ip: IpAddr = blocked.parse().unwrap();
            assert!(is_non_public_ip(ip), "{blocked} must be blocked");
        }
        for allowed in [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "2606:4700:4700::1111",
        ] {
            let ip: IpAddr = allowed.parse().unwrap();
            assert!(!is_non_public_ip(ip), "{allowed} must be allowed");
        }
    }

    #[tokio::test]
    async fn keyscan_rejects_invalid_hosts_and_private_ips() {
        let err = scan_host_keys("sftp://example.com", 22, KeyscanOptions::default())
            .await
            .unwrap_err();
        assert_eq!(err.code, SftpErrorCode::InvalidRequest);

        let err = scan_host_keys("127.0.0.1", 22, KeyscanOptions::default())
            .await
            .unwrap_err();
        assert_eq!(err.code, SftpErrorCode::PermissionDenied);
    }
}

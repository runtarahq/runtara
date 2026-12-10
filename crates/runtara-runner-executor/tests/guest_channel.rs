// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The guest listener (`RUNTARA_RUN_CHANNEL_GUEST_LISTEN`): runs that call the
//! server themselves reach it with no client certificate, and it serves them
//! only what a launch's credential opens. Executors' registration stays on
//! the mutual TLS listener, which still refuses a caller with no certificate.

use std::net::SocketAddr;
use std::sync::Arc;

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn free_port() -> SocketAddr {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

/// The status line's code of `request` sent to `address` over TLS with no
/// client certificate, or `None` when the connection is refused or closed.
async fn status_of(address: SocketAddr, ca_pem: &str, request: &str) -> Option<u16> {
    let mut roots = rustls::RootCertStore::empty();
    for certificate in CertificateDer::pem_slice_iter(ca_pem.as_bytes()) {
        roots.add(certificate.unwrap()).unwrap();
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let tcp = tokio::net::TcpStream::connect(address).await.ok()?;
    let name = ServerName::try_from("runtara-server").unwrap();
    let mut stream = connector.connect(name, tcp).await.ok()?;
    stream.write_all(request.as_bytes()).await.ok()?;
    let mut answer = Vec::new();
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        stream.read_to_end(&mut answer),
    )
    .await;
    let line = String::from_utf8_lossy(&answer);
    line.split_whitespace().nth(1)?.parse().ok()
}

fn get(path: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nhost: runtara-server\r\nconnection: close\r\n\r\n")
}

#[tokio::test]
async fn runs_reach_the_guest_listener_without_a_certificate_and_only_by_credential() {
    let dir = tempfile::tempdir().unwrap();
    let server_tls = dir.path().join("server-tls");
    runtara_executor::pki::init(&server_tls, &dir.path().join("executor-tls"), None, false)
        .unwrap();
    let ca_pem = std::fs::read_to_string(server_tls.join("ca.pem")).unwrap();
    let (run_channel, guest) = (free_port(), free_port());
    let prepared = runtara_runner_executor::prepare(runtara_runner_executor::Config {
        tls_dir: server_tls,
        run_channel_listen: run_channel,
        run_channel_endpoint: format!("https://{run_channel}"),
        runner_limit: 4,
        warm_compilers: None,
        prewarm: false,
        placement_groups: Vec::new(),
        guest: Some(runtara_runner_executor::GuestChannel {
            listen: guest,
            endpoint: format!("https://{guest}"),
        }),
    })
    .await
    .unwrap();

    let digest = "0a".repeat(32);
    // A workflow's fetch with no credential: the listener answers, and refuses.
    assert_eq!(
        status_of(
            guest,
            &ca_pem,
            &get(&format!("/executor/v1/artifacts/{digest}"))
        )
        .await,
        Some(401)
    );
    // The workflow API without a credential: refused too.
    assert!(matches!(
        status_of(guest, &ca_pem, &get("/v1/run/input")).await,
        Some(401 | 403 | 404)
    ));
    // Executors do not register here.
    let register = "PUT /executor/v1/executors/abc HTTP/1.1\r\nhost: runtara-server\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}";
    assert!(matches!(
        status_of(guest, &ca_pem, register).await,
        Some(401 | 404)
    ));
    assert!(prepared.executors.candidates().is_empty());
    // The mutual TLS listener still answers no caller without a certificate.
    assert_eq!(
        status_of(
            run_channel,
            &ca_pem,
            &get(&format!("/executor/v1/artifacts/{digest}"))
        )
        .await,
        None
    );
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A runner's certificate, renewed before it ends: once two thirds of its
//! life have passed, the runner asks a server for a new one for the same key
//! ([`crate::protocol::CERTIFICATE_PATH`]), writes it, and presents it from
//! then on, with no restart ([`Identity::renewed`]). The same key keeps it
//! the runner its servers know.
//!
//! A server that does not issue runners' certificates answers 404: the
//! certificate is then renewed by hand, and asked again only twice a day.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};

use crate::protocol::{CERTIFICATE_PATH, CertificateRequest, IssuedCertificate, SERVER_NAME};
use crate::tls::Identity;

/// The longest between two looks at the certificate.
const LOOK_EVERY: Duration = Duration::from_secs(3600);
/// After a failed renewal, how soon it is tried again.
const RETRY: Duration = Duration::from_secs(600);
/// After every server said it issues none, how soon it is asked again.
const NOT_OFFERED: Duration = Duration::from_secs(12 * 3600);
/// How long one renewal call may take.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// When `certificate` is due for renewal: two thirds through its life.
pub fn due(certificate: &[u8]) -> Result<SystemTime, String> {
    let (_, parsed) = x509_parser::parse_x509_certificate(certificate)
        .map_err(|_| "the certificate cannot be read".to_owned())?;
    let validity = parsed.validity();
    let from = validity.not_before.timestamp();
    let until = validity.not_after.timestamp();
    let at = from + (until - from) * 2 / 3;
    Ok(SystemTime::UNIX_EPOCH + Duration::from_secs(at.max(0) as u64))
}

enum Renewal {
    Renewed,
    NotOffered,
}

/// A request for a certificate for `identity`'s key, PEM.
fn request(identity: &Identity) -> Result<String, String> {
    let key = rcgen::KeyPair::try_from(&identity.key())
        .map_err(|error| format!("the key cannot sign a request: {error}"))?;
    let mut params =
        rcgen::CertificateParams::new(Vec::<String>::new()).map_err(|error| error.to_string())?;
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, crate::protocol::EXECUTOR_NAME);
    params
        .serialize_request(&key)
        .map_err(|error| error.to_string())?
        .pem()
        .map_err(|error| error.to_string())
}

async fn renew(identity: &Identity, servers: &[String]) -> Result<Renewal, String> {
    let body = Bytes::from(
        serde_json::to_vec(&CertificateRequest {
            csr_pem: request(identity)?,
        })
        .map_err(|error| error.to_string())?,
    );
    let client = crate::tls::client(
        identity.client_config(&identity.ca_pem(), None)?,
        SERVER_NAME,
    )?;
    let mut offered = false;
    let mut last = "no server".to_owned();
    for server in servers {
        let call = http::Request::builder()
            .method(http::Method::POST)
            .uri(format!(
                "{}{CERTIFICATE_PATH}",
                server.trim_end_matches('/')
            ))
            .header(http::header::CONTENT_TYPE, "application/json")
            .body(Full::new(body.clone()))
            .map_err(|error| error.to_string())?;
        let answer = tokio::time::timeout(CALL_TIMEOUT, async {
            let response = client
                .request(call)
                .await
                .map_err(|error| error.to_string())?;
            let status = response.status();
            let body = Limited::new(response.into_body(), 64 * 1024)
                .collect()
                .await
                .map_err(|_| "the answer broke off".to_owned())?
                .to_bytes();
            Ok::<_, String>((status, body))
        })
        .await
        .unwrap_or_else(|_| Err("no answer in time".to_owned()));
        match answer {
            Ok((status, _)) if status == http::StatusCode::NOT_FOUND => {}
            Ok((status, body)) if status.is_success() => {
                let issued: IssuedCertificate = serde_json::from_slice(&body)
                    .map_err(|_| format!("{server} answered no certificate"))?;
                identity.renewed(issued.certificate_pem.as_bytes())?;
                return Ok(Renewal::Renewed);
            }
            Ok((status, _)) => {
                offered = true;
                last = format!("{server} answered {status}");
            }
            Err(error) => {
                offered = true;
                last = format!("{server}: {error}");
            }
        }
    }
    if offered {
        Err(last)
    } else {
        Ok(Renewal::NotOffered)
    }
}

/// Keeps `identity`'s certificate renewed by `servers`, for as long as it
/// runs.
pub async fn keep_renewed(identity: Arc<Identity>, servers: Vec<String>) {
    loop {
        let due = match due(identity.certificate().as_ref()) {
            Ok(due) => due,
            Err(error) => {
                tracing::warn!(%error, "the certificate's dates cannot be read; it is not renewed");
                return;
            }
        };
        if let Ok(wait) = due.duration_since(SystemTime::now()) {
            tokio::time::sleep(wait.min(LOOK_EVERY)).await;
            continue;
        }
        match renew(&identity, &servers).await {
            Ok(Renewal::Renewed) => tracing::info!("renewed this runner's certificate"),
            Ok(Renewal::NotOffered) => {
                tracing::warn!(
                    "no server issues this runner's certificate: renew it by hand before it ends"
                );
                tokio::time::sleep(NOT_OFFERED).await;
            }
            Err(error) => {
                tracing::warn!(%error, "renewing this runner's certificate failed; trying again");
                tokio::time::sleep(RETRY).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn certificate(days: i64) -> (Vec<u8>, String, String) {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params =
            rcgen::CertificateParams::new(vec!["runtara-executor".to_owned()]).unwrap();
        let now = time::OffsetDateTime::now_utc();
        params.not_before = now - time::Duration::days(days);
        params.not_after = now + time::Duration::days(days);
        let certificate = params.self_signed(&key).unwrap();
        (
            certificate.der().to_vec(),
            certificate.pem(),
            key.serialize_pem(),
        )
    }

    #[test]
    fn a_certificate_is_due_two_thirds_through_its_life() {
        // 30 days each side of now: due 10 days from now.
        let (der, _, _) = certificate(30);
        let due = due(&der).unwrap();
        let ahead = due.duration_since(SystemTime::now()).unwrap();
        assert!(
            ahead > Duration::from_secs(9 * 86_400) && ahead < Duration::from_secs(11 * 86_400)
        );
    }

    #[test]
    fn a_renewed_certificate_is_presented_and_written_only_for_the_same_key() {
        let dir = tempfile::tempdir().unwrap();
        let (_, pem, key) = certificate(30);
        std::fs::write(dir.path().join("ca.pem"), &pem).unwrap();
        std::fs::write(dir.path().join("tls.pem"), &pem).unwrap();
        std::fs::write(dir.path().join("tls.key"), &key).unwrap();
        let identity = Identity::load(dir.path()).unwrap();

        // A request for its key parses as one.
        assert!(request(&identity).unwrap().contains("CERTIFICATE REQUEST"));

        // A new certificate for the same key: presented, and written.
        let same = rcgen::KeyPair::from_pem(&key).unwrap();
        let renewed = rcgen::CertificateParams::new(vec!["runtara-executor".to_owned()])
            .unwrap()
            .self_signed(&same)
            .unwrap();
        identity.renewed(renewed.pem().as_bytes()).unwrap();
        assert_eq!(identity.certificate().as_ref(), renewed.der().as_ref());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("tls.pem")).unwrap(),
            renewed.pem()
        );

        // One for another key is refused, and nothing changes.
        let (_, other, _) = certificate(30);
        assert!(identity.renewed(other.as_bytes()).is_err());
        assert_eq!(identity.certificate().as_ref(), renewed.der().as_ref());
    }
}

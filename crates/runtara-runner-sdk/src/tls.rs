// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Mutual TLS between the server and the executor, both ways: the server
//! calls the executor's placement API, the executor calls the server's run
//! channel. Each side has one certificate from the deployment's CA
//! ([`crate::pki`]) and accepts only the other's, by its name: a certificate
//! the CA signed for anything else is refused.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use bytes::Bytes;
use http_body_util::{Full, combinators::UnsyncBoxBody};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::server::ParsedCertificate;
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, ServerConfig, SignatureScheme};
use sha2::Digest;

/// The CA's certificate.
pub const CA_FILE: &str = "ca.pem";
/// This side's certificate.
pub const CERTIFICATE_FILE: &str = "tls.pem";
/// This side's key.
pub const KEY_FILE: &str = "tls.key";

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

fn roots(ca_pem: &str) -> Result<RootCertStore, String> {
    let mut roots = RootCertStore::empty();
    for certificate in CertificateDer::pem_slice_iter(ca_pem.as_bytes()) {
        let certificate = certificate.map_err(|_| "the CA is not a PEM certificate".to_owned())?;
        roots
            .add(certificate)
            .map_err(|_| "the CA is not a usable certificate".to_owned())?;
    }
    if roots.is_empty() {
        return Err("the CA holds no certificate".to_owned());
    }
    Ok(roots)
}

/// One side's certificate and key, and the CA both sides trust. Its
/// certificate can be renewed while it is in use ([`Identity::renewed`]):
/// every configuration made from it presents the current one on each new
/// connection.
pub struct Identity {
    pub ca_pem: String,
    key: PrivateKeyDer<'static>,
    current: Current,
    /// Where it was loaded from, where a renewed certificate is written.
    directory: Option<PathBuf>,
}

/// The certificate and key presented now, shared by every configuration.
#[derive(Clone, Debug)]
struct Current(Arc<RwLock<Arc<rustls::sign::CertifiedKey>>>);

impl Current {
    fn get(&self) -> Arc<rustls::sign::CertifiedKey> {
        self.0
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl rustls::server::ResolvesServerCert for Current {
    fn resolve(
        &self,
        _hello: rustls::server::ClientHello<'_>,
    ) -> Option<Arc<rustls::sign::CertifiedKey>> {
        Some(self.get())
    }
}

impl rustls::client::ResolvesClientCert for Current {
    fn resolve(
        &self,
        _root_hint_subjects: &[&[u8]],
        _sigschemes: &[SignatureScheme],
    ) -> Option<Arc<rustls::sign::CertifiedKey>> {
        Some(self.get())
    }

    fn has_certs(&self) -> bool {
        true
    }
}

/// `certificates` with `key`, checked to be for that key.
fn certified(
    certificates: Vec<CertificateDer<'static>>,
    key: &PrivateKeyDer<'static>,
) -> Result<rustls::sign::CertifiedKey, String> {
    let certified =
        rustls::sign::CertifiedKey::from_der(certificates, key.clone_key(), &provider())
            .map_err(|error| format!("{CERTIFICATE_FILE} and {KEY_FILE}: {error}"))?;
    certified
        .keys_match()
        .map_err(|_| format!("{CERTIFICATE_FILE} is not for the key in {KEY_FILE}"))?;
    Ok(certified)
}

fn certificates(pem: &[u8]) -> Result<Vec<CertificateDer<'static>>, String> {
    let certificates = CertificateDer::pem_slice_iter(pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| format!("{CERTIFICATE_FILE} is not a PEM certificate"))?;
    if certificates.is_empty() {
        return Err(format!("{CERTIFICATE_FILE} holds no certificate"));
    }
    Ok(certificates)
}

impl Identity {
    /// From `ca.pem`, `tls.pem` and `tls.key` in `directory`. Nothing read is
    /// in an error.
    pub fn load(directory: &Path) -> Result<Self, String> {
        let read = |file: &str| {
            std::fs::read(directory.join(file))
                .map_err(|error| format!("{}: {error}", directory.join(file).display()))
        };
        let ca_pem = String::from_utf8(read(CA_FILE)?)
            .map_err(|_| format!("{CA_FILE} is not a PEM file"))?;
        let mut identity = Self::from_pem(ca_pem, &read(CERTIFICATE_FILE)?, &read(KEY_FILE)?)?;
        identity.directory = Some(directory.to_owned());
        Ok(identity)
    }

    /// From PEM in memory.
    pub fn from_pem(ca_pem: String, certificate: &[u8], key: &[u8]) -> Result<Self, String> {
        roots(&ca_pem)?;
        let key = PrivateKeyDer::from_pem_slice(key)
            .map_err(|_| format!("{KEY_FILE} is not a PEM private key"))?;
        let current = certified(certificates(certificate)?, &key)?;
        Ok(Self {
            ca_pem,
            key,
            current: Current(Arc::new(RwLock::new(Arc::new(current)))),
            directory: None,
        })
    }

    /// The certificate presented now (the end entity's), DER.
    pub fn certificate(&self) -> CertificateDer<'static> {
        self.current.get().cert[0].clone()
    }

    /// This side's key, for a request for a new certificate.
    pub fn key(&self) -> &PrivateKeyDer<'static> {
        &self.key
    }

    /// Presents `certificate_pem` from now on: it must be for this side's
    /// key. Written over `tls.pem` first when the identity was loaded from
    /// files, so a restart presents it too.
    pub fn renewed(&self, certificate_pem: &[u8]) -> Result<(), String> {
        let renewed = certified(certificates(certificate_pem)?, &self.key)?;
        if let Some(directory) = &self.directory {
            let path = directory.join(CERTIFICATE_FILE);
            let staged = directory.join(format!(".{CERTIFICATE_FILE}.new"));
            std::fs::write(&staged, certificate_pem)
                .and_then(|()| std::fs::rename(&staged, &path))
                .map_err(|error| format!("{}: {error}", path.display()))?;
        }
        *self
            .current
            .0
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Arc::new(renewed);
        Ok(())
    }

    /// A listener's configuration: this side's certificate, and a client
    /// certificate from the CA required. Whose it is, [`serve`] checks.
    pub fn server_config(&self) -> Result<ServerConfig, String> {
        let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
            Arc::new(roots(&self.ca_pem)?),
            provider(),
        )
        .build()
        .map_err(|error| error.to_string())?;
        let mut config = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(|error| error.to_string())?
            .with_client_cert_verifier(verifier)
            .with_cert_resolver(Arc::new(self.current.clone()));
        config.alpn_protocols = vec![b"h2".to_vec()];
        Ok(config)
    }

    /// A listener's configuration with no client certificate asked for:
    /// this side's certificate only. For a listener whose callers prove who
    /// they are otherwise, by each request's credential ([`serve_anyone`]).
    pub fn server_only_config(&self) -> Result<ServerConfig, String> {
        let mut config = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(|error| error.to_string())?
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(self.current.clone()));
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(config)
    }

    /// A client's configuration: this side's certificate presented, and the
    /// peer's verified against `ca_pem` alone (no system roots) and, when
    /// given, the SHA-256 `pin` of its public key.
    pub fn client_config(&self, ca_pem: &str, pin: Option<&str>) -> Result<ClientConfig, String> {
        let verifier = rustls::client::WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots(ca_pem)?),
            provider(),
        )
        .build()
        .map_err(|error| error.to_string())?;
        let verifier: Arc<dyn ServerCertVerifier> = match pin {
            None => verifier,
            Some(pin) => {
                let pin = decode_pin(pin).ok_or("the pin is not a SHA-256 in hex")?;
                Arc::new(Pinned {
                    chain: verifier,
                    pin,
                })
            }
        };
        Ok(ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(|error| error.to_string())?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_cert_resolver(Arc::new(self.current.clone())))
    }
}

fn decode_pin(pin: &str) -> Option<[u8; 32]> {
    if pin.len() != 64 || !pin.is_ascii() {
        return None;
    }
    let mut decoded = [0u8; 32];
    for (index, byte) in decoded.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&pin[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(decoded)
}

/// The usual verification, and then the certificate's public key must be the
/// pinned one.
#[derive(Debug)]
struct Pinned {
    chain: Arc<dyn ServerCertVerifier>,
    pin: [u8; 32],
}

impl ServerCertVerifier for Pinned {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let verified = self.chain.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        )?;
        let key = ParsedCertificate::try_from(end_entity)?.subject_public_key_info();
        if sha2::Sha256::digest(key.as_ref()).as_slice() != self.pin {
            return Err(rustls::Error::General(
                "the certificate's key is not the pinned one".to_owned(),
            ));
        }
        Ok(verified)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.chain.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.chain.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.chain.supported_verify_schemes()
    }
}

/// Whether the peer's certificate is for `name` exactly.
fn peer_is(certificates: Option<&[CertificateDer<'static>]>, name: &str) -> bool {
    let Some(certificate) = certificates.and_then(|chain| chain.first()) else {
        return false;
    };
    let (Ok(certificate), Ok(name)) = (
        ParsedCertificate::try_from(certificate),
        ServerName::try_from(name),
    ) else {
        return false;
    };
    rustls::client::verify_server_name(&certificate, &name).is_ok()
}

/// Where a request's connection came from: in the extensions of every
/// request [`serve`] hands its router.
#[derive(Clone, Copy, Debug)]
pub struct Peer(pub SocketAddr);

/// Whose certificate a request's connection presented, by its name: in the
/// extensions of every request [`serve`] and [`serve_peers`] hand their
/// router.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerName(pub &'static str);

/// Serves `router` on `listener` over mutual TLS to the peer whose
/// certificate is for `peer`; anyone else's connection is closed after the
/// handshake. Runs until dropped.
pub async fn serve(
    listener: tokio::net::TcpListener,
    config: ServerConfig,
    peer: &'static str,
    router: axum::Router,
) {
    serve_peers(listener, config, vec![peer], router).await
}

/// Serves `router` on `listener` over mutual TLS to the peers whose
/// certificates are for one of `peers`; anyone else's connection is closed
/// after the handshake. The router is told which one a request came from
/// ([`PeerName`]). Runs until dropped.
pub async fn serve_peers(
    listener: tokio::net::TcpListener,
    config: ServerConfig,
    peers: Vec<&'static str>,
    router: axum::Router,
) {
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let peers: Arc<[&'static str]> = peers.into();
    loop {
        let (stream, from) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                tracing::warn!(%error, "accepting a connection failed");
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                continue;
            }
        };
        let (acceptor, router, peers) = (acceptor.clone(), router.clone(), peers.clone());
        tokio::spawn(async move {
            let Ok(stream) = acceptor.accept(stream).await else {
                tracing::debug!(%from, "a TLS handshake failed");
                return;
            };
            let presented = stream.get_ref().1.peer_certificates();
            let Some(peer) = peers.iter().copied().find(|name| peer_is(presented, name)) else {
                tracing::warn!(%from, "refused a certificate that is not a peer's");
                return;
            };
            let service = hyper_util::service::TowerToHyperService::new(
                router
                    .layer(axum::Extension(Peer(from)))
                    .layer(axum::Extension(PeerName(peer))),
            );
            let _ = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new())
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}

/// Serves `router` on `listener` over TLS to whoever connects, with no
/// client certificate: every route it serves must check its caller itself
/// (a launch's credential). Runs until dropped.
pub async fn serve_anyone(
    listener: tokio::net::TcpListener,
    config: ServerConfig,
    router: axum::Router,
) {
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    loop {
        let (stream, from) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(error) => {
                tracing::warn!(%error, "accepting a connection failed");
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                continue;
            }
        };
        let (acceptor, router) = (acceptor.clone(), router.clone());
        tokio::spawn(async move {
            let Ok(stream) = acceptor.accept(stream).await else {
                tracing::debug!(%from, "a TLS handshake failed");
                return;
            };
            let service = hyper_util::service::TowerToHyperService::new(
                router.layer(axum::Extension(Peer(from))),
            );
            let _ = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new())
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
    }
}

/// An HTTP/2 client over mutual TLS.
pub type Client = hyper_util::client::legacy::Client<
    hyper_rustls::HttpsConnector<hyper_util::client::legacy::connect::HttpConnector>,
    Full<Bytes>,
>;

/// How long a connection may take to be made. A host that is gone answers
/// nothing, and a call to it must fail as never sent, and soon: the server
/// then places the run with another executor instead of waiting out the call.
pub const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// A client that verifies its peer's certificate against `server_name`,
/// whatever host it connects to.
pub fn client(config: ClientConfig, server_name: &str) -> Result<Client, String> {
    let name = ServerName::try_from(server_name.to_owned())
        .map_err(|_| format!("{server_name} is not a name a certificate can be for"))?;
    let mut tcp = hyper_util::client::legacy::connect::HttpConnector::new();
    tcp.enforce_http(false);
    tcp.set_connect_timeout(Some(CONNECT_TIMEOUT));
    let connector = hyper_rustls::HttpsConnectorBuilder::new()
        .with_tls_config(config)
        .https_only()
        .with_server_name_resolver(hyper_rustls::FixedServerNameResolver::new(name))
        .enable_http2()
        .wrap_connector(tcp);
    Ok(hyper_util::client::legacy::Client::builder(TokioExecutor::new()).build(connector))
}

/// An HTTP/2 client over mutual TLS for streaming request bodies (e.g., blob
/// uploads exceeding the buffered operation limit).
pub type StreamClient = hyper_util::client::legacy::Client<
    hyper_rustls::HttpsConnector<hyper_util::client::legacy::connect::HttpConnector>,
    UnsyncBoxBody<Bytes, std::io::Error>,
>;

/// A streaming HTTP/2 client over mutual TLS that verifies its peer's certificate
/// against `server_name`.
pub fn stream_client(config: ClientConfig, server_name: &str) -> Result<StreamClient, String> {
    let name = ServerName::try_from(server_name.to_owned())
        .map_err(|_| format!("{server_name} is not a name a certificate can be for"))?;
    let mut tcp = hyper_util::client::legacy::connect::HttpConnector::new();
    tcp.enforce_http(false);
    tcp.set_connect_timeout(Some(CONNECT_TIMEOUT));
    let connector = hyper_rustls::HttpsConnectorBuilder::new()
        .with_tls_config(config)
        .https_only()
        .with_server_name_resolver(hyper_rustls::FixedServerNameResolver::new(name))
        .enable_http2()
        .wrap_connector(tcp);
    Ok(hyper_util::client::legacy::Client::builder(TokioExecutor::new()).build(connector))
}

/// Binds `address`.
pub async fn bind(address: SocketAddr) -> Result<tokio::net::TcpListener, String> {
    tokio::net::TcpListener::bind(address)
        .await
        .map_err(|error| format!("{address}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pin_is_sixty_four_hex_digits() {
        assert_eq!(decode_pin(&"ab".repeat(32)), Some([0xab; 32]));
        assert_eq!(decode_pin("ab"), None);
        assert_eq!(decode_pin(&"zz".repeat(32)), None);
    }
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Mutual TLS between the server and the executor, both ways: the server
//! calls the executor's placement API, the executor calls the server's run
//! channel. Each side has one certificate from the deployment's CA
//! ([`crate::pki`]) and accepts only the other's, by its name: a certificate
//! the CA signed for anything else is refused.

use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use http_body_util::{Full, combinators::UnsyncBoxBody};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::server::ParsedCertificate;
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    ClientConfig, DigitallySignedStruct, DistinguishedName, RootCertStore, ServerConfig,
    SignatureScheme,
};
use sha2::Digest;

/// The CA's certificate.
pub const CA_FILE: &str = "ca.pem";
/// This side's certificate.
pub const CERTIFICATE_FILE: &str = "tls.pem";
/// This side's key.
pub const KEY_FILE: &str = "tls.key";
/// How often [`Identity::load`] checks its directory for rotated files.
pub const WATCH_EVERY: Duration = Duration::from_secs(5);

const WATCHED_FILES: [&str; 3] = [CA_FILE, CERTIFICATE_FILE, KEY_FILE];

#[cfg(unix)]
type FileStamp = (SystemTime, u64, u64);
#[cfg(not(unix))]
type FileStamp = (SystemTime, u64);

/// What tells one version of `[ca.pem, tls.pem, tls.key]` from the next,
/// following symlinks via `std::fs::metadata`. `None` for a file that cannot
/// be stat'd.
type Stamp = [Option<FileStamp>; 3];

fn stamp(directory: &Path) -> Stamp {
    WATCHED_FILES.map(|file| {
        let metadata = std::fs::metadata(directory.join(file)).ok()?;
        let modified = metadata.modified().ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some((modified, metadata.ino(), metadata.len()))
        }
        #[cfg(not(unix))]
        {
            Some((modified, metadata.len()))
        }
    })
}

#[allow(deprecated)] // rustls >= 0.23.48 deprecates ring::default_provider in favor of aws-lc-rs; runtara intentionally pins ring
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

struct Verifiers {
    client: Arc<dyn ClientCertVerifier>,
    server: Arc<dyn ServerCertVerifier>,
}

fn build_verifiers(ca_pem: &str) -> Result<Verifiers, String> {
    let store = Arc::new(roots(ca_pem)?);
    let client =
        rustls::server::WebPkiClientVerifier::builder_with_provider(Arc::clone(&store), provider())
            .build()
            .map_err(|error| error.to_string())?;
    let server = rustls::client::WebPkiServerVerifier::builder_with_provider(store, provider())
        .build()
        .map_err(|error| error.to_string())?;
    Ok(Verifiers { client, server })
}

fn parse_not_after(certificate: &[u8]) -> Option<SystemTime> {
    let (_, parsed) = x509_parser::parse_x509_certificate(certificate).ok()?;
    let until = parsed.validity().not_after.timestamp();
    if until >= 0 {
        Some(SystemTime::UNIX_EPOCH + Duration::from_secs(until as u64))
    } else {
        SystemTime::UNIX_EPOCH.checked_sub(Duration::from_secs(until.unsigned_abs()))
    }
}

fn format_not_after(not_after: Option<SystemTime>) -> String {
    match not_after {
        Some(ts) => time::OffsetDateTime::from(ts).to_string(),
        None => "unknown".to_owned(),
    }
}

/// Counts of disk reload attempts observed by an [`Identity`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReloadStats {
    pub ok: u64,
    pub error: u64,
}

struct IdentityState {
    certified: Arc<rustls::sign::CertifiedKey>,
    key: PrivateKeyDer<'static>,
    ca_pem: String,
    client_verifier: Arc<dyn ClientCertVerifier>,
    server_verifier: Arc<dyn ServerCertVerifier>,
    /// Stamp of the files currently loaded in memory (`None` when loaded from PEM).
    stamp: Option<Stamp>,
    /// Last rejected file stamp, used to deduplicate warning logs and error counts.
    refused: Option<Stamp>,
}

struct SharedState {
    inner: RwLock<IdentityState>,
    reloads_ok: AtomicU64,
    reloads_error: AtomicU64,
}

impl SharedState {
    fn read_inner(&self) -> RwLockReadGuard<'_, IdentityState> {
        self.inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write_inner(&self) -> RwLockWriteGuard<'_, IdentityState> {
        self.inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// One side's certificate and key, and the CA both sides trust. Its
/// certificate, key, and CA bundle can be hot-reloaded in memory from disk
/// ([`Identity::load`]) or renewed in place ([`Identity::renewed`]): every
/// configuration made from it presents and verifies against the current
/// credentials on each new connection.
pub struct Identity {
    state: Arc<SharedState>,
    /// Where it was loaded from, where rotated files are watched and a
    /// renewed certificate is written.
    directory: Option<PathBuf>,
}

/// The certificate and key presented now, shared by every configuration.
#[derive(Clone)]
struct Current(Arc<SharedState>);

impl fmt::Debug for Current {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Current").finish_non_exhaustive()
    }
}

impl Current {
    fn get(&self) -> Arc<rustls::sign::CertifiedKey> {
        Arc::clone(&self.0.read_inner().certified)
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

/// Client certificate verifier that follows dynamic `ca.pem` reloads.
#[derive(Clone)]
struct DynamicClientVerifier(Arc<SharedState>);

impl fmt::Debug for DynamicClientVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DynamicClientVerifier")
            .finish_non_exhaustive()
    }
}

impl DynamicClientVerifier {
    fn current(&self) -> Arc<dyn ClientCertVerifier> {
        Arc::clone(&self.0.read_inner().client_verifier)
    }
}

impl ClientCertVerifier for DynamicClientVerifier {
    fn offer_client_auth(&self) -> bool {
        self.current().offer_client_auth()
    }

    fn client_auth_mandatory(&self) -> bool {
        self.current().client_auth_mandatory()
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        // Empty list: clients present their certificate regardless of CA hints,
        // and no stale CA subject list is held across CA rotations.
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        self.current()
            .verify_client_cert(end_entity, intermediates, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.current().verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.current().verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.current().supported_verify_schemes()
    }

    fn requires_raw_public_keys(&self) -> bool {
        self.current().requires_raw_public_keys()
    }
}

/// Server certificate verifier that follows dynamic `ca.pem` reloads.
#[derive(Clone)]
struct DynamicServerVerifier(Arc<SharedState>);

impl fmt::Debug for DynamicServerVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DynamicServerVerifier")
            .finish_non_exhaustive()
    }
}

impl DynamicServerVerifier {
    fn current(&self) -> Arc<dyn ServerCertVerifier> {
        Arc::clone(&self.0.read_inner().server_verifier)
    }
}

impl ServerCertVerifier for DynamicServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        self.current().verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        )
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.current().verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.current().verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.current().supported_verify_schemes()
    }

    fn requires_raw_public_keys(&self) -> bool {
        self.current().requires_raw_public_keys()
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

struct LoadedMaterial {
    ca_pem: String,
    key: PrivateKeyDer<'static>,
    certified: Arc<rustls::sign::CertifiedKey>,
    client_verifier: Arc<dyn ClientCertVerifier>,
    server_verifier: Arc<dyn ServerCertVerifier>,
    not_after: Option<SystemTime>,
}

fn load_material(directory: &Path) -> Result<LoadedMaterial, String> {
    let read = |file: &str| {
        std::fs::read(directory.join(file))
            .map_err(|error| format!("{}: {error}", directory.join(file).display()))
    };
    let ca_pem =
        String::from_utf8(read(CA_FILE)?).map_err(|_| format!("{CA_FILE} is not a PEM file"))?;
    let verifiers = build_verifiers(&ca_pem)?;
    let key = PrivateKeyDer::from_pem_slice(&read(KEY_FILE)?)
        .map_err(|_| format!("{KEY_FILE} is not a PEM private key"))?;
    let certs = certificates(&read(CERTIFICATE_FILE)?)?;
    let not_after = parse_not_after(certs[0].as_ref());
    let certified = Arc::new(certified(certs, &key)?);
    Ok(LoadedMaterial {
        ca_pem,
        key,
        certified,
        client_verifier: verifiers.client,
        server_verifier: verifiers.server,
        not_after,
    })
}

fn try_reload(state: &SharedState, directory: &Path) -> Result<bool, String> {
    // Take the stamp before reading so a replacement racing with our reads
    // produces a newer stamp on the next poll.
    let now = stamp(directory);
    {
        let guard = state.read_inner();
        if guard.stamp == Some(now) || guard.refused == Some(now) {
            return Ok(false);
        }
    }
    match load_material(directory) {
        Ok(material) => {
            let not_after = material.not_after;
            {
                let mut guard = state.write_inner();
                if guard.stamp == Some(now) {
                    return Ok(false);
                }
                guard.certified = material.certified;
                guard.key = material.key;
                guard.ca_pem = material.ca_pem;
                guard.client_verifier = material.client_verifier;
                guard.server_verifier = material.server_verifier;
                guard.stamp = Some(now);
                guard.refused = None;
            }
            state.reloads_ok.fetch_add(1, Ordering::Relaxed);
            tracing::info!(
                tls_dir = %directory.display(),
                not_after = %format_not_after(not_after),
                "reloaded TLS certificates from disk"
            );
            Ok(true)
        }
        Err(error) => {
            let should_report = {
                let mut guard = state.write_inner();
                if guard.stamp == Some(now) || guard.refused == Some(now) {
                    false
                } else {
                    guard.refused = Some(now);
                    true
                }
            };
            if should_report {
                state.reloads_error.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(
                    tls_dir = %directory.display(),
                    %error,
                    "TLS certificate files changed and could not be loaded; keeping current certificates"
                );
                Err(error)
            } else {
                Ok(false)
            }
        }
    }
}

fn spawn_watcher(
    state: &Arc<SharedState>,
    directory: PathBuf,
    interval: Duration,
) -> Option<tokio::task::JoinHandle<()>> {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        tracing::debug!(
            tls_dir = %directory.display(),
            "Identity::load called outside a Tokio runtime; TLS hot-reload watcher not started"
        );
        return None;
    };
    let weak = Arc::downgrade(state);
    Some(handle.spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The first tick completes immediately; wait a full interval after load.
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let Some(state) = weak.upgrade() else {
                tracing::debug!(
                    tls_dir = %directory.display(),
                    "TLS identity and all derived configs dropped; stopping hot-reload watcher"
                );
                return;
            };
            let dir = directory.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let _ = try_reload(&state, &dir);
            })
            .await;
        }
    }))
}

impl Identity {
    /// From `ca.pem`, `tls.pem` and `tls.key` in `directory`, starting a
    /// background watcher every [`WATCH_EVERY`] when called inside a Tokio
    /// runtime. Nothing read is in an error.
    pub fn load(directory: &Path) -> Result<Self, String> {
        Self::load_with_watch(directory, WATCH_EVERY)
    }

    /// As [`Self::load`], polling `directory` at `interval` instead of
    /// [`WATCH_EVERY`].
    pub fn load_with_watch(directory: &Path, interval: Duration) -> Result<Self, String> {
        Self::load_inner(directory, interval).map(|(identity, _)| identity)
    }

    fn load_inner(
        directory: &Path,
        interval: Duration,
    ) -> Result<(Self, Option<tokio::task::JoinHandle<()>>), String> {
        if interval.is_zero() {
            return Err("TLS watch interval must be non-zero".to_owned());
        }
        // Take the stamp before reading so a rotation racing with initial load
        // is detected on the next poll.
        let initial_stamp = stamp(directory);
        let material = load_material(directory)?;
        let state = Arc::new(SharedState {
            inner: RwLock::new(IdentityState {
                certified: material.certified,
                key: material.key,
                ca_pem: material.ca_pem,
                client_verifier: material.client_verifier,
                server_verifier: material.server_verifier,
                stamp: Some(initial_stamp),
                refused: None,
            }),
            reloads_ok: AtomicU64::new(0),
            reloads_error: AtomicU64::new(0),
        });
        let watcher = spawn_watcher(&state, directory.to_owned(), interval);
        Ok((
            Self {
                state,
                directory: Some(directory.to_owned()),
            },
            watcher,
        ))
    }

    /// From PEM in memory.
    pub fn from_pem(ca_pem: String, certificate: &[u8], key: &[u8]) -> Result<Self, String> {
        let verifiers = build_verifiers(&ca_pem)?;
        let key = PrivateKeyDer::from_pem_slice(key)
            .map_err(|_| format!("{KEY_FILE} is not a PEM private key"))?;
        let current = certified(certificates(certificate)?, &key)?;
        let state = Arc::new(SharedState {
            inner: RwLock::new(IdentityState {
                certified: Arc::new(current),
                key,
                ca_pem,
                client_verifier: verifiers.client,
                server_verifier: verifiers.server,
                stamp: None,
                refused: None,
            }),
            reloads_ok: AtomicU64::new(0),
            reloads_error: AtomicU64::new(0),
        });
        Ok(Self {
            state,
            directory: None,
        })
    }

    /// Checks `directory` once and reloads `ca.pem`, `tls.pem`, and `tls.key`
    /// if their stamp changed. Returns `Ok(true)` if new credentials were
    /// swapped in, `Ok(false)` if unchanged (or if loaded from PEM / already
    /// refused for this stamp), and `Err` if changed files failed validation
    /// (keeping the previous credentials active).
    pub fn reload_from_disk(&self) -> Result<bool, String> {
        let Some(directory) = &self.directory else {
            return Ok(false);
        };
        try_reload(&self.state, directory)
    }

    /// The certificate presented now (the end entity's), DER.
    pub fn certificate(&self) -> CertificateDer<'static> {
        self.state.read_inner().certified.cert[0].clone()
    }

    /// This side's key, for a request for a new certificate.
    pub fn key(&self) -> PrivateKeyDer<'static> {
        self.state.read_inner().key.clone_key()
    }

    /// The CA bundle currently trusted by this identity (PEM).
    pub fn ca_pem(&self) -> String {
        self.state.read_inner().ca_pem.clone()
    }

    /// When the currently presented leaf certificate expires, parsed from its
    /// DER.
    pub fn not_after(&self) -> Option<SystemTime> {
        let cert = self.certificate();
        parse_not_after(cert.as_ref())
    }

    /// Counts of successful and failed disk reloads observed by this identity.
    pub fn reload_stats(&self) -> ReloadStats {
        ReloadStats {
            ok: self.state.reloads_ok.load(Ordering::Relaxed),
            error: self.state.reloads_error.load(Ordering::Relaxed),
        }
    }

    /// Presents `certificate_pem` from now on: it must be for this side's
    /// key. Written over `tls.pem` first when the identity was loaded from
    /// files, so a restart presents it too.
    pub fn renewed(&self, certificate_pem: &[u8]) -> Result<(), String> {
        let certs = certificates(certificate_pem)?;
        let mut guard = self.state.write_inner();
        let renewed = Arc::new(certified(certs, &guard.key)?);
        if let Some(directory) = &self.directory {
            let path = directory.join(CERTIFICATE_FILE);
            let staged = directory.join(format!(".{CERTIFICATE_FILE}.new"));
            std::fs::write(&staged, certificate_pem)
                .and_then(|()| std::fs::rename(&staged, &path))
                .map_err(|error| format!("{}: {error}", path.display()))?;
            guard.stamp = Some(stamp(directory));
            guard.refused = None;
        }
        guard.certified = renewed;
        Ok(())
    }

    /// A listener's configuration: this side's certificate, and a client
    /// certificate from the CA required. Whose it is, [`serve`] checks.
    pub fn server_config(&self) -> Result<ServerConfig, String> {
        let verifier = Arc::new(DynamicClientVerifier(Arc::clone(&self.state)));
        let mut config = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(|error| error.to_string())?
            .with_client_cert_verifier(verifier)
            .with_cert_resolver(Arc::new(Current(Arc::clone(&self.state))));
        config.alpn_protocols = vec![b"h2".to_vec()];
        config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
        config.send_tls13_tickets = 0;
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
            .with_cert_resolver(Arc::new(Current(Arc::clone(&self.state))));
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(config)
    }

    /// A client's configuration: this side's certificate presented, and the
    /// peer's verified against `ca_pem` alone (no system roots) and, when
    /// given, the SHA-256 `pin` of its public key.
    ///
    /// When `ca_pem` matches this identity's own CA bundle, verification
    /// dynamically tracks `ca.pem` reloads on disk.
    pub fn client_config(&self, ca_pem: &str, pin: Option<&str>) -> Result<ClientConfig, String> {
        let verifier: Arc<dyn ServerCertVerifier> = if ca_pem == self.state.read_inner().ca_pem {
            Arc::new(DynamicServerVerifier(Arc::clone(&self.state)))
        } else {
            rustls::client::WebPkiServerVerifier::builder_with_provider(
                Arc::new(roots(ca_pem)?),
                provider(),
            )
            .build()
            .map_err(|error| error.to_string())?
        };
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
        let mut config = ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(|error| error.to_string())?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_cert_resolver(Arc::new(Current(Arc::clone(&self.state))));
        config.resumption = rustls::client::Resumption::disabled();
        Ok(config)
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
    use rcgen::{
        BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer,
        KeyPair, KeyUsagePurpose, SerialNumber,
    };

    struct TestCa {
        pem: String,
        params: CertificateParams,
        key: KeyPair,
    }

    impl TestCa {
        fn new(cn: &str) -> Self {
            let key = KeyPair::generate().unwrap();
            let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
            params.distinguished_name.push(DnType::CommonName, cn);
            params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
            params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
            let now = time::OffsetDateTime::now_utc();
            params.not_before = now - time::Duration::days(1);
            params.not_after = now + time::Duration::days(30);
            let pem = params.self_signed(&key).unwrap().pem();
            Self { pem, params, key }
        }

        fn issue(
            &self,
            name: &str,
            key: &KeyPair,
            valid_hours: i64,
            serial: u64,
        ) -> (String, Vec<u8>) {
            let issuer = Issuer::from_params(&self.params, &self.key);
            let mut params = CertificateParams::new(vec![name.to_owned()]).unwrap();
            params.distinguished_name.push(DnType::CommonName, name);
            params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
            params.extended_key_usages = vec![
                ExtendedKeyUsagePurpose::ServerAuth,
                ExtendedKeyUsagePurpose::ClientAuth,
            ];
            params.serial_number = Some(SerialNumber::from_slice(&serial.to_be_bytes()));
            let now = time::OffsetDateTime::now_utc();
            params.not_before = now - time::Duration::hours(1);
            params.not_after = now + time::Duration::hours(valid_hours);
            let cert = params.signed_by(key, &issuer).unwrap();
            (cert.pem(), cert.der().to_vec())
        }
    }

    fn write_dir(dir: &Path, ca_pem: &str, cert_pem: &str, key_pem: &str) {
        std::fs::write(dir.join(CA_FILE), ca_pem).unwrap();
        std::fs::write(dir.join(CERTIFICATE_FILE), cert_pem).unwrap();
        std::fs::write(dir.join(KEY_FILE), key_pem).unwrap();
    }

    fn atomic_replace(path: &Path, contents: &[u8]) {
        let parent = path.parent().unwrap();
        let name = path.file_name().unwrap().to_string_lossy();
        let staged = parent.join(format!(".{name}.new"));
        std::fs::write(&staged, contents).unwrap();
        std::fs::rename(&staged, path).unwrap();
    }

    async fn handshake_peer_cert(
        addr: SocketAddr,
        client_config: ClientConfig,
        server_name: &str,
    ) -> Result<Vec<u8>, String> {
        let tcp = tokio::net::TcpStream::connect(addr)
            .await
            .map_err(|e| e.to_string())?;
        let connector = tokio_rustls::TlsConnector::from(Arc::new(client_config));
        let name = ServerName::try_from(server_name.to_owned()).map_err(|e| e.to_string())?;
        let stream = connector
            .connect(name, tcp)
            .await
            .map_err(|e| e.to_string())?;
        let cert = stream
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|certs| certs.first())
            .ok_or_else(|| "no server certificate presented".to_owned())?
            .as_ref()
            .to_vec();
        Ok(cert)
    }

    #[test]
    fn a_pin_is_sixty_four_hex_digits() {
        assert_eq!(decode_pin(&"ab".repeat(32)), Some([0xab; 32]));
        assert_eq!(decode_pin("ab"), None);
        assert_eq!(decode_pin(&"zz".repeat(32)), None);
    }

    #[test]
    fn sync_load_outside_tokio_runtime_succeeds_and_supports_manual_reload() {
        let dir = tempfile::tempdir().unwrap();
        let ca = TestCa::new("test-ca");
        let key = KeyPair::generate().unwrap();
        let (cert_a, der_a) = ca.issue("runtara-server", &key, 12, 1);
        let (cert_b, der_b) = ca.issue("runtara-server", &key, 48, 2);
        write_dir(dir.path(), &ca.pem, &cert_a, &key.serialize_pem());

        let identity = Identity::load(dir.path()).unwrap();
        assert_eq!(identity.certificate().as_ref(), der_a.as_slice());
        let expiry_a = identity.not_after().expect("parsed not_after");
        assert!(!identity.reload_from_disk().unwrap());

        atomic_replace(&dir.path().join(CERTIFICATE_FILE), cert_b.as_bytes());
        assert!(identity.reload_from_disk().unwrap());
        assert_eq!(identity.certificate().as_ref(), der_b.as_slice());
        assert_eq!(identity.reload_stats(), ReloadStats { ok: 1, error: 0 });
        let expiry_b = identity.not_after().expect("parsed not_after");
        assert!(expiry_b > expiry_a);
    }

    #[test]
    fn server_config_disables_tls13_session_resumption() {
        let ca = TestCa::new("test-ca");
        let key = KeyPair::generate().unwrap();
        let (cert, _) = ca.issue("runtara-server", &key, 12, 1);
        let identity =
            Identity::from_pem(ca.pem, cert.as_bytes(), key.serialize_pem().as_bytes()).unwrap();
        let server_config = identity.server_config().unwrap();
        assert_eq!(server_config.send_tls13_tickets, 0);
        assert!(!server_config.session_storage.can_cache());
    }

    #[test]
    fn renewed_updates_stamp_so_reload_from_disk_is_noop() {
        let dir = tempfile::tempdir().unwrap();
        let ca = TestCa::new("test-ca");
        let key = KeyPair::generate().unwrap();
        let (cert_a, _) = ca.issue("runtara-executor", &key, 12, 1);
        let (cert_b, der_b) = ca.issue("runtara-executor", &key, 24, 2);
        write_dir(dir.path(), &ca.pem, &cert_a, &key.serialize_pem());

        let identity = Identity::load(dir.path()).unwrap();
        identity.renewed(cert_b.as_bytes()).unwrap();
        assert_eq!(identity.certificate().as_ref(), der_b.as_slice());
        assert!(!identity.reload_from_disk().unwrap());
        assert_eq!(identity.reload_stats(), ReloadStats::default());
    }

    #[tokio::test]
    async fn server_cert_hot_reloads_through_symlink_even_after_identity_dropped() {
        let server_dir = tempfile::tempdir().unwrap();
        let ca = TestCa::new("test-ca");
        let server_key = KeyPair::generate().unwrap();
        let client_key = KeyPair::generate().unwrap();
        let (cert_a, der_a) = ca.issue("runtara-server", &server_key, 12, 1);
        let (cert_b, der_b) = ca.issue("runtara-server", &server_key, 24, 2);
        let (client_cert, _) = ca.issue("runtara-executor", &client_key, 12, 3);

        let target_cert = server_dir.path().join("runtara-server.pem");
        let target_key = server_dir.path().join("runtara-server.key");
        std::fs::write(server_dir.path().join(CA_FILE), &ca.pem).unwrap();
        std::fs::write(&target_cert, &cert_a).unwrap();
        std::fs::write(&target_key, server_key.serialize_pem()).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                "runtara-server.pem",
                server_dir.path().join(CERTIFICATE_FILE),
            )
            .unwrap();
            std::os::unix::fs::symlink("runtara-server.key", server_dir.path().join(KEY_FILE))
                .unwrap();
        }
        #[cfg(not(unix))]
        {
            std::fs::write(server_dir.path().join(CERTIFICATE_FILE), &cert_a).unwrap();
            std::fs::write(server_dir.path().join(KEY_FILE), server_key.serialize_pem()).unwrap();
        }

        let server_identity =
            Identity::load_with_watch(server_dir.path(), Duration::from_millis(50)).unwrap();
        let server_config = server_identity.server_config().unwrap();
        // Drop Identity immediately (like serve_api_role / start_as_intake);
        // watcher must stay alive via ServerConfig's shared state.
        drop(server_identity);

        let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(serve(
            listener,
            server_config,
            "runtara-executor",
            axum::Router::new(),
        ));

        let client_identity = Identity::from_pem(
            ca.pem.clone(),
            client_cert.as_bytes(),
            client_key.serialize_pem().as_bytes(),
        )
        .unwrap();
        let client_config = client_identity
            .client_config(&client_identity.ca_pem(), None)
            .unwrap();

        let seen_a = handshake_peer_cert(addr, client_config.clone(), "runtara-server")
            .await
            .unwrap();
        assert_eq!(seen_a, der_a);

        // Atomically replace the symlink target on disk.
        #[cfg(unix)]
        atomic_replace(&target_cert, cert_b.as_bytes());
        #[cfg(not(unix))]
        atomic_replace(&server_dir.path().join(CERTIFICATE_FILE), cert_b.as_bytes());

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let seen = handshake_peer_cert(addr, client_config.clone(), "runtara-server")
                    .await
                    .unwrap();
                if seen == der_b {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("server should present renewed cert B without restart");

        server_task.abort();
    }

    #[tokio::test]
    async fn client_cert_hot_reloads_even_after_identity_dropped() {
        let client_dir = tempfile::tempdir().unwrap();
        let ca = TestCa::new("test-ca");
        let server_key = KeyPair::generate().unwrap();
        let client_key = KeyPair::generate().unwrap();
        let (server_cert, _) = ca.issue("runtara-server", &server_key, 12, 1);
        let (client_cert_a, client_der_a) = ca.issue("runtara-executor", &client_key, 12, 2);
        let (client_cert_b, client_der_b) = ca.issue("runtara-executor", &client_key, 24, 3);
        write_dir(
            client_dir.path(),
            &ca.pem,
            &client_cert_a,
            &client_key.serialize_pem(),
        );

        let server_identity = Identity::from_pem(
            ca.pem.clone(),
            server_cert.as_bytes(),
            server_key.serialize_pem().as_bytes(),
        )
        .unwrap();
        let acceptor =
            tokio_rustls::TlsAcceptor::from(Arc::new(server_identity.server_config().unwrap()));
        let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let server_task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let tx = tx.clone();
                tokio::spawn(async move {
                    if let Ok(tls) = acceptor.accept(stream).await
                        && let Some(cert) =
                            tls.get_ref().1.peer_certificates().and_then(|c| c.first())
                    {
                        let _ = tx.send(cert.as_ref().to_vec());
                    }
                });
            }
        });

        let client_identity =
            Identity::load_with_watch(client_dir.path(), Duration::from_millis(50)).unwrap();
        let client_config = client_identity
            .client_config(&client_identity.ca_pem(), None)
            .unwrap();
        // Drop Identity immediately (like RemoteEngine::connect_to).
        drop(client_identity);

        handshake_peer_cert(addr, client_config.clone(), "runtara-server")
            .await
            .unwrap();
        assert_eq!(rx.recv().await.unwrap(), client_der_a);

        atomic_replace(
            &client_dir.path().join(CERTIFICATE_FILE),
            client_cert_b.as_bytes(),
        );

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                handshake_peer_cert(addr, client_config.clone(), "runtara-server")
                    .await
                    .unwrap();
                if rx.recv().await.unwrap() == client_der_b {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("client should present renewed cert B without restart");

        server_task.abort();
    }

    #[tokio::test]
    async fn full_cert_and_key_rotation_updates_handshake_and_key_accessor() {
        let server_dir = tempfile::tempdir().unwrap();
        let ca = TestCa::new("test-ca");
        let key_a = KeyPair::generate().unwrap();
        let key_b = KeyPair::generate().unwrap();
        let client_key = KeyPair::generate().unwrap();
        let (cert_a, der_a) = ca.issue("runtara-server", &key_a, 12, 1);
        let (cert_b, der_b) = ca.issue("runtara-server", &key_b, 24, 2);
        let (client_cert, _) = ca.issue("runtara-executor", &client_key, 12, 3);
        write_dir(server_dir.path(), &ca.pem, &cert_a, &key_a.serialize_pem());

        let server_identity =
            Identity::load_with_watch(server_dir.path(), Duration::from_millis(50)).unwrap();
        let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(serve(
            listener,
            server_identity.server_config().unwrap(),
            "runtara-executor",
            axum::Router::new(),
        ));

        let client_identity = Identity::from_pem(
            ca.pem.clone(),
            client_cert.as_bytes(),
            client_key.serialize_pem().as_bytes(),
        )
        .unwrap();
        let client_config = client_identity
            .client_config(&client_identity.ca_pem(), None)
            .unwrap();

        assert_eq!(
            handshake_peer_cert(addr, client_config.clone(), "runtara-server")
                .await
                .unwrap(),
            der_a
        );

        // Rotate both key and cert to a new keypair.
        atomic_replace(
            &server_dir.path().join(KEY_FILE),
            key_b.serialize_pem().as_bytes(),
        );
        atomic_replace(&server_dir.path().join(CERTIFICATE_FILE), cert_b.as_bytes());

        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let seen = handshake_peer_cert(addr, client_config.clone(), "runtara-server")
                    .await
                    .unwrap();
                if seen == der_b {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("server should rotate to new keypair");

        let rotated_key = KeyPair::try_from(&server_identity.key()).unwrap();
        assert_eq!(rotated_key.public_key_pem(), key_b.public_key_pem());
        assert!(server_identity.reload_stats().ok >= 1);

        server_task.abort();
    }

    #[tokio::test]
    async fn mismatched_or_corrupt_files_keep_previous_valid_credentials_and_recover() {
        let server_dir = tempfile::tempdir().unwrap();
        let ca = TestCa::new("test-ca");
        let key_a = KeyPair::generate().unwrap();
        let key_b = KeyPair::generate().unwrap();
        let client_key = KeyPair::generate().unwrap();
        let (cert_a, der_a) = ca.issue("runtara-server", &key_a, 12, 1);
        let (cert_b, der_b) = ca.issue("runtara-server", &key_b, 24, 2);
        let (client_cert, _) = ca.issue("runtara-executor", &client_key, 12, 3);
        write_dir(server_dir.path(), &ca.pem, &cert_a, &key_a.serialize_pem());

        // Long watch interval so manual reload_from_disk controls exact reload timing.
        let server_identity =
            Identity::load_with_watch(server_dir.path(), Duration::from_secs(3600)).unwrap();
        let listener = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(serve(
            listener,
            server_identity.server_config().unwrap(),
            "runtara-executor",
            axum::Router::new(),
        ));

        let client_identity = Identity::from_pem(
            ca.pem.clone(),
            client_cert.as_bytes(),
            client_key.serialize_pem().as_bytes(),
        )
        .unwrap();
        let client_config = client_identity
            .client_config(&client_identity.ca_pem(), None)
            .unwrap();

        // 1. Mismatched pair: cert B with key A still on disk.
        atomic_replace(&server_dir.path().join(CERTIFICATE_FILE), cert_b.as_bytes());
        assert!(server_identity.reload_from_disk().is_err());
        assert_eq!(
            server_identity.reload_stats(),
            ReloadStats { ok: 0, error: 1 }
        );
        // Same bad stamp is deduplicated.
        assert!(!server_identity.reload_from_disk().unwrap());
        assert_eq!(
            server_identity.reload_stats(),
            ReloadStats { ok: 0, error: 1 }
        );
        assert_eq!(
            handshake_peer_cert(addr, client_config.clone(), "runtara-server")
                .await
                .unwrap(),
            der_a
        );

        // 2. Corrupt PEM bytes.
        atomic_replace(
            &server_dir.path().join(CERTIFICATE_FILE),
            b"not-a-valid-pem",
        );
        assert!(server_identity.reload_from_disk().is_err());
        assert_eq!(
            server_identity.reload_stats(),
            ReloadStats { ok: 0, error: 2 }
        );
        assert!(!server_identity.reload_from_disk().unwrap());
        assert_eq!(
            server_identity.reload_stats(),
            ReloadStats { ok: 0, error: 2 }
        );
        assert_eq!(
            handshake_peer_cert(addr, client_config.clone(), "runtara-server")
                .await
                .unwrap(),
            der_a
        );

        // 3. Matching pair (cert B + key B) recovers cleanly.
        atomic_replace(
            &server_dir.path().join(KEY_FILE),
            key_b.serialize_pem().as_bytes(),
        );
        atomic_replace(&server_dir.path().join(CERTIFICATE_FILE), cert_b.as_bytes());
        assert!(server_identity.reload_from_disk().unwrap());
        assert_eq!(
            server_identity.reload_stats(),
            ReloadStats { ok: 1, error: 2 }
        );
        assert_eq!(
            handshake_peer_cert(addr, client_config.clone(), "runtara-server")
                .await
                .unwrap(),
            der_b
        );

        server_task.abort();
    }

    #[cfg(unix)]
    #[test]
    fn same_tick_same_size_atomic_rename_triggers_reload_via_inode() {
        use std::os::unix::fs::MetadataExt;

        let dir = tempfile::tempdir().unwrap();
        let ca = TestCa::new("test-ca");
        let key = KeyPair::generate().unwrap();
        let (cert_a, der_a) = ca.issue("runtara-server", &key, 12, 100);
        // Find a distinct cert B with the exact same PEM byte length as cert A.
        let (cert_b, der_b) = (101u64..150)
            .map(|serial| ca.issue("runtara-server", &key, 12, serial))
            .find(|(pem, der)| pem.len() == cert_a.len() && der != &der_a)
            .expect("should find distinct cert with matching PEM length");

        write_dir(dir.path(), &ca.pem, &cert_a, &key.serialize_pem());
        let identity = Identity::load(dir.path()).unwrap();
        assert_eq!(identity.certificate().as_ref(), der_a.as_slice());

        let cert_path = dir.path().join(CERTIFICATE_FILE);
        let old_meta = std::fs::metadata(&cert_path).unwrap();
        let old_mtime = old_meta.modified().unwrap();
        let old_ino = old_meta.ino();
        let old_len = old_meta.len();
        let _keep_old_inode = std::fs::File::open(&cert_path).unwrap();

        let staged = dir.path().join(".tls.pem.new");
        std::fs::write(&staged, &cert_b).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&staged)
            .unwrap()
            .set_modified(old_mtime)
            .unwrap();
        std::fs::rename(&staged, &cert_path).unwrap();

        let new_meta = std::fs::metadata(&cert_path).unwrap();
        assert_eq!(new_meta.modified().unwrap(), old_mtime);
        assert_eq!(new_meta.len(), old_len);
        assert_ne!(new_meta.ino(), old_ino);

        assert!(identity.reload_from_disk().unwrap());
        assert_eq!(identity.certificate().as_ref(), der_b.as_slice());
        assert_eq!(identity.reload_stats(), ReloadStats { ok: 1, error: 0 });
    }

    #[tokio::test]
    async fn ca_bundle_rotation_updates_both_client_and_server_verifiers() {
        let ca1 = TestCa::new("test-ca-1");
        let ca2 = TestCa::new("test-ca-2");
        let combined_ca = format!("{}\n{}", ca1.pem, ca2.pem);

        let server1_key = KeyPair::generate().unwrap();
        let (server1_cert, _) = ca1.issue("runtara-server", &server1_key, 12, 1);
        let client1_key = KeyPair::generate().unwrap();
        let (client1_cert, _) = ca1.issue("runtara-executor", &client1_key, 12, 2);

        let server2_key = KeyPair::generate().unwrap();
        let (server2_cert, server2_der) = ca2.issue("runtara-server", &server2_key, 12, 3);
        let client2_key = KeyPair::generate().unwrap();
        let (client2_cert, _) = ca2.issue("runtara-executor", &client2_key, 12, 4);

        // Server 1 starts trusting only CA 1.
        let server1_dir = tempfile::tempdir().unwrap();
        write_dir(
            server1_dir.path(),
            &ca1.pem,
            &server1_cert,
            &server1_key.serialize_pem(),
        );
        let server1_identity =
            Identity::load_with_watch(server1_dir.path(), Duration::from_millis(50)).unwrap();
        let listener1 = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let addr1 = listener1.local_addr().unwrap();
        let server1_task = tokio::spawn(serve(
            listener1,
            server1_identity.server_config().unwrap(),
            "runtara-executor",
            axum::Router::new(),
        ));

        // Client 2 (signed by CA 2, trusting CA 1+2) is rejected by Server 1 initially.
        let client2_identity = Identity::from_pem(
            combined_ca.clone(),
            client2_cert.as_bytes(),
            client2_key.serialize_pem().as_bytes(),
        )
        .unwrap();
        let client2_config = client2_identity
            .client_config(&client2_identity.ca_pem(), None)
            .unwrap();
        let client2_http = client(client2_config.clone(), "runtara-server").unwrap();
        let req = || {
            http::Request::builder()
                .uri(format!("https://{addr1}/"))
                .body(Full::new(Bytes::new()))
                .unwrap()
        };
        assert!(client2_http.request(req()).await.is_err());

        // Append CA 2 to Server 1's ca.pem -> Client 2 is accepted without restart.
        atomic_replace(&server1_dir.path().join(CA_FILE), combined_ca.as_bytes());
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if server1_identity.ca_pem() == combined_ca {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("server 1 should reload combined CA bundle");
        // Now Client 2's TLS handshake + HTTP/2 request reaches Server 1's router (404, not TLS error).
        let client2_http_after = client(client2_config, "runtara-server").unwrap();
        let resp = client2_http_after.request(req()).await.unwrap();
        assert_eq!(resp.status(), http::StatusCode::NOT_FOUND);

        // Now verify client-side DynamicServerVerifier:
        // Server 2 (signed by CA 2, trusting CA 1+2).
        let server2_identity = Identity::from_pem(
            combined_ca.clone(),
            server2_cert.as_bytes(),
            server2_key.serialize_pem().as_bytes(),
        )
        .unwrap();
        let listener2 = bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let server2_task = tokio::spawn(serve(
            listener2,
            server2_identity.server_config().unwrap(),
            "runtara-executor",
            axum::Router::new(),
        ));

        // Client 1 starts trusting only CA 1, drops Identity after building ClientConfig.
        let client1_dir = tempfile::tempdir().unwrap();
        write_dir(
            client1_dir.path(),
            &ca1.pem,
            &client1_cert,
            &client1_key.serialize_pem(),
        );
        let client1_identity =
            Identity::load_with_watch(client1_dir.path(), Duration::from_millis(50)).unwrap();
        let client1_config = client1_identity
            .client_config(&client1_identity.ca_pem(), None)
            .unwrap();
        drop(client1_identity);

        // Before CA rotation, Client 1 rejects Server 2.
        assert!(
            handshake_peer_cert(addr2, client1_config.clone(), "runtara-server")
                .await
                .is_err()
        );

        // Append CA 2 to Client 1's ca.pem -> existing ClientConfig now trusts Server 2.
        atomic_replace(&client1_dir.path().join(CA_FILE), combined_ca.as_bytes());
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(seen) =
                    handshake_peer_cert(addr2, client1_config.clone(), "runtara-server").await
                {
                    assert_eq!(seen, server2_der);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("client 1 should accept server 2 after CA bundle reload");

        server1_task.abort();
        server2_task.abort();
    }

    #[tokio::test]
    async fn watcher_stays_alive_for_derived_configs_and_exits_when_all_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let ca = TestCa::new("test-ca");
        let key = KeyPair::generate().unwrap();
        let (cert, _) = ca.issue("runtara-server", &key, 12, 1);
        write_dir(dir.path(), &ca.pem, &cert, &key.serialize_pem());

        let (identity, watcher) =
            Identity::load_inner(dir.path(), Duration::from_millis(20)).unwrap();
        let watcher = watcher.expect("watcher spawned inside Tokio runtime");
        let server_config = identity.server_config().unwrap();
        let client_config = identity.client_config(&identity.ca_pem(), None).unwrap();

        // Dropping Identity alone must NOT stop the watcher while configs live.
        drop(identity);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!watcher.is_finished());

        // Dropping ServerConfig while ClientConfig lives keeps watcher alive.
        drop(server_config);
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!watcher.is_finished());

        // Dropping the last derived config causes the watcher to exit cleanly.
        drop(client_config);
        tokio::time::timeout(Duration::from_secs(1), watcher)
            .await
            .expect("watcher should exit after all owners drop")
            .expect("watcher should not panic");
    }
}

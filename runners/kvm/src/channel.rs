// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The run channel each shim is given: an HTTPS endpoint of this runner on
//! loopback, under a CA made at start and known to nothing else, with a
//! credential minted for one run. The runtara launch credential stays here:
//! the shim's calls are relayed to the run's real channel by the runner
//! SDK's [`Relay`], which attaches it.
//!
//! On the endpoint, under each run's prefix (`/r/<lease>`):
//! - `POST /v1/run/output`: the guest's output (the shim's batches), kept as
//!   the run's standard error;
//! - `POST /v1/run/outcome` from the shim itself (its `runtara-kvm-shim`
//!   header says so, which the shim drops from every guest call): the
//!   failed outcome of a run whose guest posted none, kept as how the run
//!   ended, for the SDK to post as every runner's is posted;
//! - `/v1/run/egress` and `/v1/run/http/...`: refused. Guests reach the
//!   platform only through the workflow API;
//! - any other `/v1/...`: relayed, as the guest's workflow API call.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use base64::Engine;
use bytes::Bytes;
use http::{HeaderMap, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, Limited, combinators::UnsyncBoxBody};
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use runtara_runner_sdk::Relay;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The largest call body taken from a shim.
const REQUEST_LIMIT: usize = 4 * 1024 * 1024;
/// The connections the endpoint holds at once, every run's together; more
/// wait to be accepted. A shim holds a few.
const MAX_CONNECTIONS: usize = 1024;
/// How long a connection has to finish its TLS handshake.
const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// The guest output kept per run, as runtara's own runner keeps.
pub const MAX_OUTPUT_BYTES: usize = 64 * 1024;
/// How the shim marks the failed outcome it posts itself: a header it
/// drops from every call its guest makes (shim/src/relay.rs), so a guest
/// cannot set it. Not the idempotency key, which a guest's call keeps.
const SHIM_HEADER: &str = "runtara-kvm-shim";

type Body = UnsyncBoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>;

fn answer(status: StatusCode, body: &'static str) -> Response<Body> {
    let mut response = Response::new(
        Full::new(Bytes::from_static(body.as_bytes()))
            .map_err(|never| match never {})
            .boxed_unsync(),
    );
    *response.status_mut() = status;
    response
}

/// How a shim said its run ended, when its guest posted no outcome.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShimOutcome {
    pub code: String,
    pub message: String,
}

/// One run's side of the endpoint.
struct Side {
    /// SHA-256 of the run's credential.
    bearer: [u8; 32],
    /// To the SDK's relay for this run, over an in-memory HTTP/2 connection.
    relay: hyper::client::conn::http2::SendRequest<Full<Bytes>>,
    output: Mutex<Vec<u8>>,
    outcome: Mutex<Option<ShimOutcome>>,
}

type Sides = Arc<Mutex<HashMap<String, Arc<Side>>>>;

/// The endpoint, serving every run's shim.
pub struct Endpoint {
    address: SocketAddr,
    ca_pem: String,
    sides: Sides,
}

/// A run's place on the endpoint, while it runs: dropped, its calls are
/// refused.
pub struct Lease {
    id: String,
    credential: String,
    endpoint: String,
    ca_pem: String,
    side: Arc<Side>,
    sides: Sides,
}

impl Endpoint {
    /// Binds on loopback and serves, with a CA and certificate made now.
    pub async fn bind() -> Result<Self, String> {
        let (ca_pem, certificate, key) = certificates()?;
        let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|error| error.to_string())?
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)
        .map_err(|error| format!("the run channel's certificate: {error}"))?;
        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|error| format!("the run channel's listener: {error}"))?;
        let address = listener.local_addr().map_err(|error| error.to_string())?;
        let sides: Sides = Arc::default();
        let serving = sides.clone();
        // Any local process can connect to loopback: what it may hold of
        // the runner is bounded, connections and the time a handshake takes.
        // A call is answered only with a lease's bearer.
        let open = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
        tokio::spawn(async move {
            loop {
                let Ok(permit) = open.clone().acquire_owned().await else {
                    return;
                };
                let Ok((stream, _)) = listener.accept().await else {
                    // Out of descriptors, say: not a loop that spins.
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    continue;
                };
                let (acceptor, sides) = (acceptor.clone(), serving.clone());
                tokio::spawn(async move {
                    let _permit = permit;
                    let Ok(Ok(stream)) =
                        tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await
                    else {
                        return;
                    };
                    let service = hyper::service::service_fn(move |request| {
                        let sides = sides.clone();
                        async move { Ok::<_, std::convert::Infallible>(handle(request, &sides).await) }
                    });
                    let _ = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        Ok(Self {
            address,
            ca_pem,
            sides,
        })
    }

    /// A place for one run, its calls relayed by `relay`.
    pub async fn lease(&self, relay: &Relay) -> Result<Lease, String> {
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        relay.serve(theirs);
        let (sender, connection) =
            hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(ours))
                .await
                .map_err(|error| format!("the run's relay: {error}"))?;
        tokio::spawn(connection);
        let id = uuid::Uuid::new_v4().simple().to_string();
        let credential = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let side = Arc::new(Side {
            bearer: Sha256::digest(credential.as_bytes()).into(),
            relay: sender,
            output: Mutex::default(),
            outcome: Mutex::default(),
        });
        lock(&self.sides).insert(id.clone(), side.clone());
        Ok(Lease {
            endpoint: format!("https://{}/r/{id}", self.address),
            id,
            credential,
            ca_pem: self.ca_pem.clone(),
            side,
            sides: self.sides.clone(),
        })
    }
}

impl Lease {
    /// The spec's `channel` (shim/src/spec.rs). It carries the run's
    /// credential: never logged.
    pub fn channel(&self) -> Value {
        json!({
            "endpoint": self.endpoint,
            "credential": self.credential,
            "trust": {"ca_pem": self.ca_pem},
        })
    }

    /// The guest's standard error, as delivered so far.
    pub fn output(&self) -> Bytes {
        Bytes::from(lock(&self.side.output).clone())
    }

    /// The failed outcome the shim posted, if it did.
    pub fn outcome(&self) -> Option<ShimOutcome> {
        lock(&self.side.outcome).clone()
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        lock(&self.sides).remove(&self.id);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A CA, and a certificate for 127.0.0.1 it signed: PEM of the CA, the
/// certificate and its key.
fn certificates() -> Result<
    (
        String,
        rustls::pki_types::CertificateDer<'static>,
        rustls::pki_types::PrivateKeyDer<'static>,
    ),
    String,
> {
    use rcgen::{
        BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer,
        KeyPair, KeyUsagePurpose,
    };
    let failed = |error: rcgen::Error| format!("the run channel's certificates: {error}");
    let ca_key = KeyPair::generate().map_err(failed)?;
    let mut ca = CertificateParams::new(Vec::<String>::new()).map_err(failed)?;
    ca.distinguished_name
        .push(DnType::CommonName, "runtara-runner-kvm run channel");
    ca.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    let ca_pem = ca.self_signed(&ca_key).map_err(failed)?.pem();
    let issuer = Issuer::from_params(&ca, &ca_key);
    let key = KeyPair::generate().map_err(failed)?;
    let mut params = CertificateParams::new(vec!["127.0.0.1".to_owned(), "localhost".to_owned()])
        .map_err(failed)?;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let certificate = params.signed_by(&key, &issuer).map_err(failed)?;
    Ok((
        ca_pem,
        certificate.der().clone(),
        rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()),
    ))
}

/// Whether `headers` carry the bearer whose SHA-256 is `bearer`.
fn authorized(headers: &HeaderMap, bearer: &[u8; 32]) -> bool {
    let Some(given) = headers
        .get(http::header::AUTHORIZATION)
        .and_then(|value| value.as_bytes().strip_prefix(b"Bearer "))
    else {
        return false;
    };
    let given: [u8; 32] = Sha256::digest(given).into();
    // Equal digests, compared in constant time.
    given
        .iter()
        .zip(bearer)
        .fold(0u8, |differ, (a, b)| differ | (a ^ b))
        == 0
}

/// Whether a call is the shim's own (see [`SHIM_HEADER`]).
fn shims_own(headers: &HeaderMap) -> bool {
    headers
        .get(SHIM_HEADER)
        .is_some_and(|value| value == "outcome")
}

/// `/r/<lease>/<rest>`: the lease and the rest, with its query.
fn split(path_and_query: &str) -> Option<(&str, &str)> {
    let rest = path_and_query.strip_prefix("/r/")?;
    let slash = rest.find('/')?;
    Some((&rest[..slash], &rest[slash..]))
}

async fn handle(request: Request<Incoming>, sides: &Sides) -> Response<Body> {
    let path_and_query = request
        .uri()
        .path_and_query()
        .map(|path| path.as_str().to_owned())
        .unwrap_or_default();
    let Some((lease, rest)) = split(&path_and_query) else {
        return answer(StatusCode::NOT_FOUND, "{}");
    };
    let Some(side) = lock(sides).get(lease).cloned() else {
        return answer(StatusCode::NOT_FOUND, "{}");
    };
    if !authorized(request.headers(), &side.bearer) {
        return answer(StatusCode::UNAUTHORIZED, "{}");
    }
    let path = rest.split('?').next().unwrap_or_default().to_owned();
    let rest = rest.to_owned();
    let method = request.method().clone();
    let (parts, body) = request.into_parts();
    let Ok(body) = Limited::new(body, REQUEST_LIMIT).collect().await else {
        return answer(StatusCode::PAYLOAD_TOO_LARGE, "{}");
    };
    let body = body.to_bytes();
    if path == "/v1/run/output" && method == Method::POST {
        keep_output(&side, &body);
        return answer(StatusCode::OK, "{}");
    }
    if path == "/v1/run/egress" || path == "/v1/run/http" || path.starts_with("/v1/run/http/") {
        return answer(StatusCode::NOT_FOUND, "{}");
    }
    if path == "/v1/run/outcome" && method == Method::POST && shims_own(&parts.headers) {
        let outcome: Value = serde_json::from_slice(&body).unwrap_or_default();
        *lock(&side.outcome) = Some(ShimOutcome {
            code: outcome["code"]
                .as_str()
                .unwrap_or("GUEST_FAILED")
                .to_owned(),
            message: outcome["message"]
                .as_str()
                .unwrap_or("the guest failed")
                .chars()
                .take(2048)
                .collect(),
        });
        return answer(StatusCode::OK, "{}");
    }
    if !path.starts_with("/v1/") {
        return answer(StatusCode::NOT_FOUND, "{}");
    }
    relay(&side, parts.method, &rest, &parts.headers, body).await
}

/// Keeps the standard error records of an output batch, up to
/// [`MAX_OUTPUT_BYTES`] in all.
fn keep_output(side: &Side, batch: &[u8]) {
    let Ok(batch) = serde_json::from_slice::<Value>(batch) else {
        return;
    };
    let mut output = lock(&side.output);
    for record in batch["records"].as_array().into_iter().flatten() {
        if record["stream"] != "stderr" {
            continue;
        }
        let Some(bytes) = record["bytes"]
            .as_str()
            .and_then(|bytes| base64::engine::general_purpose::STANDARD.decode(bytes).ok())
        else {
            continue;
        };
        let room = MAX_OUTPUT_BYTES.saturating_sub(output.len());
        output.extend_from_slice(&bytes[..bytes.len().min(room)]);
    }
}

/// Relays one call to the SDK's relay, which sends it on with the launch's
/// credential.
async fn relay(
    side: &Side,
    method: Method,
    path_and_query: &str,
    headers: &HeaderMap,
    body: Bytes,
) -> Response<Body> {
    let Ok(mut request) = Request::builder()
        .method(method)
        .uri(format!("http://relay{path_and_query}"))
        .body(Full::new(body))
    else {
        return answer(StatusCode::BAD_REQUEST, "{}");
    };
    for (name, value) in headers {
        if !matches!(
            name.as_str(),
            "authorization"
                | SHIM_HEADER
                | "host"
                | "connection"
                | "keep-alive"
                | "transfer-encoding"
                | "upgrade"
                | "te"
                | "proxy-connection"
                | "content-length"
        ) {
            request.headers_mut().append(name, value.clone());
        }
    }
    let mut sender = side.relay.clone();
    if sender.ready().await.is_err() {
        return answer(StatusCode::BAD_GATEWAY, "{}");
    }
    match sender.send_request(request).await {
        Ok(response) => response.map(|body| body.map_err(Into::into).boxed_unsync()),
        Err(_) => answer(StatusCode::BAD_GATEWAY, "{}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_names_its_lease_and_keeps_the_rest_with_its_query() {
        assert_eq!(
            split("/r/abc/v1/run/outcome?x=1"),
            Some(("abc", "/v1/run/outcome?x=1"))
        );
        assert_eq!(split("/v1/run/outcome"), None);
        assert_eq!(split("/r/abc"), None);
    }

    #[test]
    fn only_the_shims_header_marks_its_outcome_not_an_idempotency_key() {
        let with = |name: &'static str, value: &'static str| {
            let mut headers = HeaderMap::new();
            headers.insert(name, value.parse().unwrap());
            headers
        };
        assert!(shims_own(&with(SHIM_HEADER, "outcome")));
        assert!(!shims_own(&with(
            "idempotency-key",
            "runtara-kvm-shim-outcome-e-1-1"
        )));
        assert!(!shims_own(&HeaderMap::new()));
    }

    #[test]
    fn only_the_runs_own_bearer_is_let_in() {
        let bearer: [u8; 32] = Sha256::digest(b"secret").into();
        let with = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(http::header::AUTHORIZATION, value.parse().unwrap());
            headers
        };
        assert!(authorized(&with("Bearer secret"), &bearer));
        assert!(!authorized(&with("Bearer other"), &bearer));
        assert!(!authorized(&with("secret"), &bearer));
        assert!(!authorized(&HeaderMap::new(), &bearer));
    }
}

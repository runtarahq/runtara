// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Guest SDK for the workflow API.
//!
//! A workflow on the workflow API ABI exports `wasi:cli/run@0.3.0` and talks
//! to the host only over `wasi:http@0.3.0` at
//! [`runtara_workflow_api::ORIGIN`]. This crate wraps that transport: it
//! builds the requests, sends a per-launch `Idempotency-Key` on every write,
//! and decodes the error envelope. It never names the run; the host attaches
//! the binding.
//!
//! The SDK only imports (world `runtara:workflow-guest/client`), so any
//! component can use it: a workflow exports `wasi:cli/run` from its own
//! bindings (world `runtara:workflow-guest/run`), and the adapters the
//! compiler composes around workflow logic export the old `runtara:*`
//! interfaces over it. Calls are async; a synchronous export drives one with
//! `wit_bindgen::block_on`.
//!
//! A call finishes all of its work before it returns: every `wit_future`
//! writer is written inside the call's own future, and nothing is spawned.
//! A dropped, unwritten writer delivers its default from a detached task
//! that outlives the call, and wasmtime 46 deletes an export's task that is
//! still working after it returned while its caller holds the subtask
//! handle, so the caller's `subtask-drop` traps.

use runtara_workflow_api::{ApiError, ErrorCode};

pub use runtara_workflow_api::{ErrorInfo, PostedOutcome, RunInfo, Suspension, Wake};

#[cfg(target_arch = "wasm32")]
pub mod bindings {
    wit_bindgen::generate!({
        path: "../runtara-wit/wit-p3",
        world: "runtara:workflow-guest/client",
        generate_all,
    });
}

/// Why an SDK call failed.
#[derive(Debug)]
pub enum Error {
    /// The host answered with the workflow API's error envelope.
    Api(ApiError),
    /// The request never got an API answer (transport refused or broke).
    Transport(String),
}

impl Error {
    /// The API error code, when the host answered.
    pub fn code(&self) -> Option<&ErrorCode> {
        match self {
            Self::Api(error) => Some(&error.code),
            Self::Transport(_) => None,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Api(error) => write!(f, "{error}"),
            Self::Transport(message) => write!(f, "transport: {message}"),
        }
    }
}

impl std::error::Error for Error {}

/// A raw workflow API response.
#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    /// The value of header `name`, if present.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// `Ok` for a 2xx answer, otherwise the decoded error envelope.
    pub fn into_result(self) -> Result<Self, Error> {
        if (200..300).contains(&self.status) {
            return Ok(self);
        }
        match serde_json::from_slice::<ApiError>(&self.body) {
            Ok(error) => Err(Error::Api(error)),
            Err(_) => Err(Error::Transport(format!(
                "workflow API answered {} without an error envelope",
                self.status
            ))),
        }
    }
}

/// The idempotency key of the next write: unique per launch. Every launch is
/// a fresh instance of the component, and several components of one launch
/// (a workflow's adapters) each count their own writes, so the count is
/// prefixed with a nonce drawn once per instance.
fn next_idempotency_key() -> String {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NONCE: OnceLock<u64> = OnceLock::new();
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nonce = *NONCE.get_or_init(instance_nonce);
    format!("sdk-{nonce:016x}-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

#[cfg(target_arch = "wasm32")]
fn instance_nonce() -> u64 {
    bindings::wasi::random::random::get_random_u64()
}

#[cfg(not(target_arch = "wasm32"))]
fn instance_nonce() -> u64 {
    0
}

#[cfg(target_arch = "wasm32")]
mod transport {
    use super::{Error, Response};
    use crate::bindings::wasi::http::client;
    use crate::bindings::wasi::http::types::{ErrorCode, Fields, Method, Request, Scheme};
    use crate::bindings::{wit_future, wit_stream};

    /// A response's body, read a piece at a time as the host hands it over.
    pub(crate) struct Pieces {
        reader: Option<wit_bindgen::StreamReader<u8>>,
        done: Option<wit_bindgen::FutureWriter<Result<(), ErrorCode>>>,
        /// How the body ended: whole, or cut by the host.
        ended: Option<
            wit_bindgen::FutureReader<
                Result<Option<crate::bindings::wasi::http::types::Fields>, ErrorCode>,
            >,
        >,
    }

    impl Pieces {
        /// The next piece as it arrives; `None` once the body is whole, and an
        /// error once if the host cut it (it stopped coming, or was too long).
        pub(crate) async fn next(&mut self) -> Option<Result<Vec<u8>, Error>> {
            const PIECE: usize = 16 * 1024;
            loop {
                let reader = self.reader.as_mut()?;
                let (status, piece) = reader.read(Vec::with_capacity(PIECE)).await;
                match status {
                    wit_bindgen::StreamResult::Complete(_) if !piece.is_empty() => {
                        return Some(Ok(piece));
                    }
                    wit_bindgen::StreamResult::Complete(_) => continue,
                    _ => {
                        self.reader = None;
                        if let Some(done) = self.done.take() {
                            let _ = done.write(Ok(())).await;
                        }
                        let cut = match self.ended.take() {
                            Some(ended) => ended.await.err(),
                            None => None,
                        };
                        return cut.map(|error| {
                            Err(Error::Transport(format!("the answer was cut: {error:?}")))
                        });
                    }
                }
            }
        }

        /// The rest of the body.
        pub(crate) async fn rest(&mut self) -> Vec<u8> {
            let mut body = Vec::new();
            while let Some(Ok(piece)) = self.next().await {
                body.extend_from_slice(&piece);
            }
            body
        }
    }

    pub(crate) async fn raw(
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<Vec<u8>>,
    ) -> Result<Response, Error> {
        let (status, headers, mut pieces) = raw_streamed(method, path, headers, body).await?;
        let body = pieces.rest().await;
        Ok(Response {
            status,
            headers,
            body,
        })
    }

    /// Like [`raw`], but answers the status and headers as soon as they come,
    /// and the body a piece at a time.
    pub(crate) async fn raw_streamed(
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<Vec<u8>>,
    ) -> Result<(u16, Vec<(String, String)>, Pieces), Error> {
        let mut all: Vec<(String, Vec<u8>)> = vec![(
            runtara_workflow_api::headers::API_VERSION.to_string(),
            runtara_workflow_api::api_version().into_bytes(),
        )];
        all.extend(
            headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.as_bytes().to_vec())),
        );
        let fields = Fields::from_list(&all)
            .map_err(|error| Error::Transport(format!("headers: {error:?}")))?;

        // No trailers. Both future writers below are written in this call's
        // own future: a dropped writer delivers its default from a detached
        // task, which outlives the call, and work after an agent's return
        // lets wasmtime 46 delete the task under its caller's subtask handle.
        let (trailers_tx, trailers_rx) =
            wit_future::new::<Result<Option<Fields>, ErrorCode>>(|| Ok(None));
        // The host buffers the whole body before it answers, so the body is
        // written while `send` waits: in the same future, so it progresses
        // under whatever drives this call (an async task or `block_on`) and is
        // dropped with it.
        let (contents, writer) = match body {
            Some(body) => {
                let (tx, rx) = wit_stream::new::<u8>();
                (Some(rx), Some((tx, body)))
            }
            None => (None, None),
        };
        let (request, _transmitted) = Request::new(fields, contents, trailers_rx, None);
        let method = match method {
            "GET" => Method::Get,
            "POST" => Method::Post,
            "PUT" => Method::Put,
            "PATCH" => Method::Patch,
            "DELETE" => Method::Delete,
            other => Method::Other(other.to_string()),
        };
        let set = request.set_method(&method).is_ok()
            && request.set_scheme(Some(&Scheme::Http)).is_ok()
            && request
                .set_authority(Some(runtara_workflow_api::HOST))
                .is_ok()
            && request.set_path_with_query(Some(path)).is_ok();
        if !set {
            return Err(Error::Transport("invalid request line".into()));
        }

        // The host reads the whole body, trailers included, before it answers.
        let write = async move {
            if let Some((mut tx, body)) = writer {
                tx.write_all(body).await;
            }
            let _ = trailers_tx.write(Ok(None)).await;
        };
        let (response, ()) = join(client::send(request), write).await;
        let response = response.map_err(|error| match error {
            // The host does not serve this store the workflow API: the call
            // is refused, as an import the store was not linked would be.
            ErrorCode::HttpRequestDenied => Error::Api(runtara_workflow_api::ApiError::new(
                runtara_workflow_api::ErrorCode::Denied,
                "the workflow API is not available in this context",
            )),
            error => Error::Transport(format!("{error:?}")),
        })?;
        let status = response.get_status_code();
        let headers = response
            .get_headers()
            .copy_all()
            .into_iter()
            .map(|(name, value)| (name, String::from_utf8_lossy(&value).into_owned()))
            .collect();
        let (done_tx, done_rx) = wit_future::new::<Result<(), ErrorCode>>(|| Ok(()));
        let (body, trailers) =
            crate::bindings::wasi::http::types::Response::consume_body(response, done_rx);
        Ok((
            status,
            headers,
            Pieces {
                reader: Some(body),
                done: Some(done_tx),
                ended: Some(trailers),
            },
        ))
    }

    pub(crate) async fn call(
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<Vec<u8>>,
    ) -> Result<Response, Error> {
        raw(method, path, headers, body).await?.into_result()
    }

    /// Poll `a` and `b` together until both are done.
    async fn join<A: std::future::Future, B: std::future::Future>(
        a: A,
        b: B,
    ) -> (A::Output, B::Output) {
        use std::task::Poll;
        let (mut a, mut b) = (std::pin::pin!(a), std::pin::pin!(b));
        let (mut ra, mut rb) = (None, None);
        std::future::poll_fn(|cx| {
            if ra.is_none()
                && let Poll::Ready(value) = a.as_mut().poll(cx)
            {
                ra = Some(value);
            }
            if rb.is_none()
                && let Poll::Ready(value) = b.as_mut().poll(cx)
            {
                rb = Some(value);
            }
            if ra.is_some() && rb.is_some() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
        (ra.expect("ready"), rb.expect("ready"))
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod transport {
    use super::{Error, Response};

    pub(crate) async fn raw(
        _method: &str,
        _path: &str,
        _headers: &[(&str, &str)],
        _body: Option<Vec<u8>>,
    ) -> Result<Response, Error> {
        Err(Error::Transport(
            "the workflow API is only reachable from a wasm32 guest".into(),
        ))
    }

    /// Nothing, outside a guest.
    pub(crate) struct Pieces;

    impl Pieces {
        pub(crate) async fn next(&mut self) -> Option<Result<Vec<u8>, Error>> {
            None
        }

        pub(crate) async fn rest(&mut self) -> Vec<u8> {
            Vec::new()
        }
    }

    pub(crate) async fn raw_streamed(
        _method: &str,
        _path: &str,
        _headers: &[(&str, &str)],
        _body: Option<Vec<u8>>,
    ) -> Result<(u16, Vec<(String, String)>, Pieces), Error> {
        Err(Error::Transport(
            "the workflow API is only reachable from a wasm32 guest".into(),
        ))
    }

    pub(crate) async fn call(
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<Vec<u8>>,
    ) -> Result<Response, Error> {
        raw(method, path, headers, body).await
    }
}

/// What a fresh launch's guest knows without asking. Told with its input or
/// on a missed lookup that its run had no checkpoint at all, it knows every
/// lookup of one it has not written since misses too, and that a lifecycle
/// poll right after that answer finds none pending. Appending events leaves
/// both standing, as an event only records what the run did. Any other kind of
/// call ends both, as the server may then have written state of its own.
mod known {
    use std::collections::BTreeSet;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// How long the lifecycle answer of a missed lookup stands for a poll.
    const SIGNALS_CLEAR_FOR: Duration = Duration::from_millis(250);

    struct Known {
        fresh: bool,
        written: BTreeSet<String>,
        signals_clear: Option<Instant>,
    }

    static KNOWN: Mutex<Known> = Mutex::new(Known {
        fresh: false,
        written: BTreeSet::new(),
        signals_clear: None,
    });

    fn with<T>(f: impl FnOnce(&mut Known) -> T) -> T {
        f(&mut KNOWN.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// The run has no checkpoint `id`, without asking.
    pub(crate) fn absent(id: &str) -> bool {
        with(|known| known.fresh && !known.written.contains(id))
    }

    /// The server said the run has no checkpoint, and whether no lifecycle
    /// signal was pending.
    pub(crate) fn told_fresh(signals_clear: bool) {
        with(|known| {
            known.fresh = true;
            known.signals_clear = signals_clear.then(Instant::now);
        })
    }

    pub(crate) fn wrote(id: &str) {
        with(|known| {
            known.written.insert(id.to_owned());
        })
    }

    /// No lifecycle signal is pending, as told just now; answers once.
    pub(crate) fn signals_clear() -> bool {
        with(|known| {
            known
                .signals_clear
                .take()
                .is_some_and(|at| at.elapsed() < SIGNALS_CLEAR_FOR)
        })
    }

    /// A call other than a checkpoint write or a lifecycle poll.
    pub(crate) fn forget() {
        with(|known| {
            known.fresh = false;
            known.written.clear();
            known.signals_clear = None;
        })
    }

    /// Whether `method` `path` leaves what is known standing: a write of a
    /// checkpoint by its key, a lifecycle poll, or appended events.
    pub(crate) fn keeps(method: &str, path: &str) -> bool {
        let checkpoint_write = method == "PUT"
            && path
                .strip_prefix("/v1/checkpoints/")
                .is_some_and(|key| !key.is_empty() && !key.contains('/'));
        checkpoint_write
            || (method == "GET" && path == "/v1/signals/lifecycle")
            || (method == "POST" && path == "/v1/events")
    }
}

/// Send one workflow API request. Writes get an `Idempotency-Key`.
pub async fn call(
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<Vec<u8>>,
) -> Result<Response, Error> {
    if !known::keeps(method, path) {
        known::forget();
    }
    if method == "GET" {
        return transport::call(method, path, headers, body).await;
    }
    let key = next_idempotency_key();
    let mut all = vec![(runtara_workflow_api::headers::IDEMPOTENCY_KEY, key.as_str())];
    all.extend_from_slice(headers);
    transport::call(method, path, &all, body).await
}

/// `GET /v1/run`.
pub async fn run_info() -> Result<RunInfo, Error> {
    let response = call("GET", "/v1/run", &[], None).await?;
    serde_json::from_slice(&response.body)
        .map_err(|error| Error::Transport(format!("run info: {error}")))
}

/// `GET /v1/run/input`: the raw `{data, variables}` input envelope. A fresh
/// launch is told with it that its run has no checkpoint.
pub async fn input() -> Result<Vec<u8>, Error> {
    use runtara_workflow_api::headers::{CHECKPOINTS, LIFECYCLE};
    let response = call("GET", "/v1/run/input", &[], None).await?;
    if response.header(CHECKPOINTS) == Some("none") {
        known::told_fresh(response.header(LIFECYCLE) == Some("none"));
    }
    Ok(response.body)
}

/// `POST /v1/run/outcome`. Call it once, then return from `run`.
pub async fn post_outcome(outcome: PostedOutcome) -> Result<(), Error> {
    let (kind, body) = match outcome {
        PostedOutcome::Completed(output) => (runtara_workflow_api::OutcomeKind::Completed, output),
        PostedOutcome::Failed(error) => (
            runtara_workflow_api::OutcomeKind::Failed,
            serde_json::to_vec(&error).map_err(|e| Error::Transport(e.to_string()))?,
        ),
        PostedOutcome::Suspended(suspension) => (
            runtara_workflow_api::OutcomeKind::Suspended,
            serde_json::to_vec(&suspension).map_err(|e| Error::Transport(e.to_string()))?,
        ),
    };
    call(
        "POST",
        "/v1/run/outcome",
        &[(runtara_workflow_api::headers::OUTCOME, kind.as_str())],
        Some(body),
    )
    .await
    .map(|_| ())
}

/// The result of [`checkpoint`].
#[derive(Debug, Clone, PartialEq)]
pub struct CheckpointWritten {
    /// False when the checkpoint already existed; `state` is the one that won.
    pub stored: bool,
    pub state: Vec<u8>,
    /// A lifecycle command waiting for the run; read it with
    /// [`poll_lifecycle_signal`].
    pub pending_signal: Option<runtara_workflow_api::LifecycleNotice>,
    /// A custom signal waiting at this checkpoint; read it with
    /// [`poll_custom_signal`].
    pub custom_signal: Option<runtara_workflow_api::CustomSignalNotice>,
}

/// A lifecycle command delivered by [`poll_lifecycle_signal`].
#[derive(Debug, Clone, PartialEq)]
pub struct LifecycleSignal {
    pub notice: runtara_workflow_api::LifecycleNotice,
    pub payload: Vec<u8>,
}

/// The path of a durability key under `prefix`: the key as it is, one path
/// segment, never encoded (`runtara_durable_keys`). A text that is not a key
/// is never sent: it is refused here as the host would refuse it.
fn key_path(prefix: &str, key: &str) -> Result<String, Error> {
    runtara_workflow_api::validate_key(key)
        .map_err(|why| Error::Api(ApiError::new(ErrorCode::Invalid, format!("`{key}`: {why}"))))?;
    Ok(format!("{prefix}/{key}"))
}

/// An opaque id (a command's, a connection's, an operation's, a run's, a
/// task's, an agent's or a capability's) as one path segment: every byte
/// outside RFC 3986's unreserved characters percent-encoded, so `/` and `%`
/// in an id never split or alter the path. The host's router decodes it.
fn id_path(prefix: &str, id: &str) -> String {
    format!("{prefix}/{}", segment(id))
}

fn segment(id: &str) -> String {
    let mut out = String::with_capacity(id.len());
    for byte in id.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn header_json<T: serde::de::DeserializeOwned>(response: &Response, name: &str) -> Option<T> {
    serde_json::from_str(response.header(name)?).ok()
}

/// `GET /v1/checkpoints/{id}`: the committed state, if any. A run the server
/// said has no checkpoint (a fresh launch) asks only about those it wrote.
pub async fn get_checkpoint(id: &str) -> Result<Option<Vec<u8>>, Error> {
    use runtara_workflow_api::headers::{CHECKPOINTS, LIFECYCLE};
    if known::absent(id) {
        return Ok(None);
    }
    let response = transport::raw("GET", &key_path("/v1/checkpoints", id)?, &[], None).await?;
    if response.status == 404 && response.header(CHECKPOINTS) == Some("none") {
        known::told_fresh(response.header(LIFECYCLE) == Some("none"));
    }
    match response.into_result() {
        Ok(response) => Ok(Some(response.body)),
        Err(Error::Api(error)) if error.code == ErrorCode::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// `PUT /v1/checkpoints/{id}`: commit `state`; the first committed state wins.
pub async fn checkpoint(id: &str, state: Vec<u8>) -> Result<CheckpointWritten, Error> {
    known::wrote(id);
    let response = call("PUT", &key_path("/v1/checkpoints", id)?, &[], Some(state)).await?;
    Ok(CheckpointWritten {
        stored: response.status == 201,
        pending_signal: header_json(&response, runtara_workflow_api::headers::PENDING_SIGNAL),
        custom_signal: header_json(&response, runtara_workflow_api::headers::CUSTOM_SIGNAL),
        state: response.body,
    })
}

/// `POST /v1/checkpoints/{id}/retry-attempts`.
pub async fn record_retry_attempt(
    id: &str,
    attempt_number: u32,
    error_message: Option<&str>,
) -> Result<(), Error> {
    let body = serde_json::json!({"attemptNumber": attempt_number, "errorMessage": error_message});
    call(
        "POST",
        &format!("{}/retry-attempts", key_path("/v1/checkpoints", id)?),
        &[("content-type", "application/json")],
        Some(body.to_string().into_bytes()),
    )
    .await
    .map(|_| ())
}

/// `GET /v1/signals/lifecycle`: the pending lifecycle command, unacknowledged.
pub async fn poll_lifecycle_signal() -> Result<Option<LifecycleSignal>, Error> {
    if known::signals_clear() {
        return Ok(None);
    }
    let response = call("GET", "/v1/signals/lifecycle", &[], None).await?;
    if response.status == 204 {
        return Ok(None);
    }
    let notice = header_json(&response, runtara_workflow_api::headers::SIGNAL)
        .ok_or_else(|| Error::Transport("lifecycle signal without its notice".into()))?;
    Ok(Some(LifecycleSignal {
        notice,
        payload: response.body,
    }))
}

/// `POST /v1/signals/lifecycle/{commandId}/ack`: whether it applied.
pub async fn ack_lifecycle_signal(command_id: &str, signal_type: &str) -> Result<bool, Error> {
    let body = serde_json::json!({"signalType": signal_type});
    let response = call(
        "POST",
        &format!("{}/ack", id_path("/v1/signals/lifecycle", command_id)),
        &[("content-type", "application/json")],
        Some(body.to_string().into_bytes()),
    )
    .await?;
    let applied: serde_json::Value = serde_json::from_slice(&response.body)
        .map_err(|e| Error::Transport(format!("acknowledgement: {e}")))?;
    Ok(applied["applied"].as_bool().unwrap_or(false))
}

/// `POST /v1/signals/lifecycle/check`: handle the pending lifecycle command;
/// true when a stop-like command was handled and the run should return.
pub async fn check_lifecycle_signals() -> Result<bool, Error> {
    let response = call("POST", "/v1/signals/lifecycle/check", &[], None).await?;
    let answer: serde_json::Value = serde_json::from_slice(&response.body)
        .map_err(|e| Error::Transport(format!("signal check: {e}")))?;
    Ok(answer["stopped"].as_bool().unwrap_or(false))
}

/// `POST /v1/signals/lifecycle/cancelled`: whether a cancel is pending
/// (acknowledging it) or was already handled.
pub async fn lifecycle_cancelled() -> Result<bool, Error> {
    let response = call("POST", "/v1/signals/lifecycle/cancelled", &[], None).await?;
    let answer: serde_json::Value = serde_json::from_slice(&response.body)
        .map_err(|e| Error::Transport(format!("cancel check: {e}")))?;
    Ok(answer["cancelled"].as_bool().unwrap_or(false))
}

/// `GET /v1/signals/custom/{checkpointId}`, waiting up to `wait_ms`.
pub async fn poll_custom_signal(
    checkpoint_id: &str,
    wait_ms: u64,
) -> Result<Option<Vec<u8>>, Error> {
    let path = format!(
        "{}?waitMs={wait_ms}",
        key_path("/v1/signals/custom", checkpoint_id)?
    );
    let response = call("GET", &path, &[], None).await?;
    Ok((response.status == 200).then_some(response.body))
}

/// `GET /v1/time`: persistence time in ms since the Unix epoch.
pub async fn now_ms() -> Result<u64, Error> {
    let response = call("GET", "/v1/time", &[], None).await?;
    let now: serde_json::Value = serde_json::from_slice(&response.body)
        .map_err(|e| Error::Transport(format!("time: {e}")))?;
    now["nowMs"]
        .as_u64()
        .ok_or_else(|| Error::Transport("time without nowMs".into()))
}

/// `POST /v1/heartbeat`.
pub async fn heartbeat() -> Result<(), Error> {
    call("POST", "/v1/heartbeat", &[], None).await.map(|_| ())
}

/// `POST /v1/events`: append `events` in order, as one NDJSON batch.
pub async fn emit_events(events: &[runtara_workflow_api::Event]) -> Result<(), Error> {
    let mut body = Vec::new();
    for event in events {
        serde_json::to_writer(&mut body, event).map_err(|e| Error::Transport(e.to_string()))?;
        body.push(b'\n');
    }
    call(
        "POST",
        "/v1/events",
        &[("content-type", "application/x-ndjson")],
        Some(body),
    )
    .await
    .map(|_| ())
}

/// `PATCH /v1/state/{key}`: merge `patch` into the run's published state, once
/// per SetState step `key` (its state key, `<frames>_s`).
pub async fn set_state(
    key: &str,
    patch: &serde_json::Map<String, serde_json::Value>,
) -> Result<(), Error> {
    let body = serde_json::to_vec(patch).map_err(|e| Error::Transport(e.to_string()))?;
    call(
        "PATCH",
        &key_path("/v1/state", key)?,
        &[("content-type", "application/json")],
        Some(body),
    )
    .await
    .map(|_| ())
}

/// `GET /v1/state/{key}`: the run's published state, read by GetState step
/// `key` (its state key, `<frames>_s`).
pub async fn get_state(key: &str) -> Result<serde_json::Map<String, serde_json::Value>, Error> {
    let response = call("GET", &key_path("/v1/state", key)?, &[], None).await?;
    serde_json::from_slice(&response.body).map_err(|e| Error::Transport(format!("state: {e}")))
}

/// `PUT /v1/inputs/{signalId}`: register a managed input. `descriptor` must
/// carry `signal_id`; tenant and run come from the host, never from it.
pub async fn register_input(
    descriptor: &serde_json::Map<String, serde_json::Value>,
    deadline_ms: Option<u64>,
) -> Result<(), Error> {
    let signal_id = descriptor
        .get("signal_id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| Error::Transport("an input descriptor needs a signal_id".into()))?;
    let body = serde_json::json!({"descriptor": descriptor, "deadlineMs": deadline_ms});
    call(
        "PUT",
        &key_path("/v1/inputs", signal_id)?,
        &[("content-type", "application/json")],
        Some(body.to_string().into_bytes()),
    )
    .await
    .map(|_| ())
}

/// `GET /v1/inputs/{signalId}`, waiting up to `wait_ms` while it is open.
pub async fn poll_input(
    signal_id: &str,
    wait_ms: u64,
) -> Result<runtara_workflow_api::InputRead, Error> {
    let path = format!("{}?waitMs={wait_ms}", key_path("/v1/inputs", signal_id)?);
    let response = call("GET", &path, &[], None).await?;
    serde_json::from_slice(&response.body).map_err(|e| Error::Transport(format!("input: {e}")))
}

/// `DELETE /v1/inputs/{signalId}`: abandon the input; returns its final state.
pub async fn close_input(signal_id: &str) -> Result<runtara_workflow_api::InputRead, Error> {
    let response = call("DELETE", &key_path("/v1/inputs", signal_id)?, &[], None).await?;
    serde_json::from_slice(&response.body).map_err(|e| Error::Transport(format!("input: {e}")))
}

/// `PUT /v1/waits/{key}`: register the WaitForInstances step `key`'s wait on
/// `instance_ids` (its direct child runs), or find it on replay, and read it.
/// A pending read (`resolution` null) carries the `waitId` to suspend on.
pub async fn register_wait(
    key: &str,
    instance_ids: &[String],
    mode: &str,
    deadline_ms: Option<u64>,
) -> Result<serde_json::Value, Error> {
    let body =
        serde_json::json!({"instanceIds": instance_ids, "mode": mode, "deadlineMs": deadline_ms});
    let response = call(
        "PUT",
        &key_path("/v1/waits", key)?,
        &[("content-type", "application/json")],
        Some(body.to_string().into_bytes()),
    )
    .await?;
    serde_json::from_slice(&response.body).map_err(|e| Error::Transport(format!("wait: {e}")))
}

/// `GET /v1/waits/{key}`, waiting up to `wait_ms` while it is pending.
pub async fn poll_wait(key: &str, wait_ms: u64) -> Result<serde_json::Value, Error> {
    let path = format!("{}?waitMs={wait_ms}", key_path("/v1/waits", key)?);
    let response = call("GET", &path, &[], None).await?;
    serde_json::from_slice(&response.body).map_err(|e| Error::Transport(format!("wait: {e}")))
}

/// `DELETE /v1/waits/{key}`: drop the settled wait once its result is kept.
pub async fn release_wait(key: &str) -> Result<(), Error> {
    call("DELETE", &key_path("/v1/waits", key)?, &[], None)
        .await
        .map(|_| ())
}

/// `PUT /v1/run/deadline`: end the run `abort_after_ms` from now at the
/// latest. It can only shorten the launch deadline.
pub async fn set_deadline(abort_after_ms: u64) -> Result<(), Error> {
    let body = serde_json::json!({"abortAfterMs": abort_after_ms});
    call(
        "PUT",
        "/v1/run/deadline",
        &[("content-type", "application/json")],
        Some(body.to_string().into_bytes()),
    )
    .await
    .map(|_| ())
}

/// `GET /v1/connections/{id}`: the safe descriptor of a connection (JSON).
pub async fn describe_connection(connection_id: &str) -> Result<serde_json::Value, Error> {
    let response = call("GET", &id_path("/v1/connections", connection_id), &[], None).await?;
    serde_json::from_slice(&response.body).map_err(|e| Error::Transport(format!("connection: {e}")))
}

/// `POST /v1/connections/{id}/resources`: resolve a resource request.
pub async fn resolve_resource(
    connection_id: &str,
    request: &serde_json::Value,
) -> Result<serde_json::Value, Error> {
    let response = call(
        "POST",
        &format!("{}/resources", id_path("/v1/connections", connection_id)),
        &[("content-type", "application/json")],
        Some(request.to_string().into_bytes()),
    )
    .await?;
    serde_json::from_slice(&response.body).map_err(|e| Error::Transport(format!("resource: {e}")))
}

/// `POST /v1/connections/{id}/sql/{operation}` with a
/// `runtara-database-contract` request; database failures arrive as
/// `database-error` with the `DatabaseError` in `details`.
pub async fn sql(
    connection_id: &str,
    operation: runtara_workflow_api::SqlOperation,
    request: &serde_json::Value,
) -> Result<serde_json::Value, Error> {
    let body = sql_bytes(connection_id, operation, request.to_string().into_bytes()).await?;
    serde_json::from_slice(&body).map_err(|e| Error::Transport(format!("sql: {e}")))
}

/// [`sql`] over an already encoded request, answering the response bytes:
/// for callers that bound or decode them themselves.
pub async fn sql_bytes(
    connection_id: &str,
    operation: runtara_workflow_api::SqlOperation,
    request: Vec<u8>,
) -> Result<Vec<u8>, Error> {
    let operation = match operation {
        runtara_workflow_api::SqlOperation::Query => "query",
        runtara_workflow_api::SqlOperation::Execute => "execute",
        runtara_workflow_api::SqlOperation::Batch => "batch",
    };
    let response = call(
        "POST",
        &format!(
            "{}/sql/{operation}",
            id_path("/v1/connections", connection_id)
        ),
        &[("content-type", "application/json")],
        Some(request),
    )
    .await?;
    Ok(response.body)
}

/// The result of [`http`]: the upstream answer, or the call's failure with
/// whatever upstream body was received.
#[derive(Debug, Clone)]
pub enum Outbound {
    Reply {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    },
    Failed {
        failure: runtara_workflow_api::OutboundFailure,
        body: Vec<u8>,
    },
}

/// `POST /v1/http`: an outbound call through a connection or the outbound
/// guard. Outbound headers travel in the metadata, never as request headers.
pub async fn http(
    meta: &runtara_workflow_api::OutboundMeta,
    body: Option<Vec<u8>>,
) -> Result<Outbound, Error> {
    // Body presence is the SDK's to say: an empty body is still a body.
    let mut meta = meta.clone();
    meta.has_body = body.is_some();
    let meta_json = serde_json::to_string(&meta).map_err(|e| Error::Transport(e.to_string()))?;
    let raw = call_raw(
        "POST",
        "/v1/http",
        &[(runtara_workflow_api::headers::OUTBOUND, meta_json.as_str())],
        body,
    )
    .await?;
    if raw.status == 502
        && let Some(failure) = header_json(&raw, runtara_workflow_api::headers::ERROR)
    {
        return Ok(Outbound::Failed {
            failure,
            body: raw.body,
        });
    }
    let raw = raw.into_result()?;
    let status = raw
        .header(runtara_workflow_api::headers::UPSTREAM_STATUS)
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| Error::Transport("reply without an upstream status".into()))?;
    let headers =
        header_json(&raw, runtara_workflow_api::headers::UPSTREAM_HEADERS).unwrap_or_default();
    Ok(Outbound::Reply {
        status,
        headers,
        body: raw.body,
    })
}

/// An outbound call's answer whose body arrives a piece at a time.
pub struct OutboundStream {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pieces: transport::Pieces,
}

impl OutboundStream {
    /// The next piece of the body as it arrives; `None` once it is whole, and
    /// an error if the host cut it (it stopped coming, or was too long).
    pub async fn next_piece(&mut self) -> Option<Result<Vec<u8>, Error>> {
        self.pieces.next().await
    }

    /// The rest of the body.
    pub async fn rest(&mut self) -> Vec<u8> {
        self.pieces.rest().await
    }
}

/// The result of [`http_streamed`]: the upstream answer, its body to come,
/// or the call's failure with whatever upstream body was received.
pub enum StreamedOutbound {
    Reply(OutboundStream),
    Failed {
        failure: runtara_workflow_api::OutboundFailure,
        body: Vec<u8>,
    },
}

/// `POST /v1/http` with `stream`: an outbound call whose answer's body is
/// handed over as it arrives, for an answer written a piece at a time (a
/// model's). The answer is kept for no retry: calling again makes the call
/// again.
pub async fn http_streamed(
    meta: &runtara_workflow_api::OutboundMeta,
    body: Option<Vec<u8>>,
) -> Result<StreamedOutbound, Error> {
    let mut meta = meta.clone();
    meta.has_body = body.is_some();
    meta.stream = true;
    let meta_json = serde_json::to_string(&meta).map_err(|e| Error::Transport(e.to_string()))?;
    if !known::keeps("POST", "/v1/http") {
        known::forget();
    }
    let key = next_idempotency_key();
    let (status, headers, mut pieces) = transport::raw_streamed(
        "POST",
        "/v1/http",
        &[
            (runtara_workflow_api::headers::IDEMPOTENCY_KEY, key.as_str()),
            (runtara_workflow_api::headers::OUTBOUND, meta_json.as_str()),
        ],
        body,
    )
    .await?;
    let header = |name: &str| {
        headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.clone())
    };
    // A failure, or the API's own refusal, is read whole.
    if !(200..300).contains(&status) {
        let failure = header(runtara_workflow_api::headers::ERROR);
        let response = Response {
            status,
            headers: headers.clone(),
            body: pieces.rest().await,
        };
        if status == 502
            && let Some(failure) = failure.and_then(|failure| serde_json::from_str(&failure).ok())
        {
            return Ok(StreamedOutbound::Failed {
                failure,
                body: response.body,
            });
        }
        response.into_result()?;
        return Err(Error::Transport("an unexpected answer".into()));
    }
    let upstream_status = header(runtara_workflow_api::headers::UPSTREAM_STATUS)
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| Error::Transport("reply without an upstream status".into()))?;
    let upstream_headers = header(runtara_workflow_api::headers::UPSTREAM_HEADERS)
        .and_then(|value| serde_json::from_str(&value).ok())
        .unwrap_or_default();
    Ok(StreamedOutbound::Reply(OutboundStream {
        status: upstream_status,
        headers: upstream_headers,
        pieces,
    }))
}

/// Like [`call`], but hands back non-2xx answers instead of decoding them.
async fn call_raw(
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<Vec<u8>>,
) -> Result<Response, Error> {
    if !known::keeps(method, path) {
        known::forget();
    }
    let key = next_idempotency_key();
    let mut all = vec![(runtara_workflow_api::headers::IDEMPOTENCY_KEY, key.as_str())];
    all.extend_from_slice(headers);
    transport::raw(method, path, &all, body).await
}

/// `POST /v1/operations`: enter the operation of the call site
/// `checkpoint_key` at `attempt`. Returns its id, and with `load` the
/// continuation saved for it.
pub async fn enter_operation(
    checkpoint_key: &str,
    attempt: u32,
    load: bool,
) -> Result<(String, Option<Vec<u8>>), Error> {
    let body =
        serde_json::json!({"checkpointKey": checkpoint_key, "attempt": attempt, "load": load});
    let response = call(
        "POST",
        "/v1/operations",
        &[("content-type", "application/json")],
        Some(body.to_string().into_bytes()),
    )
    .await?;
    let id = response
        .header(runtara_workflow_api::headers::OPERATION)
        .ok_or_else(|| Error::Transport("operation without an id".into()))?
        .to_string();
    Ok((id, (response.status == 200).then_some(response.body)))
}

/// `POST /v1/operations/{id}/suspend`: keep `state` as the continuation and
/// leave the operation suspended on `wakes`.
pub async fn suspend_operation(
    operation_id: &str,
    state: Vec<u8>,
    wakes: &[runtara_workflow_api::Wake],
) -> Result<(), Error> {
    let wakes = serde_json::to_string(wakes).map_err(|e| Error::Transport(e.to_string()))?;
    call(
        "POST",
        &format!("{}/suspend", id_path("/v1/operations", operation_id)),
        &[(runtara_workflow_api::headers::WAKES, wakes.as_str())],
        Some(state),
    )
    .await
    .map(|_| ())
}

/// `POST /v1/operations/{id}/exit`: leave the operation; a failure discards
/// what it kept.
pub async fn exit_operation(operation_id: &str, failed: bool) -> Result<(), Error> {
    let body = serde_json::json!({"failed": failed});
    call(
        "POST",
        &format!("{}/exit", id_path("/v1/operations", operation_id)),
        &[("content-type", "application/json")],
        Some(body.to_string().into_bytes()),
    )
    .await
    .map(|_| ())
}

/// `DELETE /v1/operations/{id}`: drop everything kept for the operation.
pub async fn release_operation(operation_id: &str) -> Result<(), Error> {
    call(
        "DELETE",
        &id_path("/v1/operations", operation_id),
        &[],
        None,
    )
    .await
    .map(|_| ())
}

/// `/v1/instances`: run a control call, inside the entered `operation` when
/// it changes another run. The answer is the call's JSON result.
pub async fn control(
    call: &runtara_workflow_api::ControlCall,
    operation: Option<&str>,
) -> Result<serde_json::Value, Error> {
    use runtara_workflow_api::ControlCall;
    let instance = |id: &str| id_path("/v1/instances", id);
    let (method, path, body) = match call {
        ControlCall::Start(body) => ("POST", "/v1/instances".to_string(), Some(body)),
        ControlCall::Get(id) => ("GET", instance(id), None),
        ControlCall::GetState(id) => ("GET", format!("{}/state", instance(id)), None),
        ControlCall::Query(body) => ("POST", "/v1/instances/query".to_string(), Some(body)),
        ControlCall::PendingSignals(body) => (
            "POST",
            "/v1/instances/signals/pending".to_string(),
            Some(body),
        ),
        ControlCall::SendSignal(id, body) => {
            ("POST", format!("{}/signals", instance(id)), Some(body))
        }
        ControlCall::Cancel(id, body) => ("POST", format!("{}/cancel", instance(id)), Some(body)),
        ControlCall::Pause(id) => ("POST", format!("{}/pause", instance(id)), None),
        ControlCall::Resume(id) => ("POST", format!("{}/resume", instance(id)), None),
        ControlCall::ConversationSend(body) => {
            ("POST", "/v1/conversations/send".to_string(), Some(body))
        }
        ControlCall::ConversationHistory(body) => {
            ("POST", "/v1/conversations/history".to_string(), Some(body))
        }
        ControlCall::ConversationDelta(body) => {
            ("POST", "/v1/conversations/delta".to_string(), Some(body))
        }
        ControlCall::RunsQuery(body) => ("POST", "/v1/runs/query".to_string(), Some(body)),
        ControlCall::RunsLatest(body) => ("POST", "/v1/runs/latest".to_string(), Some(body)),
    };
    let mut headers = vec![("content-type", "application/json")];
    if let Some(operation) = operation {
        headers.push((runtara_workflow_api::headers::OPERATION, operation));
    }
    let response = call_json(method, &path, &headers, body).await?;
    serde_json::from_slice(&response.body).map_err(|e| Error::Transport(format!("control: {e}")))
}

async fn call_json(
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&serde_json::Value>,
) -> Result<Response, Error> {
    let body = body
        .filter(|body| !body.is_null())
        .map(|body| body.to_string().into_bytes());
    call(method, path, headers, body).await
}

/// `POST /v1/trusted/{agentId}/{capabilityId}`: run an approved built-in
/// capability with the tenant's `connection_id`. Failures arrive as
/// `trusted-error` with the agent error envelope in `details`.
pub async fn trusted(
    agent_id: &str,
    capability_id: &str,
    connection_id: &str,
    input: &serde_json::Value,
    operation: Option<&str>,
) -> Result<serde_json::Value, Error> {
    let path = format!(
        "{}/{}",
        id_path("/v1/trusted", agent_id),
        segment(capability_id)
    );
    let mut headers = vec![("content-type", "application/json")];
    if let Some(operation) = operation {
        headers.push((runtara_workflow_api::headers::OPERATION, operation));
    }
    let body = serde_json::json!({"connectionId": connection_id, "input": input});
    let response = call_json("POST", &path, &headers, Some(&body)).await?;
    serde_json::from_slice(&response.body).map_err(|e| Error::Transport(format!("trusted: {e}")))
}

/// `GET /v1/time/sleep`: wait `ms`, keeping the run's resources; the host
/// shows the run waiting in process meanwhile. Dropping the call ends the
/// wait. When the host cannot hold it, the wait runs on the guest's own
/// clock, so it is never cut short.
#[cfg(target_arch = "wasm32")]
pub async fn sleep(ms: u64) {
    if call("GET", &format!("/v1/time/sleep?ms={ms}"), &[], None)
        .await
        .is_err()
    {
        bindings::wasi::clocks::monotonic_clock::wait_for(ms.saturating_mul(1_000_000)).await;
    }
}

/// `POST /v1/run/alarm`: arm the run's cleanup alarm. `after_ms` from now the
/// host aborts the whole execution; dropping the call first disarms it. It
/// never succeeds: it answers only when the alarm cannot be armed or has
/// expired.
pub async fn alarm(after_ms: u64) -> Error {
    let body = serde_json::json!({"afterMs": after_ms});
    match call(
        "POST",
        "/v1/run/alarm",
        &[("content-type", "application/json")],
        Some(body.to_string().into_bytes()),
    )
    .await
    {
        Ok(_) => Error::Transport("the cleanup alarm answered without expiring".into()),
        Err(error) => error,
    }
}

/// How long one `GET /v1/tasks/{id}/outcome` is held before it answers
/// `202`; [`task_join`] asks again until the task is terminal.
const TASK_JOIN_WAIT_MS: u64 = 30_000;

/// `POST /v1/tasks`: start a child run of `start.binding` with `input`; its
/// task id.
pub async fn task_start(
    start: &runtara_workflow_api::TaskStart,
    input: Vec<u8>,
) -> Result<String, Error> {
    let meta = serde_json::to_string(start)
        .map_err(|e| Error::Transport(format!("task metadata: {e}")))?;
    let response = call(
        "POST",
        "/v1/tasks",
        &[(runtara_workflow_api::headers::TASK, meta.as_str())],
        Some(input),
    )
    .await?;
    serde_json::from_slice::<runtara_workflow_api::TaskStarted>(&response.body)
        .map(|started| started.task_id)
        .map_err(|e| Error::Transport(format!("task start: {e}")))
}

/// `GET /v1/tasks/{id}/outcome`: the task's outcome once its execution was
/// destroyed, waiting up to `wait_ms`; `None` while it runs.
pub async fn task_outcome(
    task_id: &str,
    wait_ms: u64,
) -> Result<Option<runtara_workflow_api::TaskOutcome>, Error> {
    let path = format!("{}/outcome?waitMs={wait_ms}", id_path("/v1/tasks", task_id));
    let response = call("GET", &path, &[], None).await?;
    if response.status == 202 {
        return Ok(None);
    }
    let kind = response
        .header(runtara_workflow_api::headers::OUTCOME)
        .ok_or_else(|| Error::Transport("task outcome without Runtara-Outcome".into()))?;
    runtara_workflow_api::TaskOutcome::parse(kind, &response.body)
        .map(Some)
        .map_err(Error::Transport)
}

/// The task's outcome, asking until its execution was destroyed.
pub async fn task_join(task_id: &str) -> Result<runtara_workflow_api::TaskOutcome, Error> {
    loop {
        if let Some(outcome) = task_outcome(task_id, TASK_JOIN_WAIT_MS).await? {
            return Ok(outcome);
        }
    }
}

/// `POST /v1/tasks/{id}/cancel`.
pub async fn task_cancel(task_id: &str) -> Result<runtara_workflow_api::CancelStatus, Error> {
    let path = format!("{}/cancel", id_path("/v1/tasks", task_id));
    let response = call("POST", &path, &[], None).await?;
    serde_json::from_slice::<runtara_workflow_api::CancelAnswer>(&response.body)
        .map(|answer| answer.status)
        .map_err(|e| Error::Transport(format!("task cancel: {e}")))
}

/// `DELETE /v1/tasks/{id}`: cancel and reap the task. Idempotent.
pub async fn task_release(task_id: &str) -> Result<(), Error> {
    call("DELETE", &id_path("/v1/tasks", task_id), &[], None)
        .await
        .map(|_| ())
}

/// `POST /v1/debug/breakpoint`: wait at a breakpoint for up to `wait_ms`.
/// True when the run was resumed, false when the wait ran out.
pub async fn breakpoint(wait_ms: u64) -> Result<bool, Error> {
    let body = serde_json::json!({"waitMs": wait_ms});
    let response = call(
        "POST",
        "/v1/debug/breakpoint",
        &[("content-type", "application/json")],
        Some(body.to_string().into_bytes()),
    )
    .await?;
    Ok(response.status == 200)
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn a_key_is_sent_as_it_is_and_a_text_that_is_no_key_is_not_sent() {
        assert_eq!(
            key_path("/v1/checkpoints", "rows~2.charge_e7").unwrap(),
            "/v1/checkpoints/rows~2.charge_e7"
        );
        for text in ["", "g/1/0", "Charge", "a b", "charge_x"] {
            let refused = key_path("/v1/checkpoints", text).unwrap_err();
            assert_eq!(refused.code(), Some(&ErrorCode::Invalid), "{text}");
        }
        // An opaque id is one segment whatever it holds.
        assert_eq!(id_path("/v1/tasks", "a/b c"), "/v1/tasks/a%2Fb%20c");
    }
}

#[cfg(test)]
mod known_tests {
    use super::known;

    #[test]
    fn a_fresh_run_knows_lookups_miss_until_it_writes_or_calls_otherwise() {
        known::forget();
        assert!(!known::absent("step"));
        known::told_fresh(true);
        assert!(known::absent("step"));
        assert!(known::absent("step_a1"));
        // A poll right after the answer finds none pending, once.
        assert!(known::signals_clear());
        assert!(!known::signals_clear());
        // What it wrote, it asks about.
        known::wrote("step");
        assert!(!known::absent("step"));
        assert!(known::absent("other"));
        // A checkpoint write, a lifecycle poll and events leave that standing.
        assert!(known::keeps("PUT", "/v1/checkpoints/step"));
        assert!(known::keeps("GET", "/v1/signals/lifecycle"));
        assert!(known::keeps("POST", "/v1/events"));
        // Any other call may have the server write state: forgotten.
        assert!(!known::keeps("POST", "/v1/checkpoints/step/retry-attempts"));
        assert!(!known::keeps("GET", "/v1/checkpoints/step"));
        known::forget();
        assert!(!known::absent("other"));
        // Told no lifecycle answer, a poll asks.
        known::told_fresh(false);
        assert!(!known::signals_clear());
        known::forget();
    }
}

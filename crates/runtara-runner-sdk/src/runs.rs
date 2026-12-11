// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runs: what a runner holds, whatever a guest runs in. Each placed run is a
//! guest its [`Launcher`] started and the task here that sees it through.
//!
//! A run whose workflow the runner does not hold has it fetched first, from
//! the server that placed the run and as that run ([`RunChannel`]), and made
//! ready by the launcher ([`Launcher::prepare`]).
//!
//! The guest holds nothing but itself. Its workflow API calls come to the
//! runner over a connection the launcher hands the [`Relay`], which sends
//! each to the server's run channel and adds there what the guest never
//! sees: the launch's credential. When the guest ends without having posted
//! an outcome (it trapped, was killed, ran out of time), the runner posts the
//! failed one, so the server always learns how a run ended from the run.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use runtara_workflow_api::{Caps, headers};
use serde_json::json;
use zeroize::Zeroizing;

use crate::protocol::{
    ARTIFACTS_PATH, GuestLimits, MAX_ARTIFACT_BYTES, Place, RUN_PROTOCOL, Registered, RunIdentity,
    RunSpec, RunState, RunnerDescription, valid_digest, valid_tenant,
};
use crate::tls::{Client, Identity};

/// How long a run placed before the server has said which tenants this
/// runner serves waits to be told.
const TOLD_WAIT: Duration = Duration::from_secs(5);
/// How long past its lifetime a guest is left to end by itself.
const LIFETIME_GRACE: Duration = Duration::from_secs(5);
/// How long an ended run's state is kept for its server to ask.
const KEPT_FOR: Duration = Duration::from_secs(600);
/// How many of a guest's calls are relayed at once.
const CONCURRENT_CALLS: u32 = 16;
/// How long a placement waits for a slot, at most.
const SLOT_WAIT: Duration = Duration::from_secs(5);
/// How often the failed outcome is offered to a server that does not answer.
const OUTCOME_ATTEMPTS: u32 = 4;

/// What a runner does that no other does: how it holds a workflow ready and
/// how it starts one guest. Everything else (registration, the placement
/// API, which tenants it serves, slots, the run channel and its credential)
/// is the [`Runs`] it is given to.
#[async_trait]
pub trait Launcher: Send + Sync + 'static {
    /// A workflow held ready to start: what [`Launcher::start`] takes.
    type Ready: Send + 'static;
    /// A started guest.
    type Guest: Guest;

    /// What this runner is, as it tells its servers.
    fn describe(&self) -> RunnerDescription;

    /// `work`'s workflow, ready to start now, if it is held: answered before
    /// a placement is, so it must not wait on anything slow.
    fn ready(&self, work: &Work<'_>) -> Option<Self::Ready>;

    /// `work`'s workflow fetched over `channel` if it is not held, checked
    /// and made ready. An error says why, for the run's failed outcome.
    async fn prepare(&self, work: &Work<'_>, channel: &RunChannel) -> Result<Self::Ready, String>;

    /// Starts one guest of `ready` for `spec`. Its workflow API calls are
    /// handed to `relay` ([`Relay::serve`]); nothing of the run channel or
    /// its credential is the guest's.
    async fn start(
        &self,
        ready: Self::Ready,
        spec: &RunSpec,
        relay: &Relay,
    ) -> std::io::Result<Self::Guest>;

    /// The tenants this runner serves changed: what it holds for a tenant it
    /// no longer serves may go. By default, nothing.
    fn tenants_changed(&self, _told: &Registered) {}
}

/// One started guest.
#[async_trait]
pub trait Guest: Send + 'static {
    /// Waits for it to end by itself, and says how. Dropped unfinished when
    /// the run is stopped or out of time, so it must be safe to cancel.
    async fn ended(&mut self) -> Ended;
    /// Ends it now and waits until it has.
    async fn kill(&mut self);
    /// What it wrote to its standard error, once it has ended: kept with
    /// the run's state for its server to read. By default, nothing.
    async fn output(&mut self) -> Bytes {
        Bytes::new()
    }
}

/// How a guest ended by itself: its state as the server is told it, and the
/// failed outcome to post for it when it posted none itself.
pub struct Ended {
    pub state: RunState,
    pub failure: Option<Failure>,
}

/// A workflow a run needs: `artifact` (a component's SHA-256) kept for
/// `tenant`, and what its guest needs beyond a run's usual.
#[derive(Clone, Copy, Debug)]
pub struct Work<'a> {
    pub tenant: &'a str,
    pub artifact: &'a str,
    /// The server's own guests' limits ([`crate::protocol::Place::limits`]):
    /// what a launcher that meters a guest or sizes its stack below them
    /// must give it. None for a tenant's run, or a prewarm.
    pub limits: GuestLimits,
}

/// Why a run was not placed.
#[derive(Debug)]
pub enum PlaceError {
    /// The spec is wrong.
    Invalid(String),
    /// Every slot stayed taken; the server offers the run again.
    Capacity,
    /// The tenant it works for is not one this runner serves now
    /// ([`crate::protocol::Registered::serves`]).
    NotServed(String),
    Internal(String),
}

struct Run {
    state: tokio::sync::watch::Sender<RunState>,
    stop: tokio::sync::Notify,
    /// Its guest's output, once it ended.
    output: Mutex<Bytes>,
}

/// The run channel of one run: the server's endpoint, with the launch's
/// credential.
struct Upstream {
    client: Client,
    /// `https://host:port`, and any path prefix, without a trailing slash.
    endpoint: String,
    authorization: http::HeaderValue,
    trace_id: Option<http::HeaderValue>,
    caps: Caps,
}

impl Upstream {
    fn new(identity: &Identity, spec: &RunSpec) -> Result<Self, String> {
        let trace_id = spec
            .run
            .trace_id
            .as_deref()
            .and_then(|trace| http::HeaderValue::from_str(trace).ok());
        Self::of_channel(identity, &spec.channel, trace_id)
    }

    fn of_channel(
        identity: &Identity,
        channel: &crate::protocol::Channel,
        trace_id: Option<http::HeaderValue>,
    ) -> Result<Self, String> {
        let endpoint = channel.endpoint.trim_end_matches('/').to_owned();
        let uri: http::Uri = endpoint
            .parse()
            .map_err(|_| "the run channel's endpoint is not a URL".to_owned())?;
        let host = uri.host().unwrap_or_default().to_owned();
        if uri.scheme_str() != Some("https") || host.is_empty() || uri.query().is_some() {
            return Err("the run channel's endpoint must be https://host[:port]".to_owned());
        }
        let trust = &channel.trust;
        let config = identity.client_config(&trust.ca_pem, trust.pin.as_deref())?;
        let bearer = Zeroizing::new(format!("Bearer {}", channel.credential));
        let mut authorization = http::HeaderValue::from_str(&bearer)
            .map_err(|_| "the credential is not a header value".to_owned())?;
        authorization.set_sensitive(true);
        Ok(Self {
            client: crate::tls::client(config, trust.server_name.as_deref().unwrap_or(&host))?,
            endpoint,
            authorization,
            trace_id,
            caps: Caps::default(),
        })
    }

    /// Sends one call to the run channel as this run.
    async fn call(
        &self,
        method: http::Method,
        path_and_query: &str,
        guest_headers: &http::HeaderMap,
        body: Bytes,
    ) -> Result<http::Response<RelayBody>, http::StatusCode> {
        let mut request = http::Request::builder()
            .method(method)
            .uri(format!("{}{path_and_query}", self.endpoint))
            .body(Full::new(body))
            .map_err(|_| http::StatusCode::BAD_REQUEST)?;
        for (name, value) in guest_headers {
            if !headers::is_stripped(name.as_str())
                && name != http::header::HOST
                && name != http::header::CONTENT_LENGTH
            {
                request.headers_mut().append(name.clone(), value.clone());
            }
        }
        request
            .headers_mut()
            .insert(http::header::AUTHORIZATION, self.authorization.clone());
        if let Some(trace_id) = &self.trace_id {
            request
                .headers_mut()
                .insert("runtara-trace-id", trace_id.clone());
        }
        let response = self
            .client
            .request(request)
            .await
            .map_err(|_| http::StatusCode::BAD_GATEWAY)?;
        let (mut parts, body) = response.into_parts();
        // Handed on as it arrives, capped as it passes: an answer that
        // streams reaches the run a piece at a time.
        let body = Limited::new(body, self.caps.response_body_bytes).boxed_unsync();
        parts.headers.remove(http::header::CONTENT_LENGTH);
        parts.headers.remove(http::header::TRANSFER_ENCODING);
        parts.headers.remove(http::header::CONNECTION);
        Ok(http::Response::from_parts(parts, body))
    }

    /// `path`, fetched from beside the run channel as this run.
    async fn fetch(&self, path: &str, what: &str) -> Result<Bytes, String> {
        let mut request = http::Request::builder()
            .method(http::Method::GET)
            .uri(format!("{}{path}", self.endpoint))
            .body(Full::new(Bytes::new()))
            .map_err(|error| error.to_string())?;
        request
            .headers_mut()
            .insert(http::header::AUTHORIZATION, self.authorization.clone());
        let response = self
            .client
            .request(request)
            .await
            .map_err(|_| "the server could not be reached".to_owned())?;
        if !response.status().is_success() {
            return Err(format!("the server answered {}", response.status()));
        }
        Limited::new(response.into_body(), MAX_ARTIFACT_BYTES)
            .collect()
            .await
            .map(|body| body.to_bytes())
            .map_err(|_| format!("{what} broke off or is too large"))
    }

    /// Posts the failed outcome of a run whose guest posted none. A server
    /// that refuses it (the run already ended there, or was fenced) is not
    /// asked again.
    async fn post_failed(&self, run: &RunIdentity, failure: &Failure) {
        let body = Bytes::from(
            json!({
                "code": failure.code,
                "message": failure.message,
                "category": failure.category,
                "severity": "error",
                "retryable": false,
                "attributes": {"source": "runtara-executor"},
            })
            .to_string(),
        );
        let mut request_headers = http::HeaderMap::new();
        request_headers.insert(headers::OUTCOME, http::HeaderValue::from_static("failed"));
        request_headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("application/json"),
        );
        if let Ok(key) = http::HeaderValue::from_str(&format!(
            "runtara-executor-outcome-{}-{}",
            run.execution, run.generation
        )) {
            request_headers.insert(headers::IDEMPOTENCY_KEY, key);
        }
        for attempt in 0..OUTCOME_ATTEMPTS {
            match self
                .call(
                    http::Method::POST,
                    "/v1/run/outcome",
                    &request_headers,
                    body.clone(),
                )
                .await
            {
                Ok(response)
                    if response.status().is_success() || response.status().is_client_error() =>
                {
                    return;
                }
                _ => tokio::time::sleep(Duration::from_secs(1 << attempt)).await,
            }
        }
        tracing::warn!(
            execution = %run.execution,
            "the server did not take the run's failed outcome"
        );
    }
}

/// A run's channel, as a launcher may use it: to fetch the run's workflow
/// as that run. The credential stays inside.
#[derive(Clone)]
pub struct RunChannel(Arc<Upstream>);

impl RunChannel {
    /// The component of the run's workflow, which is `digest`.
    pub async fn workflow(&self, digest: &str) -> Result<Bytes, String> {
        self.0
            .fetch(&format!("{ARTIFACTS_PATH}/{digest}"), "the workflow")
            .await
    }
}

/// What a runner posts for a run that posted nothing.
pub struct Failure {
    pub code: &'static str,
    pub message: String,
    pub category: &'static str,
}

impl Failure {
    /// A failure the server should not retry.
    pub fn permanent(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            category: "permanent",
        }
    }

    /// The run ran past its lifetime.
    pub fn lifetime() -> Self {
        Self {
            code: "LIFETIME_EXCEEDED",
            message: "the run ran past its lifetime".to_owned(),
            category: "timeout",
        }
    }
}

/// A body relayed to a run: as it arrives from the server, or the runner's
/// own.
type RelayBody =
    http_body_util::combinators::UnsyncBoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>;

fn answer(status: http::StatusCode) -> http::Response<RelayBody> {
    let mut response = http::Response::new(
        Full::default()
            .map_err(|never| match never {})
            .boxed_unsync(),
    );
    *response.status_mut() = status;
    response
}

/// Where one run's guest makes its workflow API calls: each connection the
/// launcher hands it is served as HTTP/2, and each call relayed to the run
/// channel with the launch's credential. Its connections end with the run.
#[derive(Clone)]
pub struct Relay {
    upstream: Arc<Upstream>,
    posted: Arc<AtomicBool>,
    serving: Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>,
}

impl Relay {
    fn new(upstream: Arc<Upstream>) -> Self {
        Self {
            upstream,
            posted: Arc::default(),
            serving: Arc::default(),
        }
    }

    /// Serves the guest's calls on `io`, until the run ends.
    pub fn serve<IO>(&self, io: IO)
    where
        IO: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let (upstream, posted) = (self.upstream.clone(), self.posted.clone());
        let task = tokio::spawn(async move {
            let service = hyper::service::service_fn(move |request| {
                relay(request, upstream.clone(), posted.clone())
            });
            let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                .max_concurrent_streams(CONCURRENT_CALLS)
                .serve_connection(TokioIo::new(io), service)
                .await;
        });
        self.serving
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(task);
    }

    /// Whether the guest posted its outcome.
    fn posted(&self) -> bool {
        self.posted.load(Ordering::Acquire)
    }

    fn close(&self) {
        for task in self
            .serving
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain(..)
        {
            task.abort();
        }
    }
}

/// One call of the guest's, relayed.
async fn relay(
    request: http::Request<Incoming>,
    upstream: Arc<Upstream>,
    posted: Arc<AtomicBool>,
) -> Result<http::Response<RelayBody>, Infallible> {
    let (parts, body) = request.into_parts();
    let path_and_query = parts
        .uri
        .path_and_query()
        .map(|path| path.as_str().to_owned())
        .unwrap_or_default();
    // Only the workflow API is behind the run channel.
    if !path_and_query.starts_with("/v1/") {
        return Ok(answer(http::StatusCode::NOT_FOUND));
    }
    let Ok(body) = Limited::new(body, upstream.caps.request_body_bytes)
        .collect()
        .await
    else {
        return Ok(answer(http::StatusCode::PAYLOAD_TOO_LARGE));
    };
    let outcome = parts.method == http::Method::POST && parts.uri.path() == "/v1/run/outcome";
    match upstream
        .call(
            parts.method,
            &path_and_query,
            &parts.headers,
            body.to_bytes(),
        )
        .await
    {
        Ok(response) => {
            if outcome && response.status().is_success() {
                posted.store(true, Ordering::Release);
            }
            Ok(response)
        }
        Err(status) => Ok(answer(status)),
    }
}

/// What a server is told of the runs here, and what it says back.
pub trait Held: Send + Sync {
    /// Runs in flight.
    fn running(&self) -> usize;
    /// The server says which tenants this runner serves now.
    fn serve(&self, told: &Registered);
}

/// Every run a runner holds.
pub struct Runs<L: Launcher> {
    runs: Mutex<HashMap<String, Arc<Run>>>,
    /// The tenants the server last said this runner serves: none until it
    /// has answered once, so nothing is taken on a guess.
    served: Mutex<Option<Registered>>,
    /// Woken once the server has said which tenants this runner serves.
    told_now: tokio::sync::Notify,
    slots: Arc<tokio::sync::Semaphore>,
    identity: Arc<Identity>,
    launcher: Arc<L>,
}

impl<L: Launcher> Runs<L> {
    pub fn new(launcher: L, identity: Arc<Identity>, max_runs: usize) -> Arc<Self> {
        Arc::new(Self {
            runs: Mutex::default(),
            served: Mutex::default(),
            told_now: tokio::sync::Notify::new(),
            slots: Arc::new(tokio::sync::Semaphore::new(max_runs)),
            identity,
            launcher: Arc::new(launcher),
        })
    }

    /// The launcher this starts guests with.
    pub fn launcher(&self) -> &L {
        &self.launcher
    }

    fn get(&self, run: &str) -> Option<Arc<Run>> {
        self.runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(run)
            .cloned()
    }

    /// The server says which tenants this runner serves now. Runs it holds
    /// go on whatever it says; only what it is asked next is held to it.
    pub fn serve(&self, told: &Registered) {
        let mut served = self
            .served
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let changed = served.as_ref().is_none_or(|served| {
            served.tenants != told.tenants || served.except_tenants != told.except_tenants
        });
        if changed {
            tracing::info!(
                tenants = ?told.tenants,
                except = ?told.except_tenants,
                "the tenants this runner serves changed"
            );
            *served = Some(told.clone());
            drop(served);
            self.launcher.tenants_changed(told);
        }
        self.told_now.notify_waiters();
    }

    /// Waits, at most [`TOLD_WAIT`], for the server to say which tenants this
    /// runner serves, if it has not yet. A server records a runner as soon as
    /// it says it is here, and can place a run on it before the runner has
    /// read the answer that tells it its tenants.
    async fn until_told(&self) {
        let deadline = tokio::time::Instant::now() + TOLD_WAIT;
        loop {
            let notified = self.told_now.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.told() {
                return;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return;
            }
        }
    }

    /// Whether a server has said which tenants this runner serves.
    pub fn told(&self) -> bool {
        self.served
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }

    /// Whether this runner serves `tenant` now: never before a server has
    /// said.
    pub fn serves(&self, tenant: &str) -> bool {
        self.served
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .is_some_and(|served| served.serves(tenant))
    }

    /// Runs in flight.
    pub fn running(&self) -> usize {
        self.runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .filter(|run| *run.state.borrow() == RunState::Running)
            .count()
    }

    /// Holds `prewarm`'s workflow ahead of its first run: fetched over its
    /// channel and made ready, in the background, as a placed run's would
    /// be. Takes no run slot.
    pub fn prewarm(self: &Arc<Self>, prewarm: crate::protocol::Prewarm) -> Result<(), PlaceError> {
        let crate::protocol::Prewarm {
            tenant,
            artifact,
            channel,
        } = prewarm;
        if !valid_tenant(&tenant) || !valid_digest(&artifact) {
            return Err(PlaceError::Invalid(
                "not a tenant and a workflow's SHA-256".to_owned(),
            ));
        }
        if !self.serves(&tenant) {
            return Err(PlaceError::NotServed(tenant));
        }
        let work = Work {
            tenant: &tenant,
            artifact: &artifact,
            limits: GuestLimits::default(),
        };
        if self.launcher.ready(&work).is_some() {
            return Ok(());
        }
        let channel = RunChannel(Arc::new(
            Upstream::of_channel(&self.identity, &channel, None).map_err(PlaceError::Invalid)?,
        ));
        let runs = self.clone();
        tokio::spawn(async move {
            let work = Work {
                tenant: &tenant,
                artifact: &artifact,
                limits: GuestLimits::default(),
            };
            match runs.launcher.prepare(&work, &channel).await {
                Ok(_) => tracing::info!(%tenant, %artifact, "prewarmed a workflow"),
                Err(error) => {
                    tracing::warn!(%tenant, %artifact, %error, "prewarming a workflow failed")
                }
            }
        });
        Ok(())
    }

    /// Starts a run; its id. A run whose workflow is not held here is placed
    /// all the same: its workflow is fetched and made ready before its guest
    /// starts, and a workflow that cannot be had ends the run as failed.
    pub async fn place(self: &Arc<Self>, place: Place) -> Result<String, PlaceError> {
        let Place {
            tenant,
            artifact,
            spec,
            slot_wait_ms,
            // A runner keeps every tenant's runs apart already: a guest kept
            // under another tenant runs as that one, whose work it does.
            // Whether it is here to serve that tenant at all is asked first.
            for_tenant,
            // What a launcher that meters or sizes below them needs; one
            // that gives every guest more has nothing to do.
            limits,
        } = place;
        let limits = limits.unwrap_or_default();
        let works_for = for_tenant.as_deref().unwrap_or(&tenant);
        if !self.told() {
            self.until_told().await;
        }
        if !self.serves(works_for) {
            return Err(PlaceError::NotServed(works_for.to_owned()));
        }
        if spec.protocol != RUN_PROTOCOL {
            return Err(PlaceError::Invalid(format!(
                "run protocol {} is not {RUN_PROTOCOL}",
                spec.protocol
            )));
        }
        if !(1..=86_400).contains(&spec.lifetime_seconds) {
            return Err(PlaceError::Invalid(
                "lifetime_seconds is out of range".to_owned(),
            ));
        }
        if !valid_tenant(&tenant) || !valid_digest(&artifact) {
            return Err(PlaceError::Invalid(
                "not a tenant and a workflow's SHA-256".to_owned(),
            ));
        }
        let upstream = Arc::new(Upstream::new(&self.identity, &spec).map_err(PlaceError::Invalid)?);
        // A burst a little over capacity waits its turn here: runs are
        // short, and a refusal costs the server a recovery. Only a runner
        // that stays full refuses, or one whose server has another to try.
        let wait =
            slot_wait_ms.map_or(SLOT_WAIT, |wait| Duration::from_millis(wait).min(SLOT_WAIT));
        let slot = tokio::time::timeout(wait, self.slots.clone().acquire_owned())
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(|| {
                tracing::warn!(
                    execution = %spec.run.execution,
                    "every run slot stayed taken; refusing a run for now"
                );
                PlaceError::Capacity
            })?;

        // Held already: its guest starts before the run is answered for.
        let relay = Relay::new(upstream.clone());
        let work = Work {
            tenant: &tenant,
            artifact: &artifact,
            limits,
        };
        let started = match self.launcher.ready(&work) {
            Some(ready) => Some(
                self.launcher
                    .start(ready, &spec, &relay)
                    .await
                    .map_err(|error| PlaceError::Internal(error.to_string()))?,
            ),
            None => None,
        };

        let id = uuid::Uuid::new_v4().simple().to_string();
        let run = Arc::new(Run {
            state: tokio::sync::watch::Sender::new(RunState::Running),
            stop: tokio::sync::Notify::new(),
            output: Mutex::default(),
        });
        self.runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id.clone(), run.clone());
        tracing::info!(
            run = %id,
            execution = %spec.run.execution,
            %tenant,
            fetching = started.is_none(),
            "run placed"
        );
        let runs = Arc::clone(self);
        let supervised = id.clone();
        tokio::spawn(async move {
            let state = runs
                .see_through(
                    &supervised,
                    &run,
                    started,
                    &tenant,
                    &artifact,
                    limits,
                    upstream,
                    relay,
                    &spec,
                )
                .await;
            tracing::info!(run = %supervised, execution = %spec.run.execution, ?state, "run ended");
            run.state.send_replace(state);
            drop(slot);
            tokio::time::sleep(KEPT_FOR).await;
            runs.runs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&supervised);
        });
        Ok(id)
    }

    /// Sees a placed run to its end: its workflow fetched if it was not
    /// held, its guest started and supervised. What became of it.
    #[allow(clippy::too_many_arguments)]
    async fn see_through(
        &self,
        id: &str,
        run: &Run,
        started: Option<L::Guest>,
        tenant: &str,
        artifact: &str,
        limits: GuestLimits,
        upstream: Arc<Upstream>,
        relay: Relay,
        spec: &RunSpec,
    ) -> RunState {
        let started =
            match started {
                Some(started) => Ok(started),
                None => {
                    let work = Work {
                        tenant,
                        artifact,
                        limits,
                    };
                    let channel = RunChannel(upstream.clone());
                    let prepared = tokio::select! {
                        prepared = self.launcher.prepare(&work, &channel) => prepared,
                        // The server asked: it does not wait for an outcome.
                        _ = run.stop.notified() => {
                            return RunState::Failed { reason: "stopped".to_owned() };
                        }
                    };
                    match prepared {
                        Ok(ready) => self.launcher.start(ready, spec, &relay).await.map_err(
                            |error| {
                                tracing::error!(run = %id, %error, "starting a run's guest failed");
                                "the run could not be started".to_owned()
                            },
                        ),
                        Err(why) => Err(why),
                    }
                }
            };
        match started {
            Ok(guest) => {
                let lifetime = Duration::from_secs(spec.lifetime_seconds);
                supervise(run, guest, &upstream, &relay, &spec.run, lifetime).await
            }
            Err(reason) => {
                upstream
                    .post_failed(
                        &spec.run,
                        &Failure::permanent("LAUNCH_FAILED", reason.clone()),
                    )
                    .await;
                RunState::Failed { reason }
            }
        }
    }

    /// Stops a run; whether there is one.
    pub fn stop(&self, run: &str) -> bool {
        self.get(run).map(|run| run.stop.notify_one()).is_some()
    }

    /// A run's guest output from byte `from` on, once it has ended; `None`
    /// for a run not held, or one still running.
    pub fn output(&self, run: &str, from: usize) -> Option<Bytes> {
        let run = self.get(run)?;
        if *run.state.borrow() == RunState::Running {
            return None;
        }
        let output = run
            .output
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        Some(output.slice(from.min(output.len())..))
    }

    /// A run's state, after waiting up to `wait` for it to end.
    pub async fn state(&self, run: &str, wait: Duration) -> Option<RunState> {
        let run = self.get(run)?;
        let mut state = run.state.subscribe();
        let _ =
            tokio::time::timeout(wait, state.wait_for(|state| *state != RunState::Running)).await;
        let state = state.borrow().clone();
        Some(state)
    }
}

impl<L: Launcher> Held for Runs<L> {
    fn running(&self) -> usize {
        Runs::running(self)
    }
    fn serve(&self, told: &Registered) {
        Runs::serve(self, told)
    }
}

/// Sees one run's guest to its end; what became of it.
async fn supervise<G: Guest>(
    run: &Run,
    mut guest: G,
    upstream: &Upstream,
    relay: &Relay,
    identity: &RunIdentity,
    lifetime: Duration,
) -> RunState {
    enum End {
        Ended(Ended),
        Stopped,
        Lifetime,
    }
    let end = tokio::select! {
        ended = guest.ended() => End::Ended(ended),
        _ = run.stop.notified() => End::Stopped,
        _ = tokio::time::sleep(lifetime + LIFETIME_GRACE) => End::Lifetime,
    };
    if !matches!(end, End::Ended(_)) {
        guest.kill().await;
    }
    relay.close();
    *run.output
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = guest.output().await;
    let (state, failure) = match end {
        // The server asked: it does not wait for an outcome.
        End::Stopped => (
            RunState::Failed {
                reason: "stopped".to_owned(),
            },
            None,
        ),
        End::Lifetime => (
            RunState::Failed {
                reason: "ran past its lifetime".to_owned(),
            },
            Some(Failure::lifetime()),
        ),
        End::Ended(Ended { state, failure }) => (state, failure),
    };
    if let (false, Some(failure)) = (relay.posted(), failure) {
        upstream.post_failed(identity, &failure).await;
    }
    state
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Nothing;

    struct NoGuest;

    #[async_trait::async_trait]
    impl Guest for NoGuest {
        async fn ended(&mut self) -> Ended {
            unreachable!()
        }
        async fn kill(&mut self) {}
    }

    #[async_trait::async_trait]
    impl Launcher for Nothing {
        type Ready = ();
        type Guest = NoGuest;
        fn describe(&self) -> RunnerDescription {
            unreachable!()
        }
        fn ready(&self, _work: &Work<'_>) -> Option<()> {
            None
        }
        async fn prepare(&self, _work: &Work<'_>, _channel: &RunChannel) -> Result<(), String> {
            Err("not here".into())
        }
        async fn start(&self, _: (), _: &RunSpec, _: &Relay) -> std::io::Result<NoGuest> {
            Err(std::io::Error::other("not here"))
        }
    }

    fn runs() -> Arc<Runs<Nothing>> {
        let (_, executor) = crate::pki::issue().unwrap();
        let identity = Identity::from_pem(
            executor.ca_pem,
            executor.certificate_pem.as_bytes(),
            executor.key_pem.as_bytes(),
        )
        .unwrap();
        Runs::new(Nothing, Arc::new(identity), 1)
    }

    fn told(tenants: Option<Vec<String>>) -> Registered {
        serde_json::from_value(
            serde_json::json!({"heartbeat_ms": 1000, "away_after_ms": 3000, "tenants": tenants}),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn a_runner_waits_to_be_told_its_tenants_before_refusing_a_run() {
        let runs = runs();
        // Not told yet: a run waits, and is let through once told.
        let waiting = {
            let runs = runs.clone();
            tokio::spawn(async move {
                runs.until_told().await;
                runs.serves("tenant-a")
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiting.is_finished());
        runs.serve(&told(None));
        assert!(waiting.await.unwrap());
        // Told, it does not wait.
        tokio::time::timeout(Duration::from_millis(10), runs.until_told())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_runner_never_told_refuses_after_its_wait() {
        let runs = runs();
        runs.until_told().await;
        assert!(!runs.told());
        assert!(!runs.serves("tenant-a"));
    }
}

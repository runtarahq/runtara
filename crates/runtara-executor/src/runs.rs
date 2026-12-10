// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runs: each is a `runtara-run` process and the task here that supervises
//! it.
//!
//! A run whose workflow this executor does not hold has it fetched first,
//! from the server that placed the run and as that run
//! ([`crate::artifacts::Artifacts::ensure`]).
//!
//! The process holds the guest and nothing else. Its workflow API calls come
//! out of it over a socket pair, and this task relays each to the server's
//! run channel, where it adds what the process never sees: the launch's
//! credential. When the process ends without the guest having posted an
//! outcome (it trapped, was killed, ran out of time), this task posts the
//! failed one, so the server always learns how a run ended from the run.

use std::collections::HashMap;
use std::convert::Infallible;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper_util::rt::{TokioExecutor, TokioIo};
use runtara_workflow_api::{Caps, headers};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zeroize::Zeroizing;

use crate::artifacts::{Artifacts, Runner, StageError};
use crate::protocol::{
    ARTIFACTS_PATH, MAX_ARTIFACT_BYTES, Place, RUN_PROTOCOL, RunIdentity, RunSpec, RunState,
    STDLIB_PATH, valid_digest, valid_tenant,
};
use crate::tls::{Client, Identity};

/// How long past its lifetime a run's process is left to end by itself.
const LIFETIME_GRACE: Duration = Duration::from_secs(5);
/// How long an ended run's state is kept for the server to read.
const KEPT_FOR: Duration = Duration::from_secs(600);
/// How much of a process's report and of its output is read.
const MAX_REPORT_BYTES: u64 = 64 * 1024;
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
/// Workflow API calls one run has in flight.
const CONCURRENT_CALLS: u32 = 16;
/// How long a run waits for a slot before it is refused for now.
const SLOT_WAIT: Duration = Duration::from_secs(5);
/// How often the failed outcome is offered to a server that does not answer.
const OUTCOME_ATTEMPTS: u32 = 4;

/// Why a run was not placed.
#[derive(Debug)]
pub enum PlaceError {
    /// The spec is wrong.
    Invalid(String),
    /// Every slot stayed taken; the server offers the run again.
    Capacity,
    /// The tenant it works for is not one this executor serves now
    /// ([`crate::protocol::Registered::serves`]).
    NotServed(String),
    Internal(String),
}

struct Run {
    state: tokio::sync::watch::Sender<RunState>,
    stop: tokio::sync::Notify,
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

    /// The component of this run's workflow, which is `digest`: fetched from
    /// beside the run channel, as this run.
    async fn workflow(&self, digest: &str) -> Result<Bytes, String> {
        let mut request = http::Request::builder()
            .method(http::Method::GET)
            .uri(format!("{}{ARTIFACTS_PATH}/{digest}", self.endpoint))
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
            .map_err(|_| "the workflow broke off or is too large".to_owned())
    }

    /// The pinned workflow stdlib `digest`, fetched beside the run channel as this run.
    async fn stdlib(&self, digest: &str) -> Result<Bytes, String> {
        let mut request = http::Request::builder()
            .method(http::Method::GET)
            .uri(format!("{}{STDLIB_PATH}/{digest}", self.endpoint))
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
            .map_err(|_| "the workflow stdlib broke off or is too large".to_owned())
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

/// What the executor posts for a run that posted nothing.
struct Failure {
    code: &'static str,
    message: String,
    category: &'static str,
}

impl Failure {
    fn permanent(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            category: "permanent",
        }
    }
}

/// A body relayed to a run: as it arrives from the server, or the executor's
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

async fn read_capped(reader: Option<impl tokio::io::AsyncRead + Unpin>, limit: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Some(reader) = reader {
        let mut reader = reader.take(limit);
        let _ = reader.read_to_end(&mut bytes).await;
        // Past the limit, read on and keep nothing: a process blocked on a
        // full pipe would never end.
        let mut reader = reader.into_inner();
        let mut discard = [0u8; 8192];
        while matches!(reader.read(&mut discard).await, Ok(read) if read > 0) {}
    }
    bytes
}

/// Every run this executor holds.
pub struct Runs {
    runs: Mutex<HashMap<String, Arc<Run>>>,
    /// The tenants the server last said this executor serves: none until
    /// it has answered once, so nothing is taken on a guess.
    served: Mutex<Option<crate::protocol::Registered>>,
    slots: Arc<tokio::sync::Semaphore>,
    artifacts: Arc<Artifacts>,
    identity: Arc<Identity>,
    runner: Runner,
}

impl Runs {
    pub fn new(
        artifacts: Arc<Artifacts>,
        identity: Arc<Identity>,
        runner: Runner,
        max_runs: usize,
    ) -> Arc<Self> {
        Arc::new(Self {
            runs: Mutex::default(),
            served: Mutex::default(),
            slots: Arc::new(tokio::sync::Semaphore::new(max_runs)),
            artifacts,
            identity,
            runner,
        })
    }

    fn get(&self, run: &str) -> Option<Arc<Run>> {
        self.runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(run)
            .cloned()
    }

    /// The server says which tenants this executor serves now. Runs it
    /// holds go on whatever it says; only what it is asked next is held to
    /// it.
    pub fn serve(&self, told: &crate::protocol::Registered) {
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
                "the tenants this executor serves changed"
            );
            *served = Some(told.clone());
        }
    }

    /// Whether a server has said which tenants this executor serves.
    pub fn told(&self) -> bool {
        self.served
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }

    /// Whether this executor serves `tenant` now: never before a server
    /// has said.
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

    /// Starts a run; its id. A run whose workflow is not held here is placed
    /// all the same: its workflow is fetched and compiled before its process
    /// starts, and a workflow that cannot be had ends the run as failed.
    /// Holds `prewarm`'s workflow ahead of its first run: fetched over its
    /// channel and compiled, in the background, as a placed run's would be.
    /// Takes no run slot.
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
        if self.artifacts.has(&tenant, &artifact) {
            return Ok(());
        }
        let upstream =
            Upstream::of_channel(&self.identity, &channel, None).map_err(PlaceError::Invalid)?;
        let runs = self.clone();
        tokio::spawn(async move {
            match runs
                .artifacts
                .ensure(&tenant, &artifact, || upstream.workflow(&artifact))
                .await
            {
                Ok(()) => tracing::info!(%tenant, %artifact, "prewarmed a workflow"),
                Err(error) => {
                    tracing::warn!(%tenant, %artifact, ?error, "prewarming a workflow failed")
                }
            }
        });
        Ok(())
    }

    pub async fn place(self: &Arc<Self>, place: Place) -> Result<String, PlaceError> {
        let Place {
            tenant,
            artifact,
            spec,
            slot_wait_ms,
            // This executor keeps every tenant's runs apart already: a guest
            // kept under another tenant runs as that one, whose work it does.
            // Whether it is here to serve that tenant at all is asked first.
            for_tenant,
            // `runtara-run` gives every guest a 2 MiB stack and meters no
            // instructions: more than any limit asks today.
            limits: _,
        } = place;
        let works_for = for_tenant.as_deref().unwrap_or(&tenant);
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
        if let Some(stdlib_digest) = spec.stdlib.as_deref()
            && !valid_digest(stdlib_digest)
        {
            return Err(PlaceError::Invalid(
                "spec.stdlib is not a workflow stdlib SHA-256".to_owned(),
            ));
        }
        let upstream = Arc::new(Upstream::new(&self.identity, &spec).map_err(PlaceError::Invalid)?);
        // A burst a little over capacity waits its turn here: runs are
        // short, and a refusal costs the server a recovery. Only an executor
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

        // Held already: its process starts before the run is answered for.
        let started = match (
            self.artifacts.open(&tenant, &artifact),
            spec.stdlib.as_deref(),
        ) {
            (Some(compiled), None) => Some(
                self.start(compiled, None, &spec)
                    .await
                    .map_err(|error| PlaceError::Internal(error.to_string()))?,
            ),
            (Some(compiled), Some(stdlib_digest)) => {
                match self.artifacts.open_stdlib(stdlib_digest) {
                    Some(stdlib) => Some(
                        self.start(compiled, Some(stdlib), &spec)
                            .await
                            .map_err(|error| PlaceError::Internal(error.to_string()))?,
                    ),
                    None => None,
                }
            }
            (None, _) => None,
        };

        let id = uuid::Uuid::new_v4().simple().to_string();
        let run = Arc::new(Run {
            state: tokio::sync::watch::Sender::new(RunState::Running),
            stop: tokio::sync::Notify::new(),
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
                    upstream,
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

    /// Starts a run's process on `compiled` (and optional precompiled workflow
    /// stdlib on descriptor 5); returns the process and this side of its socket pair.
    async fn start(
        &self,
        compiled: std::fs::File,
        stdlib: Option<std::fs::File>,
        spec: &RunSpec,
    ) -> std::io::Result<(tokio::process::Child, tokio::net::UnixStream)> {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
        ours.set_nonblocking(true)?;
        let ours = tokio::net::UnixStream::from_std(ours)?;
        let has_linked_stdlib = stdlib.is_some();
        let mut child = self
            .runner
            .command_with_stdlib(
                "run",
                compiled.into(),
                theirs.into(),
                stdlib.map(Into::into),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        // What the process is told: the guest's limits, and nothing of where
        // its calls go or as whom.
        let told = json!({
            "wasm_memory_bytes": spec.wasm_memory_bytes,
            "lifetime_seconds": spec.lifetime_seconds,
            "env": spec.env,
            "has_linked_stdlib": has_linked_stdlib,
        });
        let mut told = told;
        if let Some(dry_run) = spec.dry_run {
            told["dry_run"] = json!({ "seed": dry_run.seed });
        }
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(told.to_string().as_bytes()).await?;
        }
        Ok((child, ours))
    }

    /// The compiled workflow (and optional compiled stdlib) of a run that was
    /// placed without it: fetched as the run, checked and compiled.
    async fn fetched(
        &self,
        tenant: &str,
        artifact: &str,
        stdlib_digest: Option<&str>,
        upstream: &Upstream,
    ) -> Result<(std::fs::File, Option<std::fs::File>), String> {
        let held = self
            .artifacts
            .ensure(tenant, artifact, || upstream.workflow(artifact))
            .await;
        let compiled = match held {
            Ok(()) => self
                .artifacts
                .open(tenant, artifact)
                .ok_or_else(|| "the executor could not prepare the workflow".to_owned()),
            Err(StageError::Fetch(why)) => Err(format!("the workflow could not be fetched: {why}")),
            Err(StageError::Invalid(why)) => Err(format!("the workflow is not usable: {why}")),
            Err(StageError::Compile(why)) => Err(format!("the workflow was refused: {why}")),
            Err(StageError::Internal(message)) => {
                tracing::error!(%tenant, digest = %artifact, %message, "preparing a workflow failed");
                Err("the executor could not prepare the workflow".to_owned())
            }
        }?;
        let stdlib = match stdlib_digest {
            None => None,
            Some(digest) => {
                let held_stdlib = self
                    .artifacts
                    .ensure_stdlib(digest, || upstream.stdlib(digest))
                    .await;
                let file = match held_stdlib {
                    Ok(()) => self.artifacts.open_stdlib(digest).ok_or_else(|| {
                        "the executor could not prepare the workflow stdlib".to_owned()
                    }),
                    Err(StageError::Fetch(why)) => {
                        Err(format!("the workflow stdlib could not be fetched: {why}"))
                    }
                    Err(StageError::Invalid(why)) => {
                        Err(format!("the workflow stdlib is not usable: {why}"))
                    }
                    Err(StageError::Compile(why)) => {
                        Err(format!("the workflow stdlib was refused: {why}"))
                    }
                    Err(StageError::Internal(message)) => {
                        tracing::error!(digest = %digest, %message, "preparing workflow stdlib failed");
                        Err("the executor could not prepare the workflow stdlib".to_owned())
                    }
                }?;
                Some(file)
            }
        };
        Ok((compiled, stdlib))
    }

    /// Sees a placed run to its end: its workflow fetched if it was not
    /// held, its process started and supervised. What became of it.
    #[allow(clippy::too_many_arguments)]
    async fn see_through(
        &self,
        id: &str,
        run: &Run,
        started: Option<(tokio::process::Child, tokio::net::UnixStream)>,
        tenant: &str,
        artifact: &str,
        upstream: Arc<Upstream>,
        spec: &RunSpec,
    ) -> RunState {
        let started = match started {
            Some(started) => Ok(started),
            None => {
                let fetched = tokio::select! {
                    fetched = self.fetched(tenant, artifact, spec.stdlib.as_deref(), &upstream) => fetched,
                    // The server asked: it does not wait for an outcome.
                    _ = run.stop.notified() => {
                        return RunState::Failed { reason: "stopped".to_owned() };
                    }
                };
                match fetched {
                    Ok((compiled, stdlib)) => {
                        self.start(compiled, stdlib, spec).await.map_err(|error| {
                            tracing::error!(run = %id, %error, "starting a run's process failed");
                            "the run could not be started".to_owned()
                        })
                    }
                    Err(why) => Err(why),
                }
            }
        };
        match started {
            Ok((child, socket)) => {
                let lifetime = Duration::from_secs(spec.lifetime_seconds);
                supervise(id, run, child, socket, upstream, &spec.run, lifetime).await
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

/// Sees one run's process to its end; what became of it.
async fn supervise(
    id: &str,
    run: &Run,
    mut child: tokio::process::Child,
    socket: tokio::net::UnixStream,
    upstream: Arc<Upstream>,
    identity: &RunIdentity,
    lifetime: Duration,
) -> RunState {
    let posted = Arc::new(AtomicBool::new(false));
    let serving = {
        let (upstream, posted) = (upstream.clone(), posted.clone());
        tokio::spawn(async move {
            let service = hyper::service::service_fn(move |request| {
                relay(request, upstream.clone(), posted.clone())
            });
            let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                .max_concurrent_streams(CONCURRENT_CALLS)
                .serve_connection(TokioIo::new(socket), service)
                .await;
        })
    };
    let report = tokio::spawn(read_capped(child.stdout.take(), MAX_REPORT_BYTES));
    let output = tokio::spawn(read_capped(child.stderr.take(), MAX_OUTPUT_BYTES as u64));

    enum End {
        Exited(std::io::Result<std::process::ExitStatus>),
        Stopped,
        Lifetime,
    }
    let end = tokio::select! {
        status = child.wait() => End::Exited(status),
        _ = run.stop.notified() => End::Stopped,
        _ = tokio::time::sleep(lifetime + LIFETIME_GRACE) => End::Lifetime,
    };
    if !matches!(end, End::Exited(_)) {
        let _ = child.start_kill();
        let _ = child.wait().await;
    }
    serving.abort();
    let report: Value = String::from_utf8_lossy(&report.await.unwrap_or_default())
        .lines()
        .last()
        .and_then(|line| serde_json::from_str(line).ok())
        .unwrap_or(Value::Null);
    let output = output.await.unwrap_or_default();
    if !output.is_empty() {
        tracing::debug!(run = %id, output = %String::from_utf8_lossy(&output), "run output");
    }
    let posted = posted.load(Ordering::Acquire);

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
            Some(Failure {
                code: "LIFETIME_EXCEEDED",
                message: "the run ran past its lifetime".to_owned(),
                category: "timeout",
            }),
        ),
        End::Exited(Err(error)) => (
            RunState::Failed {
                reason: format!("waiting for the process failed: {error}"),
            },
            Some(Failure::permanent(
                "GUEST_KILLED",
                "the run's process was lost",
            )),
        ),
        End::Exited(Ok(status)) => match status.code() {
            Some(code) => {
                let reason = report["reason"].as_str().unwrap_or_default();
                let failure = match (code, report["ended"].as_str()) {
                    (_, Some("timeout")) => Failure {
                        code: "LIFETIME_EXCEEDED",
                        message: "the run ran past its lifetime".to_owned(),
                        category: "timeout",
                    },
                    (_, Some("trapped")) => {
                        Failure::permanent("GUEST_FAILED", format!("the run trapped: {reason}"))
                    }
                    (_, Some("returned" | "failed")) => {
                        Failure::permanent("NO_OUTCOME", "the run ended without posting an outcome")
                    }
                    (2, _) => Failure::permanent("LAUNCH_FAILED", "the run could not be started"),
                    _ => Failure::permanent(
                        "GUEST_FAILED",
                        format!("the run's process exited with {code}"),
                    ),
                };
                if code == 2 {
                    tracing::error!(
                        run = %id,
                        output = %String::from_utf8_lossy(&output),
                        "the runner refused to start a run"
                    );
                }
                (
                    RunState::Exited {
                        code: i64::from(code),
                    },
                    Some(failure),
                )
            }
            None => {
                use std::os::unix::process::ExitStatusExt;
                let signal = status.signal().unwrap_or_default();
                (
                    RunState::Failed {
                        reason: format!("killed by signal {signal}"),
                    },
                    Some(Failure::permanent(
                        "GUEST_KILLED",
                        format!("the run's process was killed by signal {signal}"),
                    )),
                )
            }
        },
    };
    if let (false, Some(failure)) = (posted, failure) {
        upstream.post_failed(identity, &failure).await;
    }
    state
}

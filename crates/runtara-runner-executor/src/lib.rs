// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The server's side of an executor (`runtara-executor`): runtara's
//! provider-neutral runner ([`ProviderRunner`]) with an executor as its
//! provider.
//!
//! No workflow runs in the server's process.
//! Each launch is placed with one of the executors that told this server
//! they are here ([`registry`]) and serve its tenant: the one with the most
//! room, and the next if that one is full or cannot be reached. Which
//! executors serve which tenants is the server's placement groups
//! (`RUNTARA_PLACEMENT_GROUPS`); without any, every executor serves every
//! tenant. The executor fetches the launch's
//! workflow from the run channel's listener if it does not hold it; the
//! guest reaches the workflow API over the run channel this process serves,
//! each call carrying the credential minted for its launch; and the run ends
//! on the outcome it posts. The executor says when a run's process ended
//! without one, and a run whose executor is gone or cannot be reached is
//! handed to recovery.
//!
//! Both connections are mutual TLS between the server's and the executor's
//! certificates (`runtara-executor init-pki`): this process accepts on its
//! run channel only the executor's, and places runs only with it.

pub mod registry;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::Router;
use axum::extract::Path;
use axum::response::IntoResponse;
use axum::routing::get;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use runtara_component_host::api_launches::ApiLaunches;
use runtara_environment::runner::{
    LaunchOptions, LaunchWorkflows, Provider, ProviderEnd, ProviderRunner, RunChannel,
    RunChannelCa, Runner, RunnerFactory, WarmCompilers, WarmSettings,
};
use runtara_executor::protocol::{
    ARTIFACTS_PATH, EXECUTOR_NAME, Placed, Refusal, RunState, SERVER_NAME, TENANT_NOT_SERVED,
    valid_digest, valid_tenant,
};
use runtara_executor::tls::{self, Identity};

use crate::registry::{Executor, PlacementGroup, PlacementGroups, Registry};
use runtara_workflow_api::Binding;
use serde_json::{Value, json};
use sha2::Digest;

/// A guest's memory when its launch names none: what a local run gets
/// (`runtara-component-host`'s `DEFAULT_GUEST_MEMORY_MAX_BYTES`).
const DEFAULT_MEMORY_BYTES: u64 = 1024 * 1024 * 1024;
/// An executor unreachable this long has lost its runs: runtara recovers
/// them.
const LOST_AFTER: Duration = Duration::from_secs(30);
/// How long one call to an executor about a run may take: a status call is
/// held open for up to 30 seconds.
const CALL_TIMEOUT: Duration = Duration::from_secs(40);
/// How long placing a run may take: an executor answers at once, or waits
/// up to 5 seconds for a slot.
const PLACE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long an executor that was full is offered no run.
const FULL_FOR: Duration = Duration::from_secs(2);
/// How long an executor that could not be reached is offered no run.
const UNREACHABLE_FOR: Duration = Duration::from_secs(5);

/// How executors reach the server. Which executors there are is not
/// configured: they say so ([`registry`]).
#[derive(Clone, Debug)]
pub struct Config {
    /// `ca.pem`, `tls.pem` and `tls.key`: the server's certificate
    /// (`RUNTARA_EXECUTOR_TLS_DIR`).
    pub tls_dir: PathBuf,
    /// Where the run channel listens (`RUNTARA_RUN_CHANNEL_LISTEN`).
    pub run_channel_listen: SocketAddr,
    /// `https://host:port` at which executors reach it
    /// (`RUNTARA_RUN_CHANNEL_ENDPOINT`).
    pub run_channel_endpoint: String,
    /// Runs being placed at once (`RUNTARA_EXECUTOR_RUNNER_LIMIT`). What runs
    /// at once is the executors' capacity and the tenants' limits.
    pub runner_limit: usize,
    /// A second listener for runs that call the server themselves, with
    /// their launch's credential and no client certificate
    /// (`RUNTARA_RUN_CHANNEL_GUEST_LISTEN`): an executor that starts its
    /// runs on other hosts, which reach the server directly rather than
    /// through it. It serves the workflow API for runs and the fetch of a
    /// launch's workflow, each answered only to that launch's credential, and
    /// not executors' registration, which stays on the mutual TLS listener.
    /// Unset, there is none, and runs are given the run channel's endpoint.
    pub guest: Option<GuestChannel>,
    /// Each tenant's compiles go first to a warm compiler of its own, which
    /// takes them one after another (`RUNTARA_EXECUTOR_WARM_COMPILERS=true`;
    /// `RUNTARA_EXECUTOR_COMPILE_DEFLATE=true` has it hand back deflated).
    /// Unset, each compile places a compiler of its own.
    pub warm_compilers: Option<WarmSettings>,
    /// Each workflow registered here is offered to the executors ahead of
    /// its first run, which fetch and compile it then
    /// (`RUNTARA_EXECUTOR_PREWARM=true`). Unset, an executor does so when
    /// the first run is placed with it.
    pub prewarm: bool,
    /// Which executors serve which tenants (`RUNTARA_PLACEMENT_GROUPS`, a
    /// JSON list of `{"name", "tenants", "runners"}`). Empty, every executor
    /// serves every tenant.
    pub placement_groups: Vec<PlacementGroup>,
}

/// The run channel for runs that present no client certificate.
#[derive(Clone, Debug)]
pub struct GuestChannel {
    /// Where it listens (`RUNTARA_RUN_CHANNEL_GUEST_LISTEN`).
    pub listen: SocketAddr,
    /// `https://host:port` at which runs reach it, given to each run in its
    /// spec (`RUNTARA_RUN_CHANNEL_GUEST_ENDPOINT`).
    pub endpoint: String,
}

/// What [`Config::runner_limit`] is when `RUNTARA_EXECUTOR_RUNNER_LIMIT` is
/// unset.
pub const DEFAULT_RUNNER_LIMIT: usize = 16;

/// The settings a server reads to reach its runners: without them it places
/// no work, and does not start.
pub const REQUIRED_SETTINGS: &[&str] =
    &["RUNTARA_EXECUTOR_TLS_DIR", "RUNTARA_RUN_CHANNEL_ENDPOINT"];

/// `RUNTARA_EXECUTOR_RUNNER_LIMIT` as [`Config::from_env`] reads it:
/// [`DEFAULT_RUNNER_LIMIT`] when unset, `Err` when it is not 1 to 1024.
pub fn runner_limit_from_env() -> Result<usize, String> {
    match std::env::var("RUNTARA_EXECUTOR_RUNNER_LIMIT")
        .ok()
        .filter(|value| !value.is_empty())
    {
        Some(limit) => limit
            .parse()
            .ok()
            .filter(|limit| (1..=1024).contains(limit))
            .ok_or_else(|| "RUNTARA_EXECUTOR_RUNNER_LIMIT must be 1 to 1024".to_owned()),
        None => Ok(DEFAULT_RUNNER_LIMIT),
    }
}

impl Config {
    /// From the environment. `Err` names what is missing or wrong: a server
    /// always places its work on runners, so it has these settings or does
    /// not start. `RUNTARA_RUNNER`, which once chose between runners and an
    /// in-process engine, is not read.
    pub fn from_env() -> Result<Self, String> {
        let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let missing: Vec<&str> = REQUIRED_SETTINGS
            .iter()
            .copied()
            .filter(|name| var(name).is_none())
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "{} {} not set: workflows run only on runners, and these say where the \
                 server's runners reach it",
                missing.join(" and "),
                if missing.len() == 1 { "is" } else { "are" }
            ));
        }
        let required = |name: &str| var(name).ok_or_else(|| format!("{name} is required"));
        let https = |name: &str| {
            let url = required(name)?.trim_end_matches('/').to_owned();
            if !url.starts_with("https://") {
                return Err(format!("{name} must be https://host:port"));
            }
            Ok(url)
        };
        Ok(Self {
            tls_dir: required("RUNTARA_EXECUTOR_TLS_DIR")?.into(),
            run_channel_listen: var("RUNTARA_RUN_CHANNEL_LISTEN")
                .unwrap_or_else(|| "0.0.0.0:7444".to_owned())
                .parse()
                .map_err(|_| "RUNTARA_RUN_CHANNEL_LISTEN is not an address".to_owned())?,
            run_channel_endpoint: https("RUNTARA_RUN_CHANNEL_ENDPOINT")?,
            runner_limit: runner_limit_from_env()?,
            guest: match var("RUNTARA_RUN_CHANNEL_GUEST_LISTEN") {
                None => None,
                Some(listen) => Some(GuestChannel {
                    listen: listen.parse().map_err(|_| {
                        "RUNTARA_RUN_CHANNEL_GUEST_LISTEN is not an address".to_owned()
                    })?,
                    endpoint: https("RUNTARA_RUN_CHANNEL_GUEST_ENDPOINT")?,
                }),
            },
            warm_compilers: match var("RUNTARA_EXECUTOR_WARM_COMPILERS").as_deref() {
                None | Some("false") => None,
                Some("true") => Some(WarmSettings {
                    deflate: var("RUNTARA_EXECUTOR_COMPILE_DEFLATE").as_deref() == Some("true"),
                    ..WarmSettings::default()
                }),
                Some(_) => return Err("RUNTARA_EXECUTOR_WARM_COMPILERS is true or false".into()),
            },
            prewarm: match var("RUNTARA_EXECUTOR_PREWARM").as_deref() {
                None | Some("false") => false,
                Some("true") => true,
                Some(_) => return Err("RUNTARA_EXECUTOR_PREWARM is true or false".into()),
            },
            placement_groups: match var("RUNTARA_PLACEMENT_GROUPS") {
                None => Vec::new(),
                Some(json) => {
                    let groups: Vec<PlacementGroup> =
                        serde_json::from_str(&json).map_err(|error| {
                            format!("RUNTARA_PLACEMENT_GROUPS is not a list of groups: {error}")
                        })?;
                    // Refused at boot, not at the first placement.
                    PlacementGroups::new(groups.clone())?;
                    groups
                }
            },
        })
    }
}

/// A tenant as the executor's path segment: itself when it is one, else a
/// digest of it.
fn tenant_segment(tenant: &str) -> String {
    if valid_tenant(tenant) {
        return tenant.to_owned();
    }
    let digest = sha2::Sha256::digest(tenant.as_bytes());
    format!("t-{}", hex(&digest[..16]))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Why a call to an executor was not answered.
struct Unanswered {
    why: String,
    /// The connection was never made, so the call was never sent.
    never_sent: bool,
}

/// One call to `executor`; its status and body.
async fn call(
    executor: &Executor,
    method: http::Method,
    path: &str,
    body: Bytes,
    timeout: Duration,
) -> Result<(http::StatusCode, Bytes), Unanswered> {
    let sent = |why: String| Unanswered {
        why,
        never_sent: false,
    };
    // One that pulls its calls takes this one when it next asks.
    if let Some(tunnel) = &executor.tunnel {
        let body = String::from_utf8(body.to_vec())
            .map_err(|_| sent("a placement API call's body is not text".to_owned()))?;
        return match tunnel.call(method.as_str(), path, body, timeout).await {
            runtara_executor::tunnel::Carried::Answered(reply) => Ok((
                http::StatusCode::from_u16(reply.status).unwrap_or(http::StatusCode::BAD_GATEWAY),
                Bytes::from(reply.body),
            )),
            runtara_executor::tunnel::Carried::NotTaken => Err(Unanswered {
                why: "the executor did not ask for its calls in time".to_owned(),
                never_sent: true,
            }),
            runtara_executor::tunnel::Carried::Unanswered => {
                Err(sent("the executor did not answer in time".to_owned()))
            }
        };
    }
    let request = http::Request::builder()
        .method(method)
        .uri(format!("{}{path}", executor.address))
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(Full::new(body))
        .map_err(|error| sent(error.to_string()))?;
    let exchange = async {
        let response = executor
            .client
            .request(request)
            .await
            .map_err(|error| Unanswered {
                why: format!("the executor could not be reached: {error}"),
                never_sent: error.is_connect(),
            })?;
        let status = response.status();
        let body = response
            .into_body()
            .collect()
            .await
            .map_err(|error| sent(format!("the executor's answer broke off: {error}")))?
            .to_bytes();
        Ok((status, body))
    };
    tokio::time::timeout(timeout, exchange)
        .await
        .map_err(|_| sent("the executor did not answer in time".to_owned()))?
}

fn meter() -> opentelemetry::metrics::Meter {
    opentelemetry::global::meter("runtara-runner-executor")
}

/// Guests that found no executor here to serve their tenant: a group whose
/// runners are away, or none at all. They wait and are offered again.
fn unplaced() -> &'static opentelemetry::metrics::Counter<u64> {
    static UNPLACED: std::sync::OnceLock<opentelemetry::metrics::Counter<u64>> =
        std::sync::OnceLock::new();
    UNPLACED.get_or_init(|| {
        meter()
            .u64_counter("runtara.executor.group.unplaced")
            .with_description("Guests that found no executor serving their tenant's group")
            .build()
    })
}

/// Reports how many executors each placement group has here
/// (`runtara.executor.group.live_runners`, by `group`; `shared` for those in
/// none), while `executors` lives.
fn report_groups(executors: &Arc<Registry>) {
    static LIVE: std::sync::OnceLock<opentelemetry::metrics::ObservableGauge<u64>> =
        std::sync::OnceLock::new();
    let executors = Arc::downgrade(executors);
    // One registry per server process; a second (tests) is not reported.
    LIVE.get_or_init(move || {
        meter()
            .u64_observable_gauge("runtara.executor.group.live_runners")
            .with_description("Executors here now, by placement group")
            .with_callback(move |observer| {
                if let Some(executors) = executors.upgrade() {
                    for (group, live) in executors.live_by_group() {
                        observer.observe(live, &[opentelemetry::KeyValue::new("group", group)]);
                    }
                }
            })
            .build()
    });
}

/// Reports the in-memory mTLS leaf certificate's remaining lifetime and disk
/// reload counts (`runtara.tls.in_memory_cert_time_left_seconds`,
/// `runtara.tls.cert_reloads_total`), while `executors` lives.
fn report_tls(executors: &Arc<Registry>) {
    static TIME_LEFT: std::sync::OnceLock<opentelemetry::metrics::ObservableGauge<f64>> =
        std::sync::OnceLock::new();
    static RELOADS: std::sync::OnceLock<opentelemetry::metrics::ObservableCounter<u64>> =
        std::sync::OnceLock::new();
    let for_expiry = Arc::downgrade(executors);
    // One registry per server process; a second (tests) is not reported.
    TIME_LEFT.get_or_init(move || {
        meter()
            .f64_observable_gauge("runtara.tls.in_memory_cert_time_left_seconds")
            .with_description("Seconds remaining until the in-memory mTLS leaf certificate expires")
            .with_callback(move |observer| {
                if let Some(executors) = for_expiry.upgrade()
                    && let Some(not_after) = executors.identity().not_after()
                {
                    let now = std::time::SystemTime::now();
                    let seconds = match not_after.duration_since(now) {
                        Ok(remaining) => remaining.as_secs_f64(),
                        Err(past) => -past.duration().as_secs_f64(),
                    };
                    observer.observe(seconds, &[opentelemetry::KeyValue::new("role", "executor")]);
                }
            })
            .build()
    });
    let for_reloads = Arc::downgrade(executors);
    RELOADS.get_or_init(move || {
        meter()
            .u64_observable_counter("runtara.tls.cert_reloads_total")
            .with_description("In-memory mTLS certificate disk reloads")
            .with_callback(move |observer| {
                if let Some(executors) = for_reloads.upgrade() {
                    let stats = executors.identity().reload_stats();
                    observer.observe(
                        stats.ok,
                        &[
                            opentelemetry::KeyValue::new("role", "executor"),
                            opentelemetry::KeyValue::new("result", "ok"),
                        ],
                    );
                    observer.observe(
                        stats.error,
                        &[
                            opentelemetry::KeyValue::new("role", "executor"),
                            opentelemetry::KeyValue::new("result", "error"),
                        ],
                    );
                }
            })
            .build()
    });
}

/// A `POST /v1/runs` body: `spec`'s guest of `artifact`, kept under
/// `tenant`, working for `for_tenant` when another's. A guest kept under
/// another tenant than the one it works for is one of the server's own (the
/// workflow compiler, the validator), placed with their limits.
fn placement(spec: &Value, artifact: &str, tenant: &str, for_tenant: Option<&str>) -> Value {
    let mut place = json!({
        "tenant": tenant_segment(tenant),
        "artifact": artifact,
        "spec": spec,
    });
    if let Some(for_tenant) = for_tenant {
        place["for_tenant"] = json!(tenant_segment(for_tenant));
        if for_tenant != tenant {
            place["limits"] = json!(runtara_executor::protocol::PLATFORM_GUEST_LIMITS);
        }
    }
    place
}

/// Whether an executor refused because it does not serve the tenant.
fn not_served(body: &[u8]) -> bool {
    serde_json::from_slice::<Refusal>(body).is_ok_and(|refusal| refusal.error == TENANT_NOT_SERVED)
}

fn refusal(status: http::StatusCode, body: &[u8]) -> String {
    match serde_json::from_slice::<Refusal>(body) {
        Ok(refusal) => format!(
            "the executor refused ({}): {}",
            refusal.error, refusal.message
        ),
        Err(_) => format!("the executor answered {status}"),
    }
}

/// How a run its executor reports has ended, if it has. A lost run is
/// recovered, not failed: its executor did not run it to an end.
fn end_of(state: RunState) -> Option<ProviderEnd> {
    match state {
        RunState::Running => None,
        RunState::Exited { code } => Some(ProviderEnd::Exited(code)),
        RunState::Failed { reason } => Some(ProviderEnd::Failed(reason)),
        RunState::Lost { reason } => {
            Some(ProviderEnd::Lost(format!("lost by its executor: {reason}")))
        }
    }
}

/// The registered executors as a capacity provider. A run it placed is named
/// `<boot>:<run>`: the executor that holds it, and that executor's id for it.
pub struct ExecutorProvider {
    executors: Arc<Registry>,
    /// When each run's executor first failed to answer.
    unreachable: Mutex<HashMap<String, Instant>>,
    /// Whether workflows are offered to executors ahead of their first run.
    prewarm: bool,
}

impl ExecutorProvider {
    /// Places runs with the executors in `executors`.
    pub fn new(executors: Arc<Registry>) -> Self {
        Self {
            executors,
            unreachable: Mutex::default(),
            prewarm: false,
        }
    }

    /// Offer each workflow registered here to the executors ahead of its
    /// first run ([`Provider::prewarm`]).
    pub fn with_prewarm(mut self, enabled: bool) -> Self {
        self.prewarm = enabled;
        self
    }

    fn reached(&self, run: &str) {
        self.unreachable
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(run);
    }

    /// The executor that holds `run`, while it is known, and its id for it.
    fn holder<'run>(&self, run: &'run str) -> Option<(Executor, &'run str)> {
        let (boot, id) = run.split_once(':')?;
        Some((self.executors.get(boot)?, id))
    }
}

#[async_trait]
impl Provider for ExecutorProvider {
    fn name(&self) -> &'static str {
        "executor"
    }

    fn spec(&self, options: &LaunchOptions, _component_bytes: u64) -> Value {
        // The guest's limits. It learns who it is over the workflow API, so
        // it is given no environment.
        json!({
            "wasm_memory_bytes": options.memory_limit_bytes.unwrap_or(DEFAULT_MEMORY_BYTES),
            "lifetime_seconds": options.timeout.as_secs().clamp(1, 86_400),
            "env": {},
        })
    }

    fn none_here(&self) -> bool {
        self.executors.candidates().is_empty()
    }

    fn none_here_for(&self, tenant: &str) -> bool {
        self.executors
            .candidates_for(&tenant_segment(tenant))
            .is_empty()
    }

    /// A compiler is a guest like a run's: its memory and its lifetime.
    fn guest_spec(&self, memory_bytes: u64, lifetime: Duration) -> Option<Value> {
        Some(json!({
            "wasm_memory_bytes": memory_bytes,
            "lifetime_seconds": lifetime.as_secs().clamp(1, 86_400),
            "env": {},
        }))
    }

    /// Nothing is sent: the executor fetches a workflow it does not hold
    /// when a run of it is placed ([`workflow_router`]).
    async fn stage(&self, _tenant: &str, bytes: &[u8]) -> Result<String, String> {
        Ok(hex(&sha2::Sha256::digest(bytes)))
    }

    /// Places the run with the executor that has the most room, and with
    /// the next if that one is full or was never reached. An executor that
    /// may have taken the run is not followed by another: a run must not
    /// start twice.
    async fn place(
        &self,
        spec: Value,
        artifact: &str,
        binding: &Binding,
    ) -> Result<String, String> {
        self.place_with(spec, artifact, &binding.tenant_id, None)
            .await
    }

    /// Placed under `kept_under`, naming the tenant it works for.
    async fn place_kept(
        &self,
        spec: Value,
        artifact: &str,
        binding: &Binding,
        kept_under: &str,
    ) -> Result<String, String> {
        self.place_with(spec, artifact, kept_under, Some(&binding.tenant_id))
            .await
    }

    async fn stop(&self, run: &str) {
        if let Some((executor, id)) = self.holder(run) {
            let _ = call(
                &executor,
                http::Method::DELETE,
                &format!("/v1/runs/{id}"),
                Bytes::new(),
                CALL_TIMEOUT,
            )
            .await;
        }
    }

    /// Offered to every executor here that serves `tenant`, each answering
    /// at once; one that does not prewarm answers 404, and is passed over.
    async fn prewarm(&self, tenant: &str, artifact: &str, channel: Value) {
        if !self.prewarm {
            return;
        }
        let Ok(channel) = serde_json::from_value(channel) else {
            return;
        };
        let body = match serde_json::to_vec(&runtara_executor::protocol::Prewarm {
            tenant: tenant_segment(tenant),
            artifact: artifact.to_owned(),
            channel,
        }) {
            Ok(body) => Bytes::from(body),
            Err(_) => return,
        };
        for executor in self.executors.candidates_for(&tenant_segment(tenant)) {
            let _ = call(
                &executor,
                http::Method::POST,
                runtara_executor::protocol::PREWARM_PATH,
                body.clone(),
                PLACE_TIMEOUT,
            )
            .await;
        }
    }

    async fn ended(&self, run: &str, timeout: Duration) -> Option<ProviderEnd> {
        // An executor that left, or started again, holds none of its runs.
        let Some((executor, id)) = self.holder(run) else {
            self.reached(run);
            return Some(ProviderEnd::Lost("its executor is gone".to_owned()));
        };
        let path = format!("/v1/runs/{id}?wait_ms={}", timeout.as_millis());
        match call(
            &executor,
            http::Method::GET,
            &path,
            Bytes::new(),
            CALL_TIMEOUT,
        )
        .await
        {
            Ok((status, body)) if status.is_success() => {
                self.reached(run);
                match serde_json::from_slice::<RunState>(&body) {
                    Ok(state) => end_of(state),
                    Err(_) => Some(ProviderEnd::Failed(
                        "the executor's answer is not a run's state".to_owned(),
                    )),
                }
            }
            Ok((http::StatusCode::NOT_FOUND, _)) => {
                self.reached(run);
                Some(ProviderEnd::Lost(
                    "its executor no longer holds it".to_owned(),
                ))
            }
            unanswered => {
                let since = *self
                    .unreachable
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .entry(run.to_owned())
                    .or_insert_with(Instant::now);
                if since.elapsed() >= LOST_AFTER {
                    self.reached(run);
                    let why = match unanswered {
                        Ok((status, _)) => format!("its executor answers {status}"),
                        Err(unanswered) => unanswered.why,
                    };
                    return Some(ProviderEnd::Lost(format!("lost with its executor: {why}")));
                }
                // Not a tight loop against an executor that is away.
                tokio::time::sleep(timeout).await;
                None
            }
        }
    }
}

impl ExecutorProvider {
    /// Places a guest kept under `tenant` with the executor that has the
    /// most room among those that serve the tenant it works for
    /// (`for_tenant`, else `tenant`), and with the next if that one is full,
    /// was never reached, or does not serve it. An executor that may have
    /// taken the run is not followed by another: a run must not start twice.
    /// None serving it is a refusal for now: the run is recovered later, not
    /// placed with another tenant's executors.
    async fn place_with(
        &self,
        spec: Value,
        artifact: &str,
        tenant: &str,
        for_tenant: Option<&str>,
    ) -> Result<String, String> {
        let works_for = tenant_segment(for_tenant.unwrap_or(tenant));
        let candidates = self.executors.candidates_for(&works_for);
        if candidates.is_empty() {
            unplaced().add(
                1,
                &[opentelemetry::KeyValue::new(
                    "group",
                    self.executors
                        .groups()
                        .group_of_tenant(&works_for)
                        .to_owned(),
                )],
            );
        }
        let mut refused = if self.executors.groups().is_empty() {
            "no executor is here to place a run with".to_owned()
        } else {
            format!("no executor that serves tenant {works_for} is here")
        };
        for (index, executor) in candidates.iter().enumerate() {
            let mut place = placement(&spec, artifact, tenant, for_tenant);
            // With another to try, a full executor says so at once.
            if index + 1 < candidates.len() {
                place["slot_wait_ms"] = json!(0);
            }
            let answer = call(
                executor,
                http::Method::POST,
                "/v1/runs",
                Bytes::from(place.to_string()),
                PLACE_TIMEOUT,
            )
            .await;
            match answer {
                Ok((status, body)) if status.is_success() => {
                    let placed = serde_json::from_slice::<Placed>(&body)
                        .map_err(|_| "the executor's answer is not a placed run".to_owned())?;
                    self.executors.placed(&executor.boot);
                    return Ok(format!("{}:{}", executor.boot, placed.run));
                }
                Ok((http::StatusCode::SERVICE_UNAVAILABLE, body)) => {
                    self.executors.pass_over(&executor.boot, FULL_FOR);
                    refused = refusal(http::StatusCode::SERVICE_UNAVAILABLE, &body);
                }
                // It has not yet heard which tenants it serves now (its group
                // changed since its last call): it took nothing, so the next
                // may.
                Ok((status, body)) if not_served(&body) => {
                    self.executors.pass_over(&executor.boot, FULL_FOR);
                    refused = refusal(status, &body);
                }
                Ok((status, body)) => return Err(refusal(status, &body)),
                Err(unanswered) if unanswered.never_sent => {
                    self.executors.pass_over(&executor.boot, UNREACHABLE_FOR);
                    refused = unanswered.why;
                }
                Err(unanswered) => {
                    self.executors.pass_over(&executor.boot, UNREACHABLE_FOR);
                    return Err(unanswered.why);
                }
            }
        }
        Err(refused)
    }
}

/// What an executor fetches a launch's workflow from, on the run channel's
/// listener: `GET /executor/v1/artifacts/{sha256}` with the launch's
/// credential answers with that launch's workflow component, and with nothing
/// for any other digest. It is outside `/v1`, which is all an executor relays
/// from a guest, and it is answered before the launch's start is confirmed:
/// a workflow being fetched is not a guest acting.
pub fn workflow_router(launches: Arc<ApiLaunches>, workflows: Arc<LaunchWorkflows>) -> Router {
    let fetch_launches = launches.clone();
    let fetch_workflows = workflows.clone();
    let fetch = move |Path(digest): Path<String>, headers: http::HeaderMap| {
        let (launches, workflows) = (fetch_launches.clone(), fetch_workflows.clone());
        async move {
            let Some(binding) = launches.credential_launch(&headers) else {
                return http::StatusCode::UNAUTHORIZED.into_response();
            };
            if !valid_digest(&digest) {
                return http::StatusCode::NOT_FOUND.into_response();
            }
            match workflows.get(&binding.launch_id, &digest).await {
                Ok(Some(component)) => component.into_response(),
                Ok(None) => http::StatusCode::NOT_FOUND.into_response(),
                Err(error) => {
                    tracing::error!(%error, launch = %binding.launch_id, "reading a launch's workflow failed");
                    http::StatusCode::INTERNAL_SERVER_ERROR.into_response()
                }
            }
        }
    };
    Router::new().route(&format!("{ARTIFACTS_PATH}/{{digest}}"), get(fetch))
}

/// `router`, each request in the platform's scope. A run's calls arrive on
/// connections of their own, in no scope. What they do in the database is
/// the platform's work for that run, as it is when the run is in this
/// process.
fn in_platform_scope(router: Router) -> Router {
    router.layer(axum::middleware::from_fn(
        |request: axum::extract::Request, next: axum::middleware::Next| {
            runtara_tenant_scope::system(next.run(request))
        },
    ))
}

/// What [`prepare`] made: the runner's factory, the executors that have said
/// they are here, and the bound listener addresses.
pub struct Prepared {
    pub factory: RunnerFactory,
    pub executors: Arc<Registry>,
    /// The actual bound address of the run channel listener (useful when
    /// `run_channel_listen` uses port `0`).
    pub run_channel_addr: SocketAddr,
    /// The actual bound address of the guest listener, if configured.
    pub guest_addr: Option<SocketAddr>,
}

/// Serves the run channel, where executors also say they are here and fetch
/// workflows; the factory of the runner over the executors that do. Called
/// once, at boot, on the server's runtime.
pub async fn prepare(config: Config) -> Result<Prepared, String> {
    let identity = Identity::load(&config.tls_dir)?;
    let launches = Arc::new(ApiLaunches::default());
    let workflows = Arc::new(LaunchWorkflows::default());
    let listener = tls::bind(config.run_channel_listen).await?;
    let run_channel_addr = listener
        .local_addr()
        .map_err(|e| format!("{}: {e}", config.run_channel_listen))?;
    let run_channel_endpoint = if config.run_channel_endpoint.is_empty() {
        format!("https://{run_channel_addr}")
    } else {
        config.run_channel_endpoint
    };
    tracing::info!(
        listen = %run_channel_addr,
        endpoint = %run_channel_endpoint,
        "workflows run on the executors that register here; run channel listening"
    );
    let server_config = identity.server_config()?;
    let groups = PlacementGroups::new(config.placement_groups)?;
    if !groups.is_empty() {
        tracing::info!(groups = groups.len(), "runs are placed by placement groups");
    }
    // What a run may ask, each route answering only its launch's credential.
    let runs_router = launches
        .credentialed_router()
        .merge(workflow_router(launches.clone(), workflows.clone()));
    let guest_bound = match &config.guest {
        Some(guest) => {
            let guest_listener = tls::bind(guest.listen).await?;
            let guest_addr = guest_listener
                .local_addr()
                .map_err(|e| format!("{}: {e}", guest.listen))?;
            let guest_endpoint = if guest.endpoint.is_empty() {
                format!("https://{guest_addr}")
            } else {
                guest.endpoint.clone()
            };
            Some((
                guest_addr,
                guest_endpoint,
                guest_listener,
                identity.server_only_config()?,
            ))
        }
        None => None,
    };
    let guest_addr = guest_bound.as_ref().map(|(addr, _, _, _)| *addr);
    let executors = Arc::new(Registry::with_groups(identity, groups));
    report_groups(&executors);
    report_tls(&executors);
    // Runs reach the guest listener when there is one, else this one.
    let ca_source = Arc::clone(&executors);
    let channel = RunChannel {
        endpoint: guest_bound
            .as_ref()
            .map_or(run_channel_endpoint, |(_, endpoint, _, _)| endpoint.clone()),
        ca_pem: RunChannelCa::Dynamic(Arc::new(move || ca_source.identity().ca_pem())),
        pin: None,
        server_name: Some(SERVER_NAME.to_owned()),
    };
    if let Some((listen, endpoint, guest_listener, guest_config)) = guest_bound {
        tracing::info!(
            %listen,
            %endpoint,
            "runs reach the run channel without a client certificate here"
        );
        tokio::spawn(tls::serve_anyone(
            guest_listener,
            guest_config,
            in_platform_scope(runs_router.clone()),
        ));
    }
    tokio::spawn(tls::serve(
        listener,
        server_config,
        EXECUTOR_NAME,
        in_platform_scope(runs_router.merge(registry::router(executors.clone()))),
    ));
    let provider = Arc::new(ExecutorProvider::new(executors.clone()).with_prewarm(config.prewarm));
    let limit = config.runner_limit;
    let warm = config
        .warm_compilers
        .map(|settings| Arc::new(WarmCompilers::new(settings)));
    let factory: RunnerFactory = Arc::new(move |parts| {
        let runner = ProviderRunner::new(provider.clone(), parts, launches.clone(), limit)
            .with_run_channel(channel.clone())
            .with_launch_workflows(workflows.clone());
        let runner = match &warm {
            Some(warm) => runner.with_warm_compilers(warm.clone()),
            None => runner,
        };
        Ok(Arc::new(runner) as Arc<dyn Runner>)
    });
    Ok(Prepared {
        factory,
        executors,
        run_channel_addr,
        guest_addr,
    })
}

/// [`prepare`] from the environment ([`Config::from_env`]).
pub async fn from_env() -> Result<RunnerFactory, String> {
    prepare(Config::from_env()?)
        .await
        .map(|prepared| prepared.factory)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_its_executor_reports_lost_is_recovered_not_failed() {
        assert!(matches!(
            end_of(RunState::Lost {
                reason: "its node is gone".into()
            }),
            Some(ProviderEnd::Lost(why)) if why.contains("its node is gone")
        ));
        assert!(matches!(
            end_of(RunState::Failed {
                reason: "trap".into()
            }),
            Some(ProviderEnd::Failed(_))
        ));
        assert!(end_of(RunState::Running).is_none());
    }

    #[test]
    fn the_servers_own_guests_are_placed_with_their_limits_and_runs_without() {
        let spec = json!({"wasm_memory_bytes": 1});
        let run = placement(&spec, "d", "acme", None);
        assert!(run.get("limits").is_none() && run.get("for_tenant").is_none());
        let compile = placement(&spec, "d", "runtara-compiler", Some("acme"));
        assert_eq!(compile["for_tenant"], "acme");
        assert_eq!(
            serde_json::from_value::<runtara_executor::protocol::GuestLimits>(
                compile["limits"].clone()
            )
            .unwrap(),
            runtara_executor::protocol::PLATFORM_GUEST_LIMITS
        );
        // A test or a dry run is kept under the tenant it works for.
        let test = placement(&spec, "d", "acme", Some("acme"));
        assert!(test.get("limits").is_none());
    }

    #[test]
    fn a_tenant_that_is_not_a_path_segment_is_named_by_its_digest() {
        assert_eq!(tenant_segment("org_1"), "org_1");
        let odd = tenant_segment("a/b");
        assert!(valid_tenant(&odd), "{odd}");
        assert_ne!(odd, tenant_segment("a.b"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_channel_hot_reloads_symlinked_server_cert_and_places_run() {
        use axum::routing::post;
        use rcgen::{
            BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer,
            KeyPair, KeyUsagePurpose, SerialNumber,
        };
        use runtara_executor::registration::Registrar;
        use runtara_executor::tls::{CA_FILE, CERTIFICATE_FILE, KEY_FILE};

        struct StubHeld;
        impl runtara_runner_sdk::runs::Held for StubHeld {
            fn running(&self) -> usize {
                0
            }
            fn serve(&self, _told: &runtara_executor::protocol::Registered) {}
        }

        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params
            .distinguished_name
            .push(DnType::CommonName, "runtara test CA");
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
        let now = time::OffsetDateTime::now_utc();
        ca_params.not_before = now - time::Duration::days(1);
        ca_params.not_after = now + time::Duration::days(30);
        let ca_pem = ca_params.self_signed(&ca_key).unwrap().pem();
        let issuer = Issuer::from_params(&ca_params, &ca_key);

        let sign = |name: &str, key: &KeyPair, hours: i64, serial: u64| {
            let mut params = CertificateParams::new(vec![name.to_owned()]).unwrap();
            params.distinguished_name.push(DnType::CommonName, name);
            params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
            params.extended_key_usages = vec![
                ExtendedKeyUsagePurpose::ServerAuth,
                ExtendedKeyUsagePurpose::ClientAuth,
            ];
            params.serial_number = Some(SerialNumber::from_slice(&serial.to_be_bytes()));
            params.not_before = now - time::Duration::hours(1);
            params.not_after = now + time::Duration::hours(hours);
            let cert = params.signed_by(key, &issuer).unwrap();
            (cert.pem(), cert.der().to_vec())
        };

        let server_key = KeyPair::generate().unwrap();
        let (server_cert_a, server_der_a) = sign(SERVER_NAME, &server_key, 12, 1);
        let (server_cert_b, server_der_b) = sign(SERVER_NAME, &server_key, 36, 2);

        let executor_key = KeyPair::generate().unwrap();
        let (executor_cert, _) = sign(EXECUTOR_NAME, &executor_key, 12, 3);

        let dir = tempfile::tempdir().unwrap();
        let server_tls = dir.path().join("server-tls");
        let executor_tls = dir.path().join("executor-tls");
        std::fs::create_dir_all(&server_tls).unwrap();
        std::fs::create_dir_all(&executor_tls).unwrap();

        let target_cert = server_tls.join("runtara-server.pem");
        let target_key = server_tls.join("runtara-server.key");
        std::fs::write(server_tls.join(CA_FILE), &ca_pem).unwrap();
        std::fs::write(&target_cert, &server_cert_a).unwrap();
        std::fs::write(&target_key, server_key.serialize_pem()).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("runtara-server.pem", server_tls.join(CERTIFICATE_FILE))
                .unwrap();
            std::os::unix::fs::symlink("runtara-server.key", server_tls.join(KEY_FILE)).unwrap();
        }
        #[cfg(not(unix))]
        {
            std::fs::write(server_tls.join(CERTIFICATE_FILE), &server_cert_a).unwrap();
            std::fs::write(server_tls.join(KEY_FILE), server_key.serialize_pem()).unwrap();
        }

        std::fs::write(executor_tls.join(CA_FILE), &ca_pem).unwrap();
        std::fs::write(executor_tls.join(CERTIFICATE_FILE), &executor_cert).unwrap();
        std::fs::write(executor_tls.join(KEY_FILE), executor_key.serialize_pem()).unwrap();

        // Bind an ephemeral port for the server's run channel.
        let run_channel_addr = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let run_channel_url = format!("https://{run_channel_addr}");
        let prepared = prepare(Config {
            tls_dir: server_tls.clone(),
            run_channel_listen: run_channel_addr,
            run_channel_endpoint: run_channel_url.clone(),
            runner_limit: 4,
            guest: None,
            warm_compilers: None,
            prewarm: false,
            placement_groups: Vec::new(),
        })
        .await
        .unwrap();

        // Start a mock executor placement listener over mTLS.
        let executor_identity = Identity::load(&executor_tls).unwrap();
        let executor_listener = tls::bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let executor_port = executor_listener.local_addr().unwrap().port();
        let placed_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let placed_seen = Arc::clone(&placed_count);
        let placement_router = Router::new().route(
            "/v1/runs",
            post(move || {
                let placed_seen = Arc::clone(&placed_seen);
                async move {
                    let n = placed_seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    axum::Json(Placed {
                        run: format!("run-{n}"),
                    })
                }
            }),
        );
        let executor_server = tokio::spawn(tls::serve(
            executor_listener,
            executor_identity.server_config().unwrap(),
            SERVER_NAME,
            placement_router,
        ));

        // Register executor via Registrar.
        let registrar = Arc::new(
            Registrar::new(
                &executor_identity,
                &run_channel_url,
                None,
                executor_port,
                4,
                Arc::new(StubHeld),
            )
            .unwrap(),
        );
        let boot = registrar.boot().to_owned();
        let registrar_task = tokio::spawn(Arc::clone(&registrar).keep());

        tokio::time::timeout(Duration::from_secs(5), async {
            while prepared.executors.get(&boot).is_none() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("executor should register before rotation");

        let inspect_server_cert = || {
            let client_config = executor_identity
                .client_config(&executor_identity.ca_pem(), None)
                .unwrap();
            async move {
                let tcp = tokio::net::TcpStream::connect(run_channel_addr)
                    .await
                    .unwrap();
                let connector = tokio_rustls::TlsConnector::from(Arc::new(client_config));
                let name = rustls::pki_types::ServerName::try_from(SERVER_NAME.to_owned()).unwrap();
                let stream = connector.connect(name, tcp).await.unwrap();
                stream.get_ref().1.peer_certificates().unwrap()[0]
                    .as_ref()
                    .to_vec()
            }
        };

        assert_eq!(inspect_server_cert().await, server_der_a);

        // Atomically replace the server's symlink target with cert B.
        #[cfg(unix)]
        {
            let staged = server_tls.join(".runtara-server.pem.new");
            std::fs::write(&staged, &server_cert_b).unwrap();
            std::fs::rename(&staged, &target_cert).unwrap();
        }
        #[cfg(not(unix))]
        {
            let staged = server_tls.join(".tls.pem.new");
            std::fs::write(&staged, &server_cert_b).unwrap();
            std::fs::rename(&staged, server_tls.join(CERTIFICATE_FILE)).unwrap();
        }

        // Wait for the real background watcher started by `prepare()` (5s poll).
        tokio::time::timeout(Duration::from_secs(10), async {
            while prepared.executors.identity().reload_stats().ok < 1 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("run channel identity watcher should hot-reload symlinked server cert");

        // Fresh TLS connection observes cert B without server restart.
        assert_eq!(inspect_server_cert().await, server_der_b);

        // Stop the initial registrar loop before registering a fresh Registrar
        // on the same executor port so its 5s heartbeat does not race and
        // replace `fresh_boot`.
        registrar_task.abort();

        // Fresh Registrar establishes a new mTLS connection and registers cleanly.
        let fresh_registrar = Registrar::new(
            &executor_identity,
            &run_channel_url,
            None,
            executor_port,
            4,
            Arc::new(StubHeld),
        )
        .unwrap();
        let fresh_boot = fresh_registrar.boot().to_owned();
        fresh_registrar
            .here()
            .await
            .expect("fresh registrar should register cleanly after server cert rotation");
        assert!(prepared.executors.get(&fresh_boot).is_some());

        // Place a run over mTLS after rotation.
        let provider = ExecutorProvider::new(Arc::clone(&prepared.executors));
        let binding = Binding {
            tenant_id: "tenant-1".to_owned(),
            instance_id: "inst-1".to_owned(),
            launch_id: "launch-1".to_owned(),
            root_lease_epoch: 1,
        };
        let placed_run = provider
            .place(
                json!({"wasm_memory_bytes": 1024, "lifetime_seconds": 60, "env": {}}),
                "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                &binding,
            )
            .await
            .expect("placement over mTLS should succeed after cert hot-reload");
        assert!(placed_run.ends_with(":run-1"), "{placed_run}");
        assert_eq!(placed_count.load(std::sync::atomic::Ordering::SeqCst), 1);

        registrar_task.abort();
        executor_server.abort();
    }
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! An executor as a server uses it: the probe workflow placed over the
//! placement API and fetched by the executor from the run channel served
//! here, its run in a real `runtara-run` (sandboxed on Linux), its workflow
//! API calls arriving at that run channel.
//!
//! Needs the probe component (`scripts/build-agent-components.sh`) and the
//! runner: `cargo build -p runtara-run`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post, put};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use runtara_executor::protocol::{EXECUTOR_NAME, Placed, RunState, SERVER_NAME};
use runtara_executor::tls::{self, Identity};
use serde_json::{Value, json};
use sha2::Digest;

const CREDENTIAL: &str = "rlc1_test_credential";

fn probe() -> Vec<u8> {
    let path = std::env::var_os("RUNTARA_WORKFLOW_API_PROBE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/wasm32-wasip2/release/runtara_workflow_api_probe.wasm")
        });
    std::fs::read(&path).unwrap_or_else(|_| {
        panic!(
            "missing {}: build runtara-workflow-api-probe for wasm32-wasip2",
            path.display()
        )
    })
}

fn runner() -> PathBuf {
    let path = std::env::var_os("RUNTARA_EXECUTOR_RUN_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            // target/<profile>/deps/<this test> → target/<profile>/runtara-run
            std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .with_file_name("runtara-run")
        });
    assert!(
        path.exists(),
        "missing {}: cargo build -p runtara-run",
        path.display()
    );
    path
}

fn digest(bytes: &[u8]) -> String {
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// An outcome the run channel was posted.
#[derive(Clone, Debug)]
struct Outcome {
    kind: String,
    body: Value,
    authorization: String,
    idempotency_key: String,
}

#[derive(Clone, Default)]
struct RunChannel {
    mode: Arc<Mutex<Value>>,
    outcomes: Arc<Mutex<Vec<Outcome>>>,
    /// What a fetch of each digest is answered with.
    workflows: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    /// Each fetch: the digest asked for and the credential it carried.
    fetches: Arc<Mutex<Vec<(String, String)>>>,
    /// Each time an executor said it was here (`PUT`) or leaving (`DELETE`):
    /// the method, its boot, what it said.
    registrations: Arc<Mutex<Vec<(String, String, Value)>>>,
}

async fn here(
    State(channel): State<RunChannel>,
    Path(boot): Path<String>,
    axum::Json(said): axum::Json<Value>,
) -> impl IntoResponse {
    channel
        .registrations
        .lock()
        .unwrap()
        .push(("PUT".to_owned(), boot, said));
    axum::Json(json!({"heartbeat_ms": 100, "away_after_ms": 300}))
}

async fn leaving(State(channel): State<RunChannel>, Path(boot): Path<String>) -> StatusCode {
    channel
        .registrations
        .lock()
        .unwrap()
        .push(("DELETE".to_owned(), boot, Value::Null));
    StatusCode::NO_CONTENT
}

async fn workflow(
    State(channel): State<RunChannel>,
    Path(digest): Path<String>,
    headers: HeaderMap,
) -> axum::response::Response {
    channel
        .fetches
        .lock()
        .unwrap()
        .push((digest.clone(), header(&headers, "authorization")));
    match channel.workflows.lock().unwrap().get(&digest) {
        Some(component) => component.clone().into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn header(headers: &HeaderMap, name: &str) -> String {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned()
}

async fn run_info() -> impl IntoResponse {
    axum::Json(json!({
        "instanceId": "instance-1", "tenantId": "tenant-1",
        "launchKind": "start", "debug": false, "apiVersion": "1.0",
    }))
}

async fn input(State(channel): State<RunChannel>) -> impl IntoResponse {
    let mode = channel.mode.lock().unwrap().clone();
    (
        [
            ("runtara-checkpoints", "none"),
            ("runtara-lifecycle", "none"),
        ],
        json!({"data": mode, "variables": {}}).to_string(),
    )
}

async fn outcome(State(channel): State<RunChannel>, headers: HeaderMap, body: Bytes) -> StatusCode {
    channel.outcomes.lock().unwrap().push(Outcome {
        kind: header(&headers, "runtara-outcome"),
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
        authorization: header(&headers, "authorization"),
        idempotency_key: header(&headers, "idempotency-key"),
    });
    StatusCode::NO_CONTENT
}

/// A server's two halves (its run channel and its placement client) and an
/// executor, each with its own certificate of one CA.
struct Deployment {
    channel: RunChannel,
    endpoint: String,
    ca_pem: String,
    executor: String,
    client: tls::Client,
    /// The executor's own certificate, as a client: not the server's.
    impostor: tls::Client,
    registrar: Arc<runtara_executor::registration::Registrars>,
    serving: tokio::task::JoinHandle<()>,
    state: tempfile::TempDir,
}

impl Deployment {
    async fn start(max_runs: usize) -> Self {
        let (for_server, for_executor) = runtara_executor::pki::issue().unwrap();
        let server = Identity::from_pem(
            for_server.ca_pem.clone(),
            for_server.certificate_pem.as_bytes(),
            for_server.key_pem.as_bytes(),
        )
        .unwrap();
        let state = tempfile::tempdir().unwrap();
        let tls_dir = state.path().join("tls");
        std::fs::create_dir_all(&tls_dir).unwrap();
        std::fs::write(tls_dir.join("ca.pem"), &for_executor.ca_pem).unwrap();
        std::fs::write(tls_dir.join("tls.pem"), &for_executor.certificate_pem).unwrap();
        std::fs::write(tls_dir.join("tls.key"), &for_executor.key_pem).unwrap();

        let channel = RunChannel::default();
        let router = axum::Router::new()
            .route("/v1/run", get(run_info))
            .route("/v1/run/input", get(input))
            .route("/v1/run/outcome", post(outcome))
            .route("/executor/v1/artifacts/{digest}", get(workflow))
            .route("/executor/v1/executors/{boot}", put(here).delete(leaving))
            .with_state(channel.clone());
        let listener = tls::bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
        let endpoint = format!("https://{}", listener.local_addr().unwrap());
        tokio::spawn(tls::serve(
            listener,
            server.server_config().unwrap(),
            EXECUTOR_NAME,
            router,
        ));

        let executor = runtara_executor::Executor::bind(&runtara_executor::Config {
            listen: "127.0.0.1:0".parse().unwrap(),
            tls_dir: tls_dir.clone(),
            server_url: endpoint.clone(),
            advertise_url: None,
            state_dir: state.path().join("state"),
            max_runs,
            run_binary: runner(),
            no_landlock: std::env::var_os("RUNTARA_RUN_TEST_NO_LANDLOCK").is_some(),
            unsandboxed: !cfg!(target_os = "linux"),
            name: None,
            pull: false,
        })
        .await
        .unwrap();
        let address = format!("https://{}", executor.address());
        let registrar = executor.registrar();
        let runs = executor.runs();
        let serving = tokio::spawn(executor.serve());
        // A server places runs only with an executor it has answered, and
        // the executor takes none before it has read that answer.
        tokio::time::timeout(Duration::from_secs(10), async {
            while !runs.told() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the executor is told what it serves");

        let client = tls::client(
            server.client_config(&for_server.ca_pem, None).unwrap(),
            EXECUTOR_NAME,
        )
        .unwrap();
        let impostor = tls::client(
            Identity::load(&tls_dir)
                .unwrap()
                .client_config(&for_server.ca_pem, None)
                .unwrap(),
            EXECUTOR_NAME,
        )
        .unwrap();
        Self {
            channel,
            endpoint,
            ca_pem: for_server.ca_pem,
            executor: address,
            client,
            impostor,
            registrar,
            serving,
            state,
        }
    }

    async fn call(&self, method: &str, path: &str, body: Vec<u8>) -> (StatusCode, Value) {
        let request = http::Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.executor))
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from(body)))
            .unwrap();
        let response = self.client.request(request).await.unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    /// A call whose answer is text, not JSON.
    async fn call_text(&self, path: &str) -> (StatusCode, String) {
        let request = http::Request::builder()
            .method("GET")
            .uri(format!("{}{path}", self.executor))
            .body(Full::new(Bytes::new()))
            .unwrap();
        let response = self.client.request(request).await.unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    /// Has the run channel answer a fetch of `digest` with `component`.
    fn offer_as(&self, digest: &str, component: Vec<u8>) {
        self.channel
            .workflows
            .lock()
            .unwrap()
            .insert(digest.to_owned(), component);
    }

    /// Has the run channel hold the probe; its digest.
    fn offer_probe(&self) -> String {
        let probe = probe();
        let digest = digest(&probe);
        self.offer_as(&digest, probe);
        digest
    }

    fn fetches(&self) -> Vec<(String, String)> {
        self.channel.fetches.lock().unwrap().clone()
    }

    /// The compiled workflows the executor holds for `tenant`.
    fn held(&self, tenant: &str) -> usize {
        std::fs::read_dir(self.state.path().join("state/compiled").join(tenant))
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .filter(|entry| entry.file_name().to_string_lossy().ends_with(".cwasm"))
                    .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
                    .count()
            })
            .unwrap_or(0)
    }

    /// Places a run of `artifact` for `tenant`; its id.
    async fn place_run(&self, tenant: &str, artifact: &str) -> String {
        let (status, body) = self
            .call("POST", "/v1/runs", self.place_body(tenant, artifact, 60))
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        serde_json::from_value::<Placed>(body).unwrap().run
    }

    fn place_body(&self, tenant: &str, artifact: &str, lifetime_seconds: u64) -> Vec<u8> {
        json!({
            "tenant": tenant,
            "artifact": artifact,
            "spec": {
                "protocol": 1,
                "run": {"execution": "launch-1", "generation": 3, "trace_id": "launch-1"},
                "channel": {
                    "endpoint": self.endpoint,
                    "credential": CREDENTIAL,
                    "trust": {"ca_pem": self.ca_pem, "pin": null, "server_name": SERVER_NAME},
                },
                "wasm_memory_bytes": 64 * 1024 * 1024,
                "lifetime_seconds": lifetime_seconds,
                "env": {},
            },
        })
        .to_string()
        .into_bytes()
    }

    /// Places a run of the probe in `mode`; the run's id.
    async fn place(&self, mode: Value, lifetime_seconds: u64) -> String {
        *self.channel.mode.lock().unwrap() = mode;
        let artifact = self.offer_probe();
        let (status, body) = self
            .call(
                "POST",
                "/v1/runs",
                self.place_body("tenant-1", &artifact, lifetime_seconds),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        serde_json::from_value::<Placed>(body).unwrap().run
    }

    async fn ended(&self, run: &str) -> RunState {
        for _ in 0..12 {
            let (status, body) = self
                .call("GET", &format!("/v1/runs/{run}?wait_ms=10000"), Vec::new())
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let state: RunState = serde_json::from_value(body).unwrap();
            if state != RunState::Running {
                return state;
            }
        }
        panic!("the run did not end");
    }

    fn outcomes(&self) -> Vec<Outcome> {
        self.channel.outcomes.lock().unwrap().clone()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_completes_and_its_calls_carry_the_launch_credential() {
    let deployment = Deployment::start(4).await;
    let run = deployment.place(json!({"mode": "complete"}), 60).await;
    assert_eq!(deployment.ended(&run).await, RunState::Exited { code: 0 });
    let outcomes = deployment.outcomes();
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    assert_eq!(outcomes[0].kind, "completed");
    assert_eq!(outcomes[0].body["instanceId"], "instance-1");
    assert_eq!(outcomes[0].authorization, format!("Bearer {CREDENTIAL}"));
}

/// A run's guest output is kept once it ended, for the server to read
/// (`GET /v1/runs/{id}/stderr`); not before, and not for a run not held.
#[tokio::test(flavor = "multi_thread")]
async fn a_runs_output_is_kept_after_it_ended() {
    let deployment = Deployment::start(4).await;
    let run = deployment.place(json!({"mode": "spin"}), 60).await;
    let (status, _) = deployment
        .call_text(&format!("/v1/runs/{run}/stderr"))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "not while it runs");
    deployment
        .call("DELETE", &format!("/v1/runs/{run}"), Vec::new())
        .await;
    assert!(matches!(
        deployment.ended(&run).await,
        RunState::Failed { .. }
    ));
    let (status, all) = deployment
        .call_text(&format!("/v1/runs/{run}/stderr"))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, rest) = deployment
        .call_text(&format!("/v1/runs/{run}/stderr?from={}", all.len()))
        .await;
    assert_eq!((status, rest.as_str()), (StatusCode::OK, ""));
    let (status, _) = deployment.call_text("/v1/runs/no-such-run/stderr").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_traps_has_its_failure_posted_by_the_executor() {
    let deployment = Deployment::start(4).await;
    let run = deployment.place(json!({"mode": "trap"}), 60).await;
    assert_eq!(deployment.ended(&run).await, RunState::Exited { code: 1 });
    let outcomes = deployment.outcomes();
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    assert_eq!(outcomes[0].kind, "failed");
    assert_eq!(outcomes[0].body["code"], "GUEST_FAILED");
    assert_eq!(outcomes[0].body["category"], "permanent");
    assert_eq!(outcomes[0].authorization, format!("Bearer {CREDENTIAL}"));
    assert_eq!(
        outcomes[0].idempotency_key,
        "runtara-executor-outcome-launch-1-3"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_run_past_its_lifetime_is_ended_and_reported_as_a_timeout() {
    let deployment = Deployment::start(4).await;
    let run = deployment.place(json!({"mode": "spin"}), 1).await;
    assert_eq!(deployment.ended(&run).await, RunState::Exited { code: 1 });
    let outcomes = deployment.outcomes();
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    assert_eq!(outcomes[0].body["code"], "LIFETIME_EXCEEDED");
    assert_eq!(outcomes[0].body["category"], "timeout");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_run_ends_without_an_outcome() {
    let deployment = Deployment::start(4).await;
    let run = deployment.place(json!({"mode": "spin"}), 60).await;
    let path = format!("/v1/runs/{run}");
    assert_eq!(
        deployment.call("DELETE", &path, Vec::new()).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        deployment.ended(&run).await,
        RunState::Failed {
            reason: "stopped".to_owned()
        }
    );
    assert!(deployment.outcomes().is_empty());
    assert_eq!(
        deployment
            .call("DELETE", "/v1/runs/nope", Vec::new())
            .await
            .0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_executor_refuses_a_run_for_now() {
    let deployment = Deployment::start(1).await;
    let first = deployment.place(json!({"mode": "spin"}), 60).await;
    let artifact = deployment.offer_probe();
    let (status, body) = deployment
        .call(
            "POST",
            "/v1/runs",
            deployment.place_body("tenant-1", &artifact, 60),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "capacity");
    // Asked not to wait for a slot, it says so at once.
    let mut at_once: Value =
        serde_json::from_slice(&deployment.place_body("tenant-1", &artifact, 60)).unwrap();
    at_once["slot_wait_ms"] = json!(0);
    let asked = std::time::Instant::now();
    let (status, _) = deployment
        .call("POST", "/v1/runs", at_once.to_string().into_bytes())
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        asked.elapsed() < Duration::from_secs(2),
        "{:?}",
        asked.elapsed()
    );
    deployment
        .call("DELETE", &format!("/v1/runs/{first}"), Vec::new())
        .await;
    deployment.ended(&first).await;
    // Its slot is free again.
    let (status, _) = deployment
        .call(
            "POST",
            "/v1/runs",
            deployment.place_body("tenant-1", &artifact, 60),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
}

/// Many runs placed in the same instant all start and all end: starting one
/// process must not hold up starting another.
#[tokio::test(flavor = "multi_thread")]
async fn runs_placed_at_once_all_end() {
    let deployment = Deployment::start(16).await;
    *deployment.channel.mode.lock().unwrap() = json!({"mode": "complete"});
    let artifact = deployment.offer_probe();
    for _round in 0..4 {
        let placed = futures_all((0..12).map(|_| {
            deployment.call(
                "POST",
                "/v1/runs",
                deployment.place_body("tenant-1", &artifact, 60),
            )
        }));
        let placed = tokio::time::timeout(Duration::from_secs(60), placed)
            .await
            .expect("every run is placed");
        for (status, body) in placed {
            assert_eq!(status, StatusCode::OK, "{body}");
            let run = serde_json::from_value::<Placed>(body).unwrap().run;
            assert_eq!(deployment.ended(&run).await, RunState::Exited { code: 0 });
        }
    }
    assert_eq!(deployment.outcomes().len(), 48);
    // Twelve runs wanted the workflow at once: it was fetched once.
    assert_eq!(deployment.fetches().len(), 1);
}

/// Every future's output, all of them driven at once.
async fn futures_all<F: std::future::Future>(futures: impl Iterator<Item = F>) -> Vec<F::Output> {
    let mut pending: Vec<_> = futures.map(|future| Box::pin(future)).collect();
    let mut done: Vec<Option<F::Output>> = pending.iter().map(|_| None).collect();
    std::future::poll_fn(|context| {
        let mut waiting = false;
        for (index, future) in pending.iter_mut().enumerate() {
            if done[index].is_none() {
                match future.as_mut().poll(context) {
                    std::task::Poll::Ready(output) => done[index] = Some(output),
                    std::task::Poll::Pending => waiting = true,
                }
            }
        }
        if waiting {
            std::task::Poll::Pending
        } else {
            std::task::Poll::Ready(())
        }
    })
    .await;
    done.into_iter().map(|output| output.unwrap()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workflow_is_fetched_as_the_run_and_kept_for_its_tenant_only() {
    let deployment = Deployment::start(4).await;
    *deployment.channel.mode.lock().unwrap() = json!({"mode": "complete"});
    let artifact = deployment.offer_probe();
    let run = deployment.place_run("tenant-1", &artifact).await;
    assert_eq!(deployment.ended(&run).await, RunState::Exited { code: 0 });
    assert_eq!(
        deployment.fetches(),
        vec![(artifact.clone(), format!("Bearer {CREDENTIAL}"))]
    );
    // Held now: a second run fetches nothing.
    let run = deployment.place_run("tenant-1", &artifact).await;
    assert_eq!(deployment.ended(&run).await, RunState::Exited { code: 0 });
    assert_eq!(deployment.fetches().len(), 1);
    // What one tenant holds is not another's: it is fetched and compiled
    // again for the other.
    let run = deployment.place_run("tenant-2", &artifact).await;
    assert_eq!(deployment.ended(&run).await, RunState::Exited { code: 0 });
    assert_eq!(deployment.fetches().len(), 2);
    assert_eq!(deployment.held("tenant-1"), 1);
    assert_eq!(deployment.held("tenant-2"), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_workflow_lost_from_the_cache_is_fetched_again() {
    let deployment = Deployment::start(4).await;
    *deployment.channel.mode.lock().unwrap() = json!({"mode": "complete"});
    let artifact = deployment.offer_probe();
    let run = deployment.place_run("tenant-1", &artifact).await;
    assert_eq!(deployment.ended(&run).await, RunState::Exited { code: 0 });
    std::fs::remove_dir_all(deployment.state.path().join("state/compiled/tenant-1")).unwrap();
    let run = deployment.place_run("tenant-1", &artifact).await;
    assert_eq!(deployment.ended(&run).await, RunState::Exited { code: 0 });
    assert_eq!(deployment.fetches().len(), 2);
}

/// A run whose workflow cannot be had is placed, and ends as failed with the
/// executor posting why.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_whose_workflow_cannot_be_had_fails() {
    let deployment = Deployment::start(4).await;
    let failed = |state: RunState| match state {
        RunState::Failed { reason } => reason,
        other => panic!("expected a failed run, got {other:?}"),
    };
    // The server does not have it.
    let missing = "0".repeat(64);
    let run = deployment.place_run("tenant-1", &missing).await;
    let reason = failed(deployment.ended(&run).await);
    assert!(reason.contains("could not be fetched"), "{reason}");
    // Bytes that are not the digest's.
    let wrong = "1".repeat(64);
    deployment.offer_as(&wrong, b"x".to_vec());
    let run = deployment.place_run("tenant-1", &wrong).await;
    let reason = failed(deployment.ended(&run).await);
    assert!(reason.contains("not the digest's"), "{reason}");
    // Bytes that are not a workflow.
    let garbage = b"not a component".to_vec();
    let named = digest(&garbage);
    deployment.offer_as(&named, garbage);
    let run = deployment.place_run("tenant-1", &named).await;
    let reason = failed(deployment.ended(&run).await);
    assert!(reason.contains("was refused"), "{reason}");
    assert_eq!(deployment.held("tenant-1"), 0);

    let outcomes = deployment.outcomes();
    assert_eq!(outcomes.len(), 3, "{outcomes:?}");
    for outcome in outcomes {
        assert_eq!(outcome.kind, "failed");
        assert_eq!(outcome.body["code"], "LAUNCH_FAILED");
    }
    // A name that is not a tenant or a digest is refused outright.
    let (status, _) = deployment
        .call(
            "POST",
            "/v1/runs",
            deployment.place_body("../tenant", &missing, 60),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// A run stopped while its workflow is fetched ends as stopped.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_whose_workflow_is_never_had_can_be_stopped() {
    let deployment = Deployment::start(1).await;
    let missing = "2".repeat(64);
    let run = deployment.place_run("tenant-1", &missing).await;
    deployment
        .call("DELETE", &format!("/v1/runs/{run}"), Vec::new())
        .await;
    assert!(matches!(
        deployment.ended(&run).await,
        RunState::Failed { .. }
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_executor_tells_its_server_it_is_here_until_it_stops() {
    let deployment = Deployment::start(4).await;
    let said = || deployment.channel.registrations.lock().unwrap().clone();
    // At start, and again at the interval the server answered with.
    tokio::time::timeout(Duration::from_secs(10), async {
        while said().len() < 3 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the executor keeps calling");
    let boot = deployment.registrar.boot().to_owned();
    let port: u16 = deployment
        .executor
        .rsplit(':')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    for (method, from, registration) in said() {
        assert_eq!((method.as_str(), from.as_str()), ("PUT", boot.as_str()));
        assert_eq!(
            registration,
            json!({
                "address": null, "port": port, "max_runs": 4, "running": 0,
                "links_workflow_stdlib": true,
                // What it is; no name, so in no placement group.
                "runner": {
                    "kind": "process",
                    "version": env!("CARGO_PKG_VERSION"),
                    "isolation": "process",
                    "capabilities": ["prewarm", "stderr"],
                },
            })
        );
    }
    // It says what it holds.
    let run = deployment.place(json!({"mode": "spin"}), 60).await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while said().last().unwrap().2["running"] != 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the executor says it holds a run");
    deployment
        .call("DELETE", &format!("/v1/runs/{run}"), Vec::new())
        .await;
    // Stopped, it calls no more; and it says so when it is asked to.
    deployment.serving.abort();
    let _ = (&mut { deployment.serving }).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = said().len();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(said().len(), before);
    deployment.registrar.leave().await;
    let last = said().pop().unwrap();
    assert_eq!(
        (last.0.as_str(), last.1.as_str()),
        ("DELETE", boot.as_str())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_servers_certificate_may_place_runs() {
    let deployment = Deployment::start(4).await;
    let request = http::Request::builder()
        .method("GET")
        .uri(format!("{}/v1/runs/any", deployment.executor))
        .body(Full::new(Bytes::new()))
        .unwrap();
    // Signed by the same CA, but not the server's: no request is answered.
    let answered = tokio::time::timeout(
        Duration::from_secs(10),
        deployment.impostor.request(request),
    )
    .await
    .expect("the connection was neither served nor closed");
    assert!(answered.is_err());
}

/// A stand-in for one engine's run channel that only hears registrations.
async fn engine_hearing_registrations(
    server: &Identity,
) -> (String, RunChannel, tokio::task::JoinHandle<()>) {
    let channel = RunChannel::default();
    let router = axum::Router::new()
        .route("/executor/v1/executors/{boot}", put(here).delete(leaving))
        .with_state(channel.clone());
    let listener = tls::bind("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let endpoint = format!("https://{}", listener.local_addr().unwrap());
    let serving = tokio::spawn(tls::serve(
        listener,
        server.server_config().unwrap(),
        EXECUTOR_NAME,
        router,
    ));
    (endpoint, channel, serving)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_executor_tells_every_engine_it_is_here() {
    let (for_server, for_executor) = runtara_executor::pki::issue().unwrap();
    let server = Identity::from_pem(
        for_server.ca_pem.clone(),
        for_server.certificate_pem.as_bytes(),
        for_server.key_pem.as_bytes(),
    )
    .unwrap();
    let state = tempfile::tempdir().unwrap();
    let tls_dir = state.path().join("tls");
    std::fs::create_dir_all(&tls_dir).unwrap();
    std::fs::write(tls_dir.join("ca.pem"), &for_executor.ca_pem).unwrap();
    std::fs::write(tls_dir.join("tls.pem"), &for_executor.certificate_pem).unwrap();
    std::fs::write(tls_dir.join("tls.key"), &for_executor.key_pem).unwrap();
    let (a, heard_by_a, _a) = engine_hearing_registrations(&server).await;
    let (b, heard_by_b, _b) = engine_hearing_registrations(&server).await;

    let executor = runtara_executor::Executor::bind(&runtara_executor::Config {
        listen: "127.0.0.1:0".parse().unwrap(),
        tls_dir,
        server_url: format!("{a}, {b}"),
        advertise_url: None,
        state_dir: state.path().join("state"),
        max_runs: 2,
        run_binary: runner(),
        no_landlock: std::env::var_os("RUNTARA_RUN_TEST_NO_LANDLOCK").is_some(),
        unsandboxed: !cfg!(target_os = "linux"),
        name: None,
        pull: false,
    })
    .await
    .unwrap();
    let registrar = executor.registrar();
    let serving = tokio::spawn(executor.serve());
    let said = |channel: &RunChannel| channel.registrations.lock().unwrap().clone();
    tokio::time::timeout(Duration::from_secs(10), async {
        while said(&heard_by_a).len() < 2 || said(&heard_by_b).len() < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("both engines are told");
    // One executor: the same boot to each.
    let boot = registrar.boot().to_owned();
    for (method, from, _) in said(&heard_by_a).into_iter().chain(said(&heard_by_b)) {
        assert_eq!((method.as_str(), from.as_str()), ("PUT", boot.as_str()));
    }
    assert_eq!(registrar.telling(), {
        let mut both = vec![a.clone(), b.clone()];
        both.sort();
        both
    });

    // Stopping, it tells both.
    serving.abort();
    let _ = serving.await;
    registrar.leave().await;
    for channel in [&heard_by_a, &heard_by_b] {
        let last = said(channel).pop().unwrap();
        assert_eq!(
            (last.0.as_str(), last.1.as_str()),
            ("DELETE", boot.as_str())
        );
    }
}

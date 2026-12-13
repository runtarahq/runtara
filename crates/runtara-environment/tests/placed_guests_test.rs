// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Guests placed ahead of need. Warm compilers ([`WarmCompilers`]): a tenant's compiles go to one compiler
//! placed as the tenant and kept running, which takes them one after another
//! over `/v1/compiles/*`; a compile it cannot take is placed on its own.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::Request;
use runtara_artifact_store::{ArtifactStore, FilesystemArtifactStore};
use runtara_component_host::api_launches::ApiLaunches;
use runtara_core::persistence::memory::InMemoryPersistence;
use runtara_environment::runner::{
    CompileElsewhere, HostServices, LaunchOptions, LaunchWorkflows, Provider, ProviderEnd,
    ProviderRunner, RunChannel, Runner, RunnerParts, WarmCompilers, WarmSettings,
};
use runtara_workflow_api::Binding;
use serde_json::{Value, json};
use tower::ServiceExt;

/// A provider whose every placed guest is a warm compiler: it takes its
/// tenant's compiles until none comes, posting each request back as its
/// outcome.
struct WorkerProvider {
    router: axum::Router,
    placed: Arc<AtomicUsize>,
    ended: Arc<Mutex<Vec<String>>>,
}

async fn call(router: &axum::Router, request: Request<Body>) -> (u16, Vec<u8>) {
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let body = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap()
        .to_vec();
    (status, body)
}

#[async_trait]
impl Provider for WorkerProvider {
    fn name(&self) -> &'static str {
        "workers"
    }
    fn spec(&self, _options: &LaunchOptions, _component_bytes: u64) -> Value {
        json!({})
    }
    fn guest_spec(&self, memory_bytes: u64, lifetime: Duration) -> Option<Value> {
        Some(json!({"wasm_memory_bytes": memory_bytes, "lifetime_seconds": lifetime.as_secs()}))
    }
    async fn stage(&self, _tenant: &str, _bytes: &[u8]) -> Result<String, String> {
        unreachable!("a compiler is not staged")
    }
    async fn place(
        &self,
        spec: Value,
        _artifact: &str,
        binding: &Binding,
    ) -> Result<String, String> {
        assert_eq!(
            binding.tenant_id, "runtara-compiler",
            "kept as the compiler's"
        );
        let credential = spec["channel"]["credential"].as_str().unwrap().to_owned();
        let run = format!("run-{}", self.placed.fetch_add(1, Ordering::SeqCst));
        let (router, ended, id) = (self.router.clone(), self.ended.clone(), run.clone());
        tokio::spawn(async move {
            let bearer = format!("Bearer {credential}");
            let mut took = 0;
            loop {
                let (status, body) = call(
                    &router,
                    Request::get("/v1/compiles/next?wait_ms=300")
                        .header("authorization", &bearer)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await;
                if status != 200 {
                    if took == 0 {
                        // Not a warm compiler: a guest placed on its own,
                        // which reads its one input and posts it back.
                        let (status, input) = call(
                            &router,
                            Request::get("/v1/run/input")
                                .header("authorization", &bearer)
                                .body(Body::empty())
                                .unwrap(),
                        )
                        .await;
                        assert_eq!(status, 200, "a guest of its own reads its input");
                        let outcome =
                            json!({"own": serde_json::from_slice::<Value>(&input).unwrap()});
                        let (status, _body) = call(
                            &router,
                            Request::post("/v1/run/outcome")
                                .header("authorization", &bearer)
                                .header("runtara-outcome", "completed")
                                .header("idempotency-key", "outcome")
                                .body(Body::from(serde_json::to_vec(&outcome).unwrap()))
                                .unwrap(),
                        )
                        .await;
                        assert!(
                            status < 300,
                            "its outcome is taken: {status} {}",
                            String::from_utf8_lossy(&_body)
                        );
                    }
                    break;
                }
                took += 1;
                let next: Value = serde_json::from_slice(&body).unwrap();
                let outcome = serde_json::to_vec(&next["request"]).unwrap();
                let (status, _) = call(
                    &router,
                    Request::post(format!(
                        "/v1/compiles/{}/outcome",
                        next["id"].as_str().unwrap()
                    ))
                    .header("authorization", &bearer)
                    .body(Body::from(outcome))
                    .unwrap(),
                )
                .await;
                assert_eq!(status, 204);
            }
            ended.lock().unwrap().push(id);
        });
        Ok(run)
    }
    async fn stop(&self, _run: &str) {}
    async fn ended(&self, run: &str, timeout: Duration) -> Option<ProviderEnd> {
        if self.ended.lock().unwrap().iter().any(|ended| ended == run) {
            return Some(ProviderEnd::Exited(0));
        }
        tokio::time::sleep(timeout.min(Duration::from_millis(50))).await;
        None
    }
}

fn compile(tenant: &str, n: u64, compiler: &runtara_artifact_store::Digest) -> CompileElsewhere {
    CompileElsewhere {
        tenant_id: tenant.to_owned(),
        compiler: compiler.clone(),
        request: serde_json::to_vec(&json!({"compile": n})).unwrap(),
        components: Default::default(),
        memory_bytes: 64 << 20,
        timeout: Duration::from_secs(10),
        warm: true,
    }
}

#[tokio::test]
async fn a_tenants_compiles_go_to_one_warm_compiler() {
    let dir = tempfile::tempdir().unwrap();
    let artifacts = Arc::new(FilesystemArtifactStore::new(dir.path().join("artifacts")));
    let compiler = artifacts.put(b"\0asm\x01\0\0\0").await.unwrap();
    let runner_artifacts = artifacts.clone();
    let launches = Arc::new(ApiLaunches::default());
    let placed = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(WorkerProvider {
        router: launches.credentialed_router(),
        placed: placed.clone(),
        ended: Arc::default(),
    });
    let runner = ProviderRunner::new(
        provider,
        RunnerParts {
            persistence: Arc::new(InMemoryPersistence::new()),
            event_observer: None,
            services: HostServices::default(),
            artifacts,
        },
        launches,
        2,
    )
    .with_run_channel(RunChannel {
        endpoint: "https://127.0.0.1:1".into(),
        ca_pem: "ca".into(),
        pin: None,
        server_name: None,
    })
    .with_launch_workflows(Arc::new(LaunchWorkflows::default()))
    .with_warm_compilers(Arc::new(WarmCompilers::new(WarmSettings {
        idle: Duration::from_secs(1),
        ..WarmSettings::default()
    })));

    for n in 1..=3 {
        let made = runner
            .compile_elsewhere(compile("acme", n, &compiler))
            .await
            .expect("compiles are placed")
            .expect("compiled");
        let outcome: Value = serde_json::from_slice(&made.outcome).unwrap();
        assert_eq!(outcome, json!({"compile": n}));
    }
    assert_eq!(
        placed.load(Ordering::SeqCst),
        1,
        "one warm compiler took all three"
    );

    // Another tenant's compile goes to a compiler of its own.
    runner
        .compile_elsewhere(compile("beta", 9, &compiler))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(placed.load(Ordering::SeqCst), 2);

    // A guest that is not a compile (the validator) is never handed to the
    // tenant's warm compiler, which runs another guest: it is placed on its
    // own.
    let validator = runner_artifacts
        .put(b"\0asm\x01\0\0\0 validator")
        .await
        .unwrap();
    let mut validation = compile("acme", 7, &validator);
    validation.warm = false;
    let made = runner
        .compile_elsewhere(validation)
        .await
        .expect("guests are placed")
        .expect("validated");
    let outcome: Value = serde_json::from_slice(&made.outcome).unwrap();
    assert_eq!(outcome, json!({"own": {"compile": 7}}));
    assert_eq!(placed.load(Ordering::SeqCst), 3, "placed on its own");

    // A compile by another compiler is not taken by a warm compiler of the
    // first one either.
    let other = runner_artifacts
        .put(b"\0asm\x01\0\0\0 other")
        .await
        .unwrap();
    runner
        .compile_elsewhere(compile("acme", 8, &other))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        placed.load(Ordering::SeqCst),
        4,
        "a warm compiler of its own"
    );
}

/// A provider that keeps what it is offered for prewarm.
struct Offered {
    offers: Arc<Mutex<Vec<(String, String, Value)>>>,
}

#[async_trait]
impl Provider for Offered {
    fn name(&self) -> &'static str {
        "offered"
    }
    fn spec(&self, _options: &LaunchOptions, _component_bytes: u64) -> Value {
        json!({})
    }
    async fn stage(&self, _tenant: &str, bytes: &[u8]) -> Result<String, String> {
        Ok(runtara_artifact_store::Digest::of(bytes)
            .as_str()
            .to_owned())
    }
    async fn place(
        &self,
        _spec: Value,
        _artifact: &str,
        _binding: &Binding,
    ) -> Result<String, String> {
        unreachable!("nothing is placed")
    }
    async fn stop(&self, _run: &str) {}
    async fn ended(&self, _run: &str, _timeout: Duration) -> Option<ProviderEnd> {
        None
    }
    async fn prewarm(&self, tenant: &str, artifact: &str, channel: Value) {
        self.offers
            .lock()
            .unwrap()
            .push((tenant.to_owned(), artifact.to_owned(), channel));
    }
}

#[tokio::test]
async fn a_prewarmed_workflow_is_offered_with_a_credential_that_fetches_it() {
    let dir = tempfile::tempdir().unwrap();
    let artifacts = Arc::new(FilesystemArtifactStore::new(dir.path().join("artifacts")));
    let workflow = artifacts.put(b"\0asm\x01\0\0\0 workflow").await.unwrap();
    let launches = Arc::new(ApiLaunches::default());
    let workflows = Arc::new(LaunchWorkflows::default());
    let offers = Arc::new(Mutex::new(Vec::new()));
    let runner = ProviderRunner::new(
        Arc::new(Offered {
            offers: offers.clone(),
        }),
        RunnerParts {
            persistence: Arc::new(InMemoryPersistence::new()),
            event_observer: None,
            services: HostServices::default(),
            artifacts,
        },
        launches.clone(),
        1,
    )
    .with_run_channel(RunChannel {
        endpoint: "https://127.0.0.1:1".into(),
        ca_pem: "ca".into(),
        pin: None,
        server_name: None,
    })
    .with_launch_workflows(workflows.clone());

    runner.prewarm("acme", &workflow).await;

    let (tenant, artifact, channel) = offers.lock().unwrap().pop().expect("offered");
    assert_eq!(tenant, "acme");
    assert_eq!(artifact, workflow.as_str());
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "authorization",
        format!("Bearer {}", channel["credential"].as_str().unwrap())
            .parse()
            .unwrap(),
    );
    let binding = launches.credential_launch(&headers).expect("a credential");
    assert_eq!(binding.tenant_id, "acme");
    let fetched = workflows
        .get(&binding.launch_id, workflow.as_str())
        .await
        .unwrap()
        .expect("the workflow is served to it");
    assert_eq!(fetched, b"\0asm\x01\0\0\0 workflow");
}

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

/// SYN-998: a freshly started runner with an empty local cache fetches placed
/// compiler and validator guests through `LaunchWorkflows::get` even after
/// multiple artifact GC cycles past the grace period.
#[tokio::test]
async fn fresh_runner_fetches_compile_and_validate_guests_after_gc_cycles() {
    use runtara_artifact_store::Manifest;
    use std::time::SystemTime;

    type FetchedGuests = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

    struct FetchingProvider {
        router: axum::Router,
        workflows: Arc<LaunchWorkflows>,
        fetched: FetchedGuests,
        placed: Arc<AtomicUsize>,
        ended: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait]
    impl Provider for FetchingProvider {
        fn name(&self) -> &'static str {
            "fetching"
        }
        fn spec(&self, _options: &LaunchOptions, _component_bytes: u64) -> Value {
            json!({})
        }
        fn guest_spec(&self, memory_bytes: u64, lifetime: Duration) -> Option<Value> {
            Some(json!({"wasm_memory_bytes": memory_bytes, "lifetime_seconds": lifetime.as_secs()}))
        }
        async fn stage(&self, _tenant: &str, _bytes: &[u8]) -> Result<String, String> {
            unreachable!("guests are fetched from LaunchWorkflows")
        }
        async fn place(
            &self,
            spec: Value,
            artifact: &str,
            binding: &Binding,
        ) -> Result<String, String> {
            // Simulate a fresh runner with an empty cache fetching the guest
            // via LaunchWorkflows::get (the handler behind GET /executor/v1/artifacts/{digest}).
            let bytes = self
                .workflows
                .get(&binding.launch_id, artifact)
                .await?
                .ok_or_else(|| format!("404 Not Found fetching guest {artifact}"))?;
            self.fetched
                .lock()
                .unwrap()
                .push((artifact.to_owned(), bytes));

            let credential = spec["channel"]["credential"].as_str().unwrap().to_owned();
            let run = format!("run-{}", self.placed.fetch_add(1, Ordering::SeqCst));
            let (router, ended, id) = (self.router.clone(), self.ended.clone(), run.clone());
            tokio::spawn(async move {
                let bearer = format!("Bearer {credential}");
                let (status, input) = call(
                    &router,
                    Request::get("/v1/run/input")
                        .header("authorization", &bearer)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await;
                assert_eq!(status, 200);
                let (status, _) = call(
                    &router,
                    Request::post("/v1/run/outcome")
                        .header("authorization", &bearer)
                        .header("runtara-outcome", "completed")
                        .header("idempotency-key", "outcome")
                        .body(Body::from(input))
                        .unwrap(),
                )
                .await;
                assert!(status < 300);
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

    let dir = tempfile::tempdir().unwrap();
    let artifacts = Arc::new(FilesystemArtifactStore::new(dir.path().join("artifacts")));
    let compiler_bytes = b"\0asm\x01\0\0\0 compile-guest";
    let validator_bytes = b"\0asm\x01\0\0\0 validate-placed";

    let compiler = artifacts.put(compiler_bytes).await.unwrap();
    artifacts
        .put_manifest(
            "platform/guests/runtara-compile-guest.json",
            &Manifest::new(
                compiler.clone(),
                br#"{"guest":"runtara-compile-guest.wasm"}"#,
            )
            .unwrap(),
        )
        .await
        .unwrap();

    let validator = artifacts.put(validator_bytes).await.unwrap();
    artifacts
        .put_manifest(
            "platform/guests/runtara-validate-placed.json",
            &Manifest::new(
                validator.clone(),
                br#"{"guest":"runtara-validate-placed.wasm"}"#,
            )
            .unwrap(),
        )
        .await
        .unwrap();

    let orphan = artifacts.put(b"\0asm orphan").await.unwrap();

    // Run multiple GC sweeps well past the 24h grace period.
    for _ in 0..3 {
        let future = SystemTime::now() + Duration::from_secs(72 * 3600);
        let plan = runtara_artifact_store::gc::plan(
            artifacts.as_ref(),
            Duration::from_secs(24 * 3600),
            future,
        )
        .await
        .unwrap();
        for key in &plan.records {
            artifacts.delete_manifest(key).await.unwrap();
        }
        for digest in &plan.blobs {
            artifacts.delete(digest).await.unwrap();
        }
    }
    assert!(
        !artifacts.exists(&orphan).await.unwrap(),
        "orphan was collected"
    );

    // Fresh runner places both a compile and a validation; each fetches its
    // guest from LaunchWorkflows with an empty cache.
    let launches = Arc::new(ApiLaunches::default());
    let workflows = Arc::new(LaunchWorkflows::default());
    let fetched = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(FetchingProvider {
        router: launches.credentialed_router(),
        workflows: workflows.clone(),
        fetched: fetched.clone(),
        placed: Arc::new(AtomicUsize::new(0)),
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
    .with_launch_workflows(workflows);

    let mut comp = compile("acme", 1, &compiler);
    comp.warm = false;
    let out = runner
        .compile_elsewhere(comp)
        .await
        .expect("compile placed")
        .expect("compile succeeded after GC");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.outcome).unwrap(),
        json!({"compile": 1})
    );

    let mut val = compile("acme", 2, &validator);
    val.warm = false;
    let out = runner
        .compile_elsewhere(val)
        .await
        .expect("validation placed")
        .expect("validation succeeded after GC");
    assert_eq!(
        serde_json::from_slice::<Value>(&out.outcome).unwrap(),
        json!({"compile": 2})
    );

    let fetched = fetched.lock().unwrap();
    assert_eq!(fetched.len(), 2);
    assert_eq!(
        fetched[0],
        (compiler.as_str().to_owned(), compiler_bytes.to_vec())
    );
    assert_eq!(
        fetched[1],
        (validator.as_str().to_owned(), validator_bytes.to_vec())
    );
}

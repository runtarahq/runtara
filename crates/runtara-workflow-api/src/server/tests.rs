use std::collections::HashMap;
use std::sync::Mutex;

use axum::body::to_bytes;
use axum::http::Request as HttpRequest;
use tower::ServiceExt;

use super::*;
use crate::Wake;

#[derive(Default)]
struct FakeRun {
    finished: bool,
    fenced: bool,
    /// The launch paused the run itself.
    released: bool,
    outcomes: Vec<PostedOutcome>,
    deadline: Option<u64>,
    checkpoints: HashMap<String, Vec<u8>>,
    retries: Vec<(String, u32, Option<String>)>,
    signal: Option<LifecycleSignal>,
    acked: Vec<(String, String)>,
    custom: Option<Vec<u8>>,
    /// Polls of the custom signal left before it shows up.
    events: Vec<Event>,
    heartbeats: u32,
    breakpoints: Vec<u64>,
    tasks: Vec<(crate::TaskStart, Vec<u8>)>,
    task_done: bool,
    task_calls: Vec<String>,
    /// The next checkpoint write finds another launch holding the run.
    superseded_on_write: bool,
}

#[derive(Default)]
struct FakeBackend {
    run: Mutex<FakeRun>,
}

#[async_trait]
impl WorkflowApiBackend for FakeBackend {
    async fn launch_state(&self, _binding: &Binding) -> Result<LaunchState, ApiError> {
        let run = self.run.lock().unwrap();
        Ok(if run.fenced {
            LaunchState::Fenced
        } else if run.released {
            LaunchState::Released
        } else if run.finished {
            LaunchState::Finished
        } else {
            LaunchState::Active
        })
    }

    async fn run_info(&self, binding: &Binding) -> Result<RunInfo, ApiError> {
        Ok(RunInfo {
            instance_id: binding.instance_id.clone(),
            tenant_id: binding.tenant_id.clone(),
            workflow_id: Some("wf-1".into()),
            version: Some(3),
            attempt: None,
            launch_kind: "fresh".into(),
            debug: false,
            dry_run: false,
            deadline_ms: None,
            api_version: crate::api_version(),
            capability_id: None,
        })
    }

    async fn run_input(&self, _binding: &Binding) -> Result<Vec<u8>, ApiError> {
        Ok(br#"{"data":{"x":1},"variables":{}}"#.to_vec())
    }

    async fn post_outcome(
        &self,
        _binding: &Binding,
        outcome: PostedOutcome,
    ) -> Result<(), ApiError> {
        let mut run = self.run.lock().unwrap();
        if run.finished {
            return Err(ApiError::new(ErrorCode::Finished, "already finished"));
        }
        run.outcomes.push(outcome);
        run.finished = true;
        Ok(())
    }

    async fn set_deadline(&self, _binding: &Binding, abort_after_ms: u64) -> Result<(), ApiError> {
        self.run.lock().unwrap().deadline = Some(abort_after_ms);
        Ok(())
    }

    async fn get_checkpoint(&self, _: &Binding, id: &str) -> Result<Option<Vec<u8>>, ApiError> {
        Ok(self.run.lock().unwrap().checkpoints.get(id).cloned())
    }

    async fn has_checkpoints(&self, _: &Binding) -> Result<Option<bool>, ApiError> {
        Ok(Some(!self.run.lock().unwrap().checkpoints.is_empty()))
    }

    async fn put_checkpoint(
        &self,
        _: &Binding,
        id: &str,
        state: Vec<u8>,
    ) -> Result<CheckpointWrite, ApiError> {
        let mut run = self.run.lock().unwrap();
        if run.superseded_on_write {
            // As the host does: the store refuses the write and the launch
            // is fenced from then on.
            run.fenced = true;
            return Err(ApiError::new(ErrorCode::Unavailable, "superseded"));
        }
        let stored = !run.checkpoints.contains_key(id);
        let state = run
            .checkpoints
            .entry(id.to_string())
            .or_insert(state)
            .clone();
        Ok(CheckpointWrite {
            stored,
            state,
            pending_signal: run.signal.clone(),
            custom_signal: run.custom.as_ref().map(|_| CustomSignalNotice {
                signal_id: "sig-1".into(),
                checkpoint_id: id.to_string(),
            }),
        })
    }

    async fn record_retry_attempt(
        &self,
        _: &Binding,
        id: &str,
        attempt: u32,
        error: Option<String>,
    ) -> Result<(), ApiError> {
        self.run
            .lock()
            .unwrap()
            .retries
            .push((id.to_string(), attempt, error));
        Ok(())
    }

    async fn poll_lifecycle_signal(
        &self,
        _: &Binding,
    ) -> Result<Option<LifecycleSignal>, ApiError> {
        Ok(self.run.lock().unwrap().signal.clone())
    }

    async fn ack_lifecycle_signal(
        &self,
        _: &Binding,
        command_id: &str,
        signal_type: &str,
    ) -> Result<bool, ApiError> {
        let mut run = self.run.lock().unwrap();
        run.acked
            .push((command_id.to_string(), signal_type.to_string()));
        Ok(run.signal.take().is_some())
    }

    async fn lifecycle_cancelled(&self, _: &Binding) -> Result<bool, ApiError> {
        let mut run = self.run.lock().unwrap();
        if run
            .signal
            .as_ref()
            .is_some_and(|s| s.signal_type == "cancel")
        {
            let signal = run.signal.take().unwrap();
            run.acked.push((signal.command_id, signal.signal_type));
            return Ok(true);
        }
        Ok(false)
    }

    async fn now_ms(&self, _: &Binding) -> Result<u64, ApiError> {
        Ok(1_730_000_000_000)
    }

    async fn breakpoint(&self, _: &Binding, wait_ms: u64) -> Result<(), ApiError> {
        self.run.lock().unwrap().breakpoints.push(wait_ms);
        Ok(())
    }
    async fn heartbeat(&self, _: &Binding) -> Result<(), ApiError> {
        self.run.lock().unwrap().heartbeats += 1;
        Ok(())
    }

    async fn append_events(&self, _: &Binding, events: Vec<Event>) -> Result<(), ApiError> {
        self.run.lock().unwrap().events.extend(events);
        Ok(())
    }
    async fn start_task(
        &self,
        _: &Binding,
        start: crate::TaskStart,
        input: Vec<u8>,
    ) -> Result<crate::TaskStarted, ApiError> {
        let mut run = self.run.lock().unwrap();
        run.tasks.push((start, input));
        Ok(crate::TaskStarted {
            task_id: format!("task-{}", run.tasks.len()),
            instance_id: None,
        })
    }
    async fn task_outcome(
        &self,
        _: &Binding,
        task_id: &str,
        wait_ms: u64,
    ) -> Result<Option<crate::TaskOutcome>, ApiError> {
        let mut run = self.run.lock().unwrap();
        run.task_calls.push(format!("outcome {task_id} {wait_ms}"));
        Ok(run
            .task_done
            .then(|| crate::TaskOutcome::Completed(b"42".to_vec())))
    }
    async fn release_task(&self, _: &Binding, task_id: &str) -> Result<(), ApiError> {
        self.run
            .lock()
            .unwrap()
            .task_calls
            .push(format!("release {task_id}"));
        Ok(())
    }
}

fn binding() -> Binding {
    Binding {
        tenant_id: "tenant-a".into(),
        instance_id: "instance-1".into(),
        launch_id: "launch-1".into(),
        root_lease_epoch: 7,
    }
}

fn app(backend: Arc<FakeBackend>) -> Router {
    router(WorkflowApiState {
        backend,
        receipts: Arc::new(MemoryReceiptStore::default()),
        limiter: None,
        caps: Caps::default(),
    })
}

fn request(method: &str, path: &str) -> axum::http::request::Builder {
    HttpRequest::builder()
        .method(method)
        .uri(path)
        .extension(binding())
}

async fn send(app: &Router, request: HttpRequest<Body>) -> (StatusCode, HeaderMap, Bytes) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, headers, body)
}

fn error_code(body: &Bytes) -> String {
    serde_json::from_slice::<serde_json::Value>(body).unwrap()["code"]
        .as_str()
        .unwrap()
        .to_string()
}

fn outcome(kind: &str, key: &str, body: &str) -> HttpRequest<Body> {
    request("POST", "/v1/run/outcome")
        .header(headers::OUTCOME, kind)
        .header(headers::IDEMPOTENCY_KEY, key)
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn a_request_without_a_binding_is_denied() {
    let app = app(Arc::default());
    let request = HttpRequest::builder()
        .uri("/v1/run")
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = send(&app, request).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(error_code(&body), "denied");
}

#[tokio::test]
async fn run_info_comes_from_the_binding() {
    let app = app(Arc::default());
    let (status, headers, body) = send(
        &app,
        request("GET", "/v1/run")
            .header(headers::API_VERSION, "1.0")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "application/json");
    let info: RunInfo = serde_json::from_slice(&body).unwrap();
    assert_eq!(info.instance_id, "instance-1");
    assert_eq!(info.tenant_id, "tenant-a");
}

#[tokio::test]
async fn an_unknown_major_version_is_unsupported() {
    let app = app(Arc::default());
    let (status, _, body) = send(
        &app,
        request("GET", "/v1/run")
            .header(headers::API_VERSION, "2.0")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(error_code(&body), "unsupported");
}

#[tokio::test]
async fn input_is_raw_bytes() {
    let app = app(Arc::default());
    let (status, headers, body) = send(
        &app,
        request("GET", "/v1/run/input").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "application/octet-stream");
    assert_eq!(&body[..], br#"{"data":{"x":1},"variables":{}}"#);
}

#[tokio::test]
async fn writes_need_an_idempotency_key() {
    let app = app(Arc::default());
    let request = request("POST", "/v1/run/outcome")
        .header(headers::OUTCOME, "completed")
        .body(Body::from("{}"))
        .unwrap();
    let (status, _, body) = send(&app, request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&body), "invalid");
}

#[tokio::test]
async fn an_outcome_finishes_the_run_and_a_retry_replays_its_receipt() {
    let backend = Arc::new(FakeBackend::default());
    let app = app(backend.clone());

    let (status, _, _) = send(&app, outcome("completed", "k1", r#"{"ok":true}"#)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        backend.run.lock().unwrap().outcomes,
        vec![PostedOutcome::Completed(br#"{"ok":true}"#.to_vec())]
    );

    // A network retry of the same request gets the stored answer, not
    // `finished`, and the backend sees the outcome once.
    let (status, _, _) = send(&app, outcome("completed", "k1", r#"{"ok":true}"#)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(backend.run.lock().unwrap().outcomes.len(), 1);

    // The same key with a different request is a conflict.
    let (status, _, body) = send(&app, outcome("completed", "k1", r#"{"ok":false}"#)).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_code(&body), "replay-conflict");

    // After the outcome only `GET /v1/run` is served.
    let (status, _, body) = send(
        &app,
        request("GET", "/v1/run/input").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_code(&body), "finished");
    let (status, _, _) = send(&app, request("GET", "/v1/run").body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn a_fenced_launch_is_refused_everywhere() {
    let backend = Arc::new(FakeBackend::default());
    backend.run.lock().unwrap().fenced = true;
    let app = app(backend.clone());
    for request in [
        request("GET", "/v1/run").body(Body::empty()).unwrap(),
        outcome("completed", "k1", "{}"),
    ] {
        let (status, _, body) = send(&app, request).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(error_code(&body), "fenced");
    }
    assert!(backend.run.lock().unwrap().outcomes.is_empty());
}

/// A launch that paused its run itself is served only its outcome post.
#[tokio::test]
async fn a_launch_that_released_its_run_may_only_post_its_outcome() {
    let backend = Arc::new(FakeBackend::default());
    backend.run.lock().unwrap().released = true;
    let app = app(backend.clone());
    let (status, _, body) =
        send(&app, request("GET", "/v1/run").body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_code(&body), "fenced");
    let (status, _, _) = send(
        &app,
        outcome("suspended", "k1", r#"{"wakes":[{"onResume":true}]}"#),
    )
    .await;
    assert!(status.is_success(), "{status}");
    assert_eq!(backend.run.lock().unwrap().outcomes.len(), 1);
}

#[tokio::test]
async fn a_write_refused_for_another_owner_is_fenced_not_retryable() {
    let backend = Arc::new(FakeBackend::default());
    backend.run.lock().unwrap().superseded_on_write = true;
    let app = app(backend.clone());
    let (status, _, body) = send(&app, write("PUT", "/v1/checkpoints/c", "k1", "s")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_code(&body), "fenced");
    let (status, _, body) =
        send(&app, request("GET", "/v1/run").body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_code(&body), "fenced");
}

#[tokio::test]
async fn suspensions_are_checked_against_the_caps() {
    let backend = Arc::new(FakeBackend::default());
    let app = app(backend.clone());

    let (status, _, _) = send(&app, outcome("suspended", "k1", r#"{"wakes":[]}"#)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let many = serde_json::json!({"wakes": vec![serde_json::json!({"at": 1}); 17]});
    let (status, _, body) = send(&app, outcome("suspended", "k2", &many.to_string())).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(error_code(&body), "too-large");

    let (status, _, _) = send(
        &app,
        outcome(
            "suspended",
            "k3",
            r#"{"wakes":[{"at":5},{"onResume":true}]}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        backend.run.lock().unwrap().outcomes,
        vec![PostedOutcome::Suspended(Suspension {
            wakes: vec![Wake::At(5), Wake::OnResume]
        })]
    );
}

#[tokio::test]
async fn a_failed_outcome_carries_error_info() {
    let backend = Arc::new(FakeBackend::default());
    let app = app(backend.clone());
    let body = r#"{"code":"E1","message":"boom","category":"permanent","severity":"error","retryable":false}"#;
    let (status, _, _) = send(&app, outcome("failed", "k1", body)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    match &backend.run.lock().unwrap().outcomes[0] {
        PostedOutcome::Failed(info) => assert_eq!(info.code, "E1"),
        other => panic!("{other:?}"),
    }

    let (status, _, _) = send(&app, outcome("cancelled", "k2", "{}")).await;
    assert_eq!(status, StatusCode::CONFLICT, "finished before kind check");
}

#[tokio::test]
async fn deadline_can_be_set() {
    let backend = Arc::new(FakeBackend::default());
    let app = app(backend.clone());
    let request = request("PUT", "/v1/run/deadline")
        .header(headers::IDEMPOTENCY_KEY, "d1")
        .body(Body::from(r#"{"abortAfterMs":1500}"#))
        .unwrap();
    let (status, _, _) = send(&app, request).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(backend.run.lock().unwrap().deadline, Some(1500));
}

#[tokio::test]
async fn endpoints_not_served_yet_are_unsupported() {
    let app = app(Arc::default());
    let (status, _, body) = send(
        &app,
        request("GET", "/v1/state/x").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(error_code(&body), "unsupported");
}

#[tokio::test]
async fn retryable_failures_are_not_remembered() {
    struct Flaky(Mutex<u32>);
    #[async_trait]
    impl WorkflowApiBackend for Flaky {
        async fn launch_state(&self, _: &Binding) -> Result<LaunchState, ApiError> {
            Ok(LaunchState::Active)
        }
        async fn run_info(&self, _: &Binding) -> Result<RunInfo, ApiError> {
            unreachable!()
        }
        async fn run_input(&self, _: &Binding) -> Result<Vec<u8>, ApiError> {
            unreachable!()
        }
        async fn post_outcome(&self, _: &Binding, _: PostedOutcome) -> Result<(), ApiError> {
            let mut calls = self.0.lock().unwrap();
            *calls += 1;
            if *calls == 1 {
                Err(ApiError::new(ErrorCode::Unavailable, "try again"))
            } else {
                Ok(())
            }
        }
        async fn set_deadline(&self, _: &Binding, _: u64) -> Result<(), ApiError> {
            unreachable!()
        }
    }
    let flaky = Arc::new(Flaky(Mutex::new(0)));
    let app = router(WorkflowApiState {
        backend: flaky.clone(),
        receipts: Arc::new(MemoryReceiptStore::default()),
        limiter: None,
        caps: Caps::default(),
    });
    let (status, _, _) = send(&app, outcome("completed", "k1", "{}")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _, _) = send(&app, outcome("completed", "k1", "{}")).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(*flaky.0.lock().unwrap(), 2);
}

#[tokio::test]
async fn wake_ids_are_checked() {
    let app = app(Arc::default());
    let long = "w".repeat(Caps::default().wait_id_bytes + 1);
    let cases = [
        (
            r#"{"wakes":[{"instances":""}]}"#.to_string(),
            StatusCode::BAD_REQUEST,
        ),
        (
            format!(r#"{{"wakes":[{{"instances":"{long}"}}]}}"#),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
        (
            r#"{"wakes":[{"onSignal":{"checkpointId":""}}]}"#.to_string(),
            StatusCode::BAD_REQUEST,
        ),
        (
            r#"{"wakes":[{"at":1}],"extra":true}"#.to_string(),
            StatusCode::BAD_REQUEST,
        ),
    ];
    for (n, (body, status)) in cases.into_iter().enumerate() {
        let (got, _, _) = send(&app, outcome("suspended", &format!("k{n}"), &body)).await;
        assert_eq!(got, status, "{body}");
    }
}

fn write(method: &str, path: &str, key: &str, body: &str) -> HttpRequest<Body> {
    request(method, path)
        .header(headers::IDEMPOTENCY_KEY, key)
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn checkpoints_keep_the_first_committed_state() {
    let backend = Arc::new(FakeBackend::default());
    let app = app(backend.clone());
    // A durability key, as it is: one path segment, never encoded.
    let key = "rows~1.charge_e7";
    let path = format!("/v1/checkpoints/{key}");

    let (status, _, body) = send(&app, request("GET", &path).body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error_code(&body), "not-found");

    let (status, headers, body) = send(&app, write("PUT", &path, "c1", "first")).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(&body[..], b"first");
    assert!(!headers.contains_key(headers::PENDING_SIGNAL));

    let (status, _, body) = send(&app, write("PUT", &path, "c2", "second")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], b"first", "the first committed state wins");

    let (status, _, body) = send(&app, request("GET", &path).body(Body::empty()).unwrap()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], b"first");
    assert!(backend.run.lock().unwrap().checkpoints.contains_key(key));

    let (status, _, _) = send(&app, write("PUT", &path, "c3", "")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// A path segment that is not a durability key, an encoded one among them,
/// is refused as `invalid` with the error envelope on every route that takes
/// a key, before the backend is asked.
#[tokio::test]
async fn a_segment_that_is_not_a_key_is_refused_with_the_envelope() {
    let backend = Arc::new(FakeBackend::default());
    let app = app(backend.clone());
    let mut n = 0;
    for segment in [
        "step%2F1",
        "Step",
        "a%20b",
        "rows~01.charge",
        "charge_x1",
        "g%2F1%2F0",
    ] {
        for (method, path) in [
            ("GET", format!("/v1/checkpoints/{segment}")),
            ("PUT", format!("/v1/checkpoints/{segment}")),
            ("POST", format!("/v1/checkpoints/{segment}/retry-attempts")),
            ("GET", format!("/v1/state/{segment}")),
            ("PATCH", format!("/v1/state/{segment}")),
            ("PUT", format!("/v1/inputs/{segment}")),
            ("GET", format!("/v1/inputs/{segment}")),
            ("DELETE", format!("/v1/inputs/{segment}")),
            ("PUT", format!("/v1/waits/{segment}")),
            ("DELETE", format!("/v1/waits/{segment}")),
        ] {
            n += 1;
            let idempotency = format!("k-{n}");
            let (status, _, body) = send(&app, write(method, &path, &idempotency, "{}")).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{method} {path}");
            assert_eq!(error_code(&body), "invalid", "{method} {path}");
        }
    }
    assert!(backend.run.lock().unwrap().checkpoints.is_empty());
}

#[tokio::test]
async fn a_fresh_run_is_told_with_its_input_that_it_has_no_checkpoint() {
    let backend = Arc::new(FakeBackend::default());
    let app = app(backend.clone());
    let input = || request("GET", "/v1/run/input").body(Body::empty()).unwrap();

    let (status, headers, _) = send(&app, input()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[headers::CHECKPOINTS], "none");
    assert_eq!(headers[headers::LIFECYCLE], "none");

    // A run with a checkpoint (a resumed one) is told nothing.
    send(&app, write("PUT", "/v1/checkpoints/step", "k1", "s")).await;
    let (status, headers, _) = send(&app, input()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!headers.contains_key(headers::CHECKPOINTS));
    assert!(!headers.contains_key(headers::LIFECYCLE));
}

#[tokio::test]
async fn a_missed_lookup_tells_a_run_without_checkpoints_so() {
    let backend = Arc::new(FakeBackend::default());
    let app = app(backend.clone());
    let get = |path: &str| request("GET", path).body(Body::empty()).unwrap();

    // A fresh run: no checkpoint and no lifecycle signal pending.
    let (status, headers, _) = send(&app, get("/v1/checkpoints/step")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(headers[headers::CHECKPOINTS], "none");
    assert_eq!(headers[headers::LIFECYCLE], "none");

    // A pending lifecycle signal is not answered for.
    backend.run.lock().unwrap().signal = Some(LifecycleSignal {
        signal_type: "pause".into(),
        command_id: "cmd-1".into(),
        payload: Vec::new(),
        checkpoint_id: None,
    });
    let (_, headers, _) = send(&app, get("/v1/checkpoints/step")).await;
    assert_eq!(headers[headers::CHECKPOINTS], "none");
    assert!(!headers.contains_key(headers::LIFECYCLE));

    // Once the run has a checkpoint, a miss says nothing more.
    send(&app, write("PUT", "/v1/checkpoints/step", "k1", "s")).await;
    let (status, headers, _) = send(&app, get("/v1/checkpoints/other")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!headers.contains_key(headers::CHECKPOINTS));
    assert!(!headers.contains_key(headers::LIFECYCLE));
}

#[tokio::test]
async fn a_checkpoint_announces_pending_signals_without_payloads() {
    let backend = Arc::new(FakeBackend::default());
    {
        let mut run = backend.run.lock().unwrap();
        run.signal = Some(LifecycleSignal {
            signal_type: "cancel".into(),
            command_id: "cmd-1".into(),
            payload: b"secret-ish payload".to_vec(),
            checkpoint_id: None,
        });
        run.custom = Some(b"answer".to_vec());
    }
    let app = app(backend);
    let (_, headers, _) = send(&app, write("PUT", "/v1/checkpoints/c", "k1", "s")).await;
    let pending: serde_json::Value =
        serde_json::from_str(headers[headers::PENDING_SIGNAL].to_str().unwrap()).unwrap();
    assert_eq!(
        pending,
        serde_json::json!({"signalType": "cancel", "commandId": "cmd-1"})
    );
    let custom: serde_json::Value =
        serde_json::from_str(headers[headers::CUSTOM_SIGNAL].to_str().unwrap()).unwrap();
    assert_eq!(
        custom,
        serde_json::json!({"signalId": "sig-1", "checkpointId": "c"})
    );
}

#[tokio::test]
async fn lifecycle_signals_are_polled_then_acknowledged() {
    let backend = Arc::new(FakeBackend::default());
    let app = app(backend.clone());
    let (status, _, _) = send(
        &app,
        request("GET", "/v1/signals/lifecycle")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    backend.run.lock().unwrap().signal = Some(LifecycleSignal {
        signal_type: "pause".into(),
        command_id: "cmd-7".into(),
        payload: b"{}".to_vec(),
        checkpoint_id: Some("c".into()),
    });
    let (status, headers, body) = send(
        &app,
        request("GET", "/v1/signals/lifecycle")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], b"{}");
    let notice: serde_json::Value =
        serde_json::from_str(headers[headers::SIGNAL].to_str().unwrap()).unwrap();
    assert_eq!(notice["commandId"], "cmd-7");
    assert_eq!(notice["checkpointId"], "c");

    let (status, _, body) = send(
        &app,
        write(
            "POST",
            "/v1/signals/lifecycle/cmd-7/ack",
            "a1",
            r#"{"signalType":"pause"}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], br#"{"applied":true}"#);
    assert_eq!(
        backend.run.lock().unwrap().acked,
        vec![("cmd-7".to_string(), "pause".to_string())]
    );
}

/// A run waiting on its calls asks whether it is cancelled, for up to
/// `waitMs`: a cancel made meanwhile is heard as it comes, and acknowledged.
#[tokio::test]
async fn a_cancel_made_while_the_run_waits_is_heard_as_it_comes() {
    let backend = Arc::new(FakeBackend::default());
    let app = app(backend.clone());
    let cancelled = |wait_ms: u64| {
        write(
            "POST",
            &format!("/v1/signals/lifecycle/cancelled?waitMs={wait_ms}"),
            &format!("c{wait_ms}"),
            "",
        )
    };

    // Nothing comes: it says so once the wait is over.
    let (status, _, body) = send(&app, cancelled(300)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], br#"{"cancelled":false}"#);

    let later = backend.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        later.run.lock().unwrap().signal = Some(LifecycleSignal {
            signal_type: "cancel".into(),
            command_id: "cmd-9".into(),
            payload: Vec::new(),
            checkpoint_id: None,
        });
    });
    let asked = std::time::Instant::now();
    let (status, _, body) = send(&app, cancelled(20_000)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], br#"{"cancelled":true}"#);
    assert!(
        asked.elapsed() < std::time::Duration::from_secs(5),
        "{:?}",
        asked.elapsed()
    );
    assert_eq!(
        backend.run.lock().unwrap().acked,
        vec![("cmd-9".to_string(), "cancel".to_string())]
    );
}

#[tokio::test]
async fn time_heartbeat_and_retry_attempts() {
    let backend = Arc::new(FakeBackend::default());
    let app = app(backend.clone());
    let (status, _, body) = send(
        &app,
        request("GET", "/v1/time").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], br#"{"nowMs":1730000000000}"#);

    let (status, _, _) = send(&app, write("POST", "/v1/heartbeat", "h1", "")).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(backend.run.lock().unwrap().heartbeats, 1);

    let (status, _, _) = send(
        &app,
        write("POST", "/v1/debug/breakpoint", "b1", r#"{"waitMs":0}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(backend.run.lock().unwrap().breakpoints, [0]);

    let (status, _, _) = send(
        &app,
        write(
            "POST",
            "/v1/checkpoints/c/retry-attempts",
            "r1",
            r#"{"attemptNumber":2,"errorMessage":"boom"}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        backend.run.lock().unwrap().retries,
        vec![("c".to_string(), 2, Some("boom".to_string()))]
    );
}

#[tokio::test]
async fn events_are_ndjson_within_the_caps() {
    let backend = Arc::new(FakeBackend::default());
    let app = app(backend.clone());
    let batch =
        "{\"kind\":\"step_debug_start\",\"payload\":{\"stepId\":\"a\"}}\n\n{\"kind\":\"custom\"}\n";
    let (status, _, _) = send(&app, write("POST", "/v1/events", "e1", batch)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let events = backend.run.lock().unwrap().events.clone();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].kind, "step_debug_start");
    assert_eq!(events[0].payload["stepId"], "a");
    assert_eq!(events[1].payload, serde_json::Value::Null);

    let (status, _, _) = send(&app, write("POST", "/v1/events", "e2", "not json\n")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let small = router(WorkflowApiState {
        backend: backend.clone(),
        receipts: Arc::new(MemoryReceiptStore::default()),
        limiter: None,
        caps: Caps {
            event_batch_lines: 1,
            ..Caps::default()
        },
    });
    let (status, _, _) = send(&small, write("POST", "/v1/events", "e3", batch)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn services_a_backend_does_not_serve_are_unsupported() {
    struct Minimal;
    #[async_trait]
    impl WorkflowApiBackend for Minimal {
        async fn launch_state(&self, _: &Binding) -> Result<LaunchState, ApiError> {
            Ok(LaunchState::Active)
        }
        async fn run_info(&self, _: &Binding) -> Result<RunInfo, ApiError> {
            unreachable!()
        }
        async fn run_input(&self, _: &Binding) -> Result<Vec<u8>, ApiError> {
            unreachable!()
        }
        async fn post_outcome(&self, _: &Binding, _: PostedOutcome) -> Result<(), ApiError> {
            unreachable!()
        }
        async fn set_deadline(&self, _: &Binding, _: u64) -> Result<(), ApiError> {
            unreachable!()
        }
    }
    let app = router(WorkflowApiState {
        backend: Arc::new(Minimal),
        receipts: Arc::new(MemoryReceiptStore::default()),
        limiter: None,
        caps: Caps::default(),
    });
    let (status, _, body) = send(
        &app,
        request("GET", "/v1/time").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(error_code(&body), "unsupported");
}

#[tokio::test]
async fn a_state_patch_must_be_an_object() {
    let app = app(Arc::default());
    for body in ["[1,2]", "\"x\"", "not json"] {
        let (status, _, response) = send(
            &app,
            write("PATCH", "/v1/state/k", &format!("p-{body}"), body),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(error_code(&response), "invalid");
    }
    // An object reaches the backend, which this fake does not serve.
    let (status, _, _) = send(&app, write("PATCH", "/v1/state/k", "p-ok", r#"{"a":1}"#)).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
}

#[tokio::test]
async fn an_input_registration_names_its_own_input() {
    let app = app(Arc::default());
    let (status, _, body) = send(
        &app,
        write(
            "PUT",
            "/v1/inputs/approve",
            "i1",
            r#"{"descriptor":{"signal_id":"other"}}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&body), "invalid");
    // A matching registration reaches the backend, which this fake does not serve.
    let (status, _, _) = send(
        &app,
        write(
            "PUT",
            "/v1/inputs/approve",
            "i2",
            r#"{"descriptor":{"signal_id":"approve"},"deadlineMs":5}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
}

#[test]
fn input_reads_are_tagged_by_state() {
    assert_eq!(
        serde_json::to_value(crate::InputRead::Open).unwrap(),
        serde_json::json!({"state": "open"})
    );
    assert_eq!(
        serde_json::to_value(crate::InputRead::Accepted {
            value: serde_json::json!({"ok": true}),
            note: None,
            answered_by: None,
            accepted_at: None,
        })
        .unwrap(),
        serde_json::json!({"state": "accepted", "value": {"ok": true}})
    );
    assert_eq!(
        serde_json::to_value(crate::InputRead::Accepted {
            value: serde_json::json!({"ok": true}),
            note: Some("approved by lead".into()),
            answered_by: Some(crate::InputActor {
                id: "user-1".into(),
                name: Some("Alice".into()),
                email: Some("alice@example.com".into()),
            }),
            accepted_at: Some("2026-12-14T13:00:00Z".into()),
        })
        .unwrap(),
        serde_json::json!({
            "state": "accepted",
            "value": {"ok": true},
            "note": "approved by lead",
            "answeredBy": {
                "id": "user-1",
                "name": "Alice",
                "email": "alice@example.com",
            },
            "acceptedAt": "2026-12-14T13:00:00Z",
        })
    );
    // Legacy payloads without optional metadata fields still deserialize.
    assert_eq!(
        serde_json::from_value::<crate::InputRead>(serde_json::json!({
            "state": "accepted",
            "value": {"ok": true}
        }))
        .unwrap(),
        crate::InputRead::Accepted {
            value: serde_json::json!({"ok": true}),
            note: None,
            answered_by: None,
            accepted_at: None,
        }
    );
    assert_eq!(
        serde_json::to_value(crate::InputRead::Closed {
            reason: "expired".into()
        })
        .unwrap(),
        serde_json::json!({"state": "closed", "reason": "expired"})
    );
}

#[tokio::test]
async fn a_wait_request_must_be_an_object() {
    let app = app(Arc::default());
    let (status, _, body) = send(&app, write("PUT", "/v1/waits/k", "w1", "[1]")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&body), "invalid");
    let (status, _, _) = send(
        &app,
        write(
            "PUT",
            "/v1/waits/k",
            "w2",
            r#"{"instanceIds":[],"mode":"all"}"#,
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_IMPLEMENTED,
        "served by backends only"
    );
}

struct Outbound;

#[async_trait]
impl WorkflowApiBackend for Outbound {
    async fn launch_state(&self, _: &Binding) -> Result<LaunchState, ApiError> {
        Ok(LaunchState::Active)
    }
    async fn run_info(&self, _: &Binding) -> Result<RunInfo, ApiError> {
        unreachable!()
    }
    async fn run_input(&self, _: &Binding) -> Result<Vec<u8>, ApiError> {
        unreachable!()
    }
    async fn post_outcome(&self, _: &Binding, _: PostedOutcome) -> Result<(), ApiError> {
        unreachable!()
    }
    async fn set_deadline(&self, _: &Binding, _: u64) -> Result<(), ApiError> {
        unreachable!()
    }
    async fn http(
        &self,
        _: &Binding,
        meta: crate::OutboundMeta,
        body: Option<Vec<u8>>,
    ) -> Result<Result<OutboundReply, (crate::OutboundFailure, Vec<u8>)>, ApiError> {
        Ok(match meta.destination {
            crate::OutboundDestination::Public(_) => Err((
                crate::OutboundFailure {
                    code: "HTTP_DESTINATION_DENIED".into(),
                    message: "blocked".into(),
                    status: Some(403),
                    retry_after_ms: None,
                },
                b"upstream said no".to_vec(),
            )),
            crate::OutboundDestination::Connection(_) => Ok(OutboundReply {
                status: 201,
                headers: vec![("x-upstream".into(), "1".into())],
                body: body.unwrap_or_default(),
            }),
        })
    }
}

fn outbound_app() -> Router {
    router(WorkflowApiState {
        backend: Arc::new(Outbound),
        receipts: Arc::new(MemoryReceiptStore::default()),
        limiter: None,
        caps: Caps::default(),
    })
}

fn http_call(key: &str, meta: Option<&str>, body: &str) -> HttpRequest<Body> {
    let mut request = request("POST", "/v1/http").header(headers::IDEMPOTENCY_KEY, key);
    if let Some(meta) = meta {
        request = request.header(headers::OUTBOUND, meta);
    }
    request.body(Body::from(body.to_string())).unwrap()
}

#[tokio::test]
async fn outbound_calls_carry_metadata_in_headers_and_bodies_raw() {
    let app = outbound_app();
    let (status, _, body) = send(&app, http_call("h0", None, "")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&body), "invalid");

    let meta =
        r#"{"method":"POST","destination":{"connection":{"connectionId":"c","url":"https://x"}}}"#;
    let (status, headers, body) = send(&app, http_call("h1", Some(meta), "ping")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], b"ping");
    assert_eq!(headers[headers::UPSTREAM_STATUS], "201");
    assert_eq!(
        headers[headers::UPSTREAM_HEADERS],
        r#"[["x-upstream","1"]]"#
    );

    let meta = r#"{"method":"GET","destination":{"public":"https://blocked"}}"#;
    let (status, headers, body) = send(&app, http_call("h2", Some(meta), "")).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert_eq!(&body[..], b"upstream said no");
    let failure: serde_json::Value =
        serde_json::from_str(headers[headers::ERROR].to_str().unwrap()).unwrap();
    assert_eq!(failure["code"], "HTTP_DESTINATION_DENIED");
    assert_eq!(failure["status"], 403);
}

#[tokio::test]
async fn sql_operations_are_query_execute_and_batch() {
    let app = outbound_app();
    let (status, _, _) = send(
        &app,
        write("POST", "/v1/connections/c/sql/drop", "s1", "{}"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, body) = send(
        &app,
        write("POST", "/v1/connections/c/sql/query", "s2", "{}"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_IMPLEMENTED,
        "this backend serves no SQL"
    );
    assert_eq!(error_code(&body), "unsupported");
}

#[tokio::test]
async fn an_answer_too_large_to_keep_is_not_replayed() {
    let app = router(WorkflowApiState {
        backend: Arc::new(Outbound),
        receipts: Arc::new(MemoryReceiptStore::default()),
        limiter: None,
        caps: Caps {
            receipt_body_bytes: 4,
            ..Caps::default()
        },
    });
    let meta =
        r#"{"method":"POST","destination":{"connection":{"connectionId":"c","url":"https://x"}}}"#;
    let (status, _, body) = send(&app, http_call("big", Some(meta), "a large body")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], b"a large body", "the first answer is whole");
    let (status, _, body) = send(&app, http_call("big", Some(meta), "a large body")).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error_code(&body), "not-replayable");
    // A small answer is still replayed.
    let (status, _, body) = send(&app, http_call("small", Some(meta), "ok")).await;
    assert_eq!((status, &body[..]), (StatusCode::OK, &b"ok"[..]));
    let (status, _, body) = send(&app, http_call("small", Some(meta), "ok")).await;
    assert_eq!((status, &body[..]), (StatusCode::OK, &b"ok"[..]));
}

/// Answers an outbound call that asks to stream with a body that arrives a
/// piece at a time, and counts the calls it makes.
struct Streaming(std::sync::atomic::AtomicUsize);

#[async_trait]
impl WorkflowApiBackend for Streaming {
    async fn launch_state(&self, _: &Binding) -> Result<LaunchState, ApiError> {
        Ok(LaunchState::Active)
    }
    async fn run_info(&self, _: &Binding) -> Result<RunInfo, ApiError> {
        unreachable!()
    }
    async fn run_input(&self, _: &Binding) -> Result<Vec<u8>, ApiError> {
        unreachable!()
    }
    async fn post_outcome(&self, _: &Binding, _: PostedOutcome) -> Result<(), ApiError> {
        unreachable!()
    }
    async fn set_deadline(&self, _: &Binding, _: u64) -> Result<(), ApiError> {
        unreachable!()
    }
    async fn http(
        &self,
        _: &Binding,
        _: crate::OutboundMeta,
        _: Option<Vec<u8>>,
    ) -> Result<Result<OutboundReply, (crate::OutboundFailure, Vec<u8>)>, ApiError> {
        Ok(Ok(OutboundReply {
            status: 200,
            headers: Vec::new(),
            body: b"whole".to_vec(),
        }))
    }
    async fn http_streamed(
        &self,
        _: &Binding,
        _: crate::OutboundMeta,
        _: Option<Vec<u8>>,
    ) -> Result<Result<StreamedReply, (crate::OutboundFailure, Vec<u8>)>, ApiError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let pieces = futures_util::stream::unfold(0, |n| async move {
            if n == 3 {
                return None;
            }
            if n > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            }
            Some((
                Ok::<_, std::io::Error>(Bytes::from(format!("piece {n};"))),
                n + 1,
            ))
        });
        Ok(Ok(StreamedReply {
            status: 200,
            headers: vec![("content-type".into(), "text/event-stream".into())],
            body: Body::from_stream(pieces),
        }))
    }
}

/// An outbound call that asks to stream is answered a piece at a time as the
/// backend has them, through every layer of the API; its answer is kept for
/// no retry, which makes the call again. One that does not ask is answered
/// whole, as before.
#[tokio::test]
async fn an_outbound_answer_that_streams_arrives_a_piece_at_a_time_and_is_not_kept() {
    use http_body_util::BodyExt;
    let backend = Arc::new(Streaming(std::sync::atomic::AtomicUsize::new(0)));
    let app = router(WorkflowApiState {
        backend: backend.clone(),
        receipts: Arc::new(MemoryReceiptStore::default()),
        limiter: None,
        caps: Caps::default(),
    });
    let streamed = r#"{"method":"POST","destination":{"connection":{"connectionId":"c","url":"https://x"}},"stream":true}"#;
    let asked = std::time::Instant::now();
    let response = app
        .clone()
        .oneshot(http_call("s1", Some(streamed), "{}"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[headers::UPSTREAM_STATUS]
            .to_str()
            .unwrap(),
        "200"
    );
    let mut body = response.into_body();
    let mut arrived = Vec::new();
    while let Some(frame) = body.frame().await {
        if let Ok(data) = frame.unwrap().into_data() {
            arrived.push((asked.elapsed(), String::from_utf8(data.to_vec()).unwrap()));
        }
    }
    let pieces: Vec<&str> = arrived.iter().map(|(_, piece)| piece.as_str()).collect();
    assert_eq!(pieces, ["piece 0;", "piece 1;", "piece 2;"]);
    assert!(
        arrived[0].0 < std::time::Duration::from_millis(120),
        "the first piece waited for the rest: {arrived:?}"
    );
    assert!(
        arrived[2].0 - arrived[0].0 >= std::time::Duration::from_millis(250),
        "the pieces arrived together: {arrived:?}"
    );
    // The same key again makes the call again: nothing was kept to replay.
    let (status, _, body) = send(&app, http_call("s1", Some(streamed), "{}")).await;
    assert_eq!(
        (status, &body[..]),
        (StatusCode::OK, &b"piece 0;piece 1;piece 2;"[..])
    );
    assert_eq!(backend.0.load(std::sync::atomic::Ordering::SeqCst), 2);
    // A call that does not ask to stream is answered whole.
    let whole =
        r#"{"method":"POST","destination":{"connection":{"connectionId":"c","url":"https://x"}}}"#;
    let (status, _, body) = send(&app, http_call("w1", Some(whole), "{}")).await;
    assert_eq!((status, &body[..]), (StatusCode::OK, &b"whole"[..]));
}

/// Answers every control call with what it was asked, so routing is visible.
struct Control;

#[async_trait]
impl WorkflowApiBackend for Control {
    async fn launch_state(&self, _: &Binding) -> Result<LaunchState, ApiError> {
        Ok(LaunchState::Active)
    }
    async fn run_info(&self, _: &Binding) -> Result<RunInfo, ApiError> {
        unreachable!()
    }
    async fn run_input(&self, _: &Binding) -> Result<Vec<u8>, ApiError> {
        unreachable!()
    }
    async fn post_outcome(&self, _: &Binding, _: PostedOutcome) -> Result<(), ApiError> {
        unreachable!()
    }
    async fn set_deadline(&self, _: &Binding, _: u64) -> Result<(), ApiError> {
        unreachable!()
    }
    async fn control(
        &self,
        _: &Binding,
        operation: Option<&str>,
        call: crate::ControlCall,
    ) -> Result<serde_json::Value, ApiError> {
        let (target, body) = match &call {
            crate::ControlCall::Get(id)
            | crate::ControlCall::GetState(id)
            | crate::ControlCall::Pause(id)
            | crate::ControlCall::Resume(id) => (Some(id.clone()), serde_json::Value::Null),
            crate::ControlCall::SendSignal(id, body) | crate::ControlCall::Cancel(id, body) => {
                (Some(id.clone()), body.clone())
            }
            crate::ControlCall::Start(body)
            | crate::ControlCall::Query(body)
            | crate::ControlCall::PendingSignals(body)
            | crate::ControlCall::RunsQuery(body)
            | crate::ControlCall::RunsLatest(body)
            | crate::ControlCall::ListWorkflows(body) => (None, body.clone()),
        };
        Ok(serde_json::json!({
            "call": call.name(),
            "mutation": call.is_mutation(),
            "target": target,
            "operation": operation,
            "body": body,
        }))
    }
}

#[tokio::test]
async fn control_calls_route_to_their_names_with_the_operation() {
    let app = router(WorkflowApiState {
        backend: Arc::new(Control),
        receipts: Arc::new(MemoryReceiptStore::default()),
        limiter: None,
        caps: Caps::default(),
    });
    let answer = |body: &Bytes| serde_json::from_slice::<serde_json::Value>(body).unwrap();

    let (status, _, body) = send(
        &app,
        request("GET", "/v1/instances/i-1")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer(&body)["call"], "get");
    assert_eq!(answer(&body)["target"], "i-1");

    let (_, _, body) = send(
        &app,
        request("GET", "/v1/instances/i-1/state")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(answer(&body)["call"], "get-state");

    for (path, name) in [
        ("/v1/instances/query", "query"),
        ("/v1/instances/signals/pending", "list-pending-signals"),
        ("/v1/instances", "start"),
    ] {
        let (status, _, body) = send(&app, write("POST", path, name, r#"{"x":1}"#)).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_eq!(answer(&body)["call"], name);
        assert_eq!(answer(&body)["body"], serde_json::json!({"x": 1}));
    }

    let signal = request("POST", "/v1/instances/i-2/signals")
        .header(headers::IDEMPOTENCY_KEY, "sig")
        .header(headers::OPERATION, "op-1")
        .body(Body::from(r#"{"signalId":"s"}"#))
        .unwrap();
    let (_, _, body) = send(&app, signal).await;
    let body = answer(&body);
    assert_eq!(
        (
            body["call"].as_str(),
            body["target"].as_str(),
            body["operation"].as_str()
        ),
        (Some("send-signal"), Some("i-2"), Some("op-1"))
    );

    // Read-only run queries change no other run and need no operation.
    for (path, name) in [
        ("/v1/runs/query", "query-workflow-runs"),
        ("/v1/runs/latest", "get-latest-run"),
        ("/v1/workflows/list", "list-workflows"),
    ] {
        let (status, _, body) = send(&app, write("POST", path, name, r#"{"limit":3}"#)).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        let body = answer(&body);
        assert_eq!(
            (body["call"].as_str(), body["mutation"].as_bool()),
            (Some(name), Some(false))
        );
        assert_eq!(body["body"]["limit"], 3);
    }

    // An empty cancel body is allowed; pause and resume take none.
    for (path, name) in [
        ("/v1/instances/i-3/cancel", "cancel"),
        ("/v1/instances/i-3/pause", "pause"),
        ("/v1/instances/i-3/resume", "resume"),
    ] {
        let (status, _, body) = send(&app, write("POST", path, name, "")).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert_eq!(answer(&body)["call"], name);
        assert_eq!(answer(&body)["mutation"], true);
        assert_eq!(answer(&body)["operation"], serde_json::Value::Null);
    }

    let (status, _, body) = send(
        &app,
        write("POST", "/v1/instances/query", "bad", "{not json"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&body), "invalid");
}

#[tokio::test]
async fn presign_calls_validate_shape_and_forward_to_backend() {
    let app = outbound_app();
    for body in [
        r#"{"method":"GET"}"#,
        r#"{"method":"GET","path":"/b/k","expiresInSeconds":60,"extra":1}"#,
    ] {
        let (status, _, answer) =
            send(&app, write("POST", "/v1/connections/c/presign", body, body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(error_code(&answer), "invalid");
    }
    let (status, _, answer) = send(
        &app,
        write(
            "POST",
            "/v1/connections/c/presign",
            "ok",
            r#"{"method":"GET","path":"/b/k","expiresInSeconds":60}"#,
        ),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_IMPLEMENTED,
        "this backend serves none"
    );
    assert_eq!(error_code(&answer), "unsupported");
}

#[tokio::test]
async fn tasks_start_join_cancel_and_release() {
    let backend = Arc::new(FakeBackend::default());
    let app = app(backend.clone());
    let start = request("POST", "/v1/tasks")
        .header(headers::IDEMPOTENCY_KEY, "t1")
        .header(
            headers::TASK,
            r#"{"binding":"child","entry":"workflow","context":{"path":"p","attempt":1}}"#,
        )
        .body(Body::from("input"))
        .unwrap();
    let (status, _, body) = send(&app, start).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], br#"{"taskId":"task-1"}"#);
    let (task, input) = backend.run.lock().unwrap().tasks[0].clone();
    assert_eq!(task.binding, "child");
    assert_eq!(task.entry, crate::TaskEntry::Workflow);
    assert_eq!(input, b"input");

    let outcome = || {
        request("GET", "/v1/tasks/task-1/outcome?waitMs=5")
            .body(Body::empty())
            .unwrap()
    };
    let (status, _, _) = send(&app, outcome()).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    backend.run.lock().unwrap().task_done = true;
    let (status, headers_out, body) = send(&app, outcome()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers_out[headers::OUTCOME], "completed");
    assert_eq!(&body[..], b"42");

    let (status, _, _) = send(&app, write("DELETE", "/v1/tasks/task-1", "d1", "")).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        backend.run.lock().unwrap().task_calls,
        ["outcome task-1 5", "outcome task-1 5", "release task-1"]
    );

    // The metadata is required.
    let bare = request("POST", "/v1/tasks")
        .header(headers::IDEMPOTENCY_KEY, "t2")
        .body(Body::from("input"))
        .unwrap();
    let (status, _, body) = send(&app, bare).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error_code(&body), "invalid");
}

/// A heartbeat that waits for its gate, so two requests overlap in it.
#[derive(Default)]
struct Gated {
    gate: tokio::sync::Notify,
    entered: tokio::sync::Notify,
    heartbeats: Mutex<u32>,
}

#[async_trait]
impl WorkflowApiBackend for Gated {
    async fn launch_state(&self, _: &Binding) -> Result<LaunchState, ApiError> {
        Ok(LaunchState::Active)
    }
    async fn run_info(&self, _: &Binding) -> Result<RunInfo, ApiError> {
        unreachable!()
    }
    async fn run_input(&self, _: &Binding) -> Result<Vec<u8>, ApiError> {
        unreachable!()
    }
    async fn post_outcome(&self, _: &Binding, _: PostedOutcome) -> Result<(), ApiError> {
        unreachable!()
    }
    async fn set_deadline(&self, _: &Binding, _: u64) -> Result<(), ApiError> {
        unreachable!()
    }
    async fn heartbeat(&self, _: &Binding) -> Result<(), ApiError> {
        *self.heartbeats.lock().unwrap() += 1;
        self.entered.notify_one();
        self.gate.notified().await;
        Ok(())
    }
}

#[tokio::test]
async fn overlapping_requests_with_one_key_run_once() {
    let backend = Arc::new(Gated::default());
    let app = router(WorkflowApiState {
        backend: backend.clone(),
        receipts: Arc::new(MemoryReceiptStore::default()),
        limiter: None,
        caps: Caps::default(),
    });
    let first = tokio::spawn({
        let app = app.clone();
        async move { send(&app, write("POST", "/v1/heartbeat", "h", "")).await }
    });
    backend.entered.notified().await;
    // The same request, and a different one with the key, while it runs.
    let same = tokio::spawn({
        let app = app.clone();
        async move { send(&app, write("POST", "/v1/heartbeat", "h", "")).await }
    });
    let different = tokio::spawn({
        let app = app.clone();
        async move { send(&app, write("POST", "/v1/heartbeat", "h", "other body")).await }
    });
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(!same.is_finished() && !different.is_finished(), "they wait");
    backend.gate.notify_one();
    // Were the waiters let through, they would wait at the gate for good.
    let joined = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        (first.await, same.await, different.await)
    })
    .await
    .expect("a request with the key ran again");
    let (first, _, _) = joined.0.unwrap();
    let (same, _, _) = joined.1.unwrap();
    let (different, _, body) = joined.2.unwrap();
    assert_eq!(
        (first, same),
        (StatusCode::NO_CONTENT, StatusCode::NO_CONTENT)
    );
    assert_eq!(different, StatusCode::CONFLICT);
    assert_eq!(error_code(&body), "replay-conflict");
    assert_eq!(*backend.heartbeats.lock().unwrap(), 1, "ran once");
}

/// Lets one call through per permit, and remembers whose.
struct Gate {
    permits: tokio::sync::Semaphore,
    admitted: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl crate::server::CallLimiter for Gate {
    async fn admit(&self, binding: &Binding) {
        self.permits.acquire().await.unwrap().forget();
        self.admitted
            .lock()
            .unwrap()
            .push(binding.tenant_id.clone());
    }
}

/// SYN-917: a call that starts external work waits for its tenant's limiter,
/// and a call that keeps the run durable never does.
#[tokio::test]
async fn external_calls_wait_for_the_limiter_and_durable_calls_do_not() {
    let gate = Arc::new(Gate {
        permits: tokio::sync::Semaphore::new(0),
        admitted: Default::default(),
    });
    let app = router(WorkflowApiState {
        backend: Arc::new(Outbound),
        receipts: Arc::new(MemoryReceiptStore::default()),
        limiter: Some(gate.clone()),
        caps: Caps::default(),
    });
    let meta =
        r#"{"method":"POST","destination":{"connection":{"connectionId":"c","url":"https://x"}}}"#;
    let held = tokio::spawn({
        let app = app.clone();
        async move { send(&app, http_call("held", Some(meta), "ping")).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(
        !held.is_finished(),
        "the outbound call waits for the limiter"
    );

    // A durable call answers meanwhile, whatever this backend makes of it.
    let durable = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        send(
            &app,
            request("GET", "/v1/time").body(Body::empty()).unwrap(),
        ),
    )
    .await;
    assert!(durable.is_ok(), "a durable call is never held");
    assert!(gate.admitted.lock().unwrap().is_empty());

    gate.permits.add_permits(1);
    let (status, _, body) = held.await.unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&body[..], b"ping");
    assert_eq!(*gate.admitted.lock().unwrap(), [binding().tenant_id]);
}

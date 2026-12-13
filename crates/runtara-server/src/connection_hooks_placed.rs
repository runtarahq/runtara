// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Declared connection types' hooks, placed with the runner.
//!
//! A hook (`runtara_connection_<id>.wasm`, in the release) runs as a guest of
//! its own on a runner, never in this process: [`run`] places it with the
//! runner once it is up, gives it its input, answers its requests for its
//! connection with what `runtara-connections` hands over (through seal, with
//! the authorization just granted), and returns what it posted. Nothing
//! falls back to running a hook here.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use runtara_component_host::api_launches::ConnectionHookHttp;
use runtara_connections::hooks::{HookHttp, HookHttpRequest, HookRequest};
use runtara_environment::runner::{ConnectionHookElsewhere, Runner};
use runtara_workflow_api::server::OutboundReply;
use runtara_workflow_api::{OutboundDestination, OutboundFailure, OutboundMeta};

const MEMORY_BYTES: u64 = 128 * 1024 * 1024;
/// A hook's whole run, from when it is placed: well inside the time an
/// OAuth callback is given (intake asks the engine for at most 60 s).
const TIMEOUT: Duration = Duration::from_secs(15);
const CONCURRENT: usize = 4;

struct Placement {
    runner: Arc<dyn Runner>,
    turns: tokio::sync::Semaphore,
}

static PLACED: OnceLock<Placement> = OnceLock::new();

/// Hooks are placed with `runner` from now on.
pub fn runner_is_up(runner: Arc<dyn Runner>) {
    let _ = PLACED.set(Placement {
        runner,
        turns: tokio::sync::Semaphore::new(CONCURRENT),
    });
}

/// Runs `request`'s hook with the runner, its requests answered by `http`.
pub async fn run(request: HookRequest, http: Arc<dyn HookHttp>) -> Result<Vec<u8>, String> {
    let placement = PLACED
        .get()
        .ok_or("connection hooks are placed with a runner, and there is none yet")?;
    run_on(placement, request, http).await
}

async fn run_on(
    placement: &Placement,
    request: HookRequest,
    http: Arc<dyn HookHttp>,
) -> Result<Vec<u8>, String> {
    let component = runtara_artifact_store::Digest::parse(&request.component)
        .map_err(|error| format!("the hook's component is not a digest: {error}"))?;
    let _turn = placement
        .turns
        .acquire()
        .await
        .map_err(|_| "connection hooks are no longer placed".to_owned())?;
    let started = std::time::Instant::now();
    let mut attempt = 0;
    loop {
        attempt += 1;
        let answered = placement
            .runner
            .connection_hook_elsewhere(ConnectionHookElsewhere {
                tenant_id: request.tenant_id.clone(),
                component: component.clone(),
                input: request.input.clone(),
                http: Arc::new(Requests {
                    connection_id: request.connection_id.clone(),
                    http: http.clone(),
                }),
                max_requests: request.max_requests,
                memory_bytes: MEMORY_BYTES,
                timeout: TIMEOUT,
            })
            .await
            .ok_or("this runner places no guests")?;
        tracing::info!(
            integration_id = %request.integration_id,
            connection_id = %request.connection_id,
            attempt,
            duration_ms = started.elapsed().as_millis() as u64,
            ok = answered.is_ok(),
            "a connection hook ran"
        );
        match answered {
            // The hook could not be placed or ended without posting (every
            // slot taken, an executor gone): placed once more while the
            // callback still has the time. One that said it failed is not.
            Err(error)
                if retried(&error) && attempt < ATTEMPTS && started.elapsed() < RETRY_WITHIN =>
            {
                tracing::warn!(%error, "a connection hook did not run; placing it again");
                tokio::time::sleep(RETRY_AFTER).await;
            }
            answered => return answered,
        }
    }
}

/// How many times a hook is placed, at most.
const ATTEMPTS: u32 = 2;
/// A hook is placed again only if the first try ended within this, so both
/// fit inside the time an OAuth callback is given.
const RETRY_WITHIN: Duration = Duration::from_secs(20);
const RETRY_AFTER: Duration = Duration::from_millis(500);

/// Whether a hook's failure is the platform's (it was not placed, or ended
/// without posting) rather than the hook's own (it posted a failure).
fn retried(error: &str) -> bool {
    !error.starts_with("the connection hook failed:")
}

/// A hook's `/v1/http`, answered for its own connection only.
struct Requests {
    connection_id: String,
    http: Arc<dyn HookHttp>,
}

fn refused(code: &str, message: impl Into<String>) -> (OutboundFailure, Vec<u8>) {
    (
        OutboundFailure {
            code: code.to_owned(),
            message: message.into(),
            status: None,
            retry_after_ms: None,
        },
        Vec::new(),
    )
}

#[async_trait]
impl ConnectionHookHttp for Requests {
    async fn send(
        &self,
        meta: OutboundMeta,
        body: Option<Vec<u8>>,
    ) -> Result<OutboundReply, (OutboundFailure, Vec<u8>)> {
        let OutboundDestination::Connection(target) = meta.destination else {
            return Err(refused(
                "DENIED",
                "a hook sends only its connection's requests",
            ));
        };
        if target.connection_id != self.connection_id {
            return Err(refused(
                "DENIED",
                "a hook sends only its own connection's requests",
            ));
        }
        if target.endpoint.is_some()
            || target.endpoint_ref.is_some()
            || target.ai_provider.is_some()
            || target.aws_service.is_some()
        {
            return Err(refused(
                "DENIED",
                "a hook's request names a URL or a path, and nothing else",
            ));
        }
        let reply = self
            .http
            .send(HookHttpRequest {
                method: meta.method,
                url: target.url,
                headers: meta.headers,
                body,
            })
            .await
            .map_err(|message| refused("UPSTREAM", message))?;
        Ok(OutboundReply {
            status: reply.status,
            headers: reply.headers,
            body: reply.body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A runner whose hook placements answer from a list, in order.
    struct Answers(Mutex<Vec<Result<Vec<u8>, String>>>);

    #[async_trait]
    impl Runner for Answers {
        fn runner_type(&self) -> &'static str {
            "answers"
        }
        async fn try_launch_detached(
            &self,
            _options: &runtara_environment::runner::LaunchOptions,
        ) -> runtara_environment::runner::Result<runtara_environment::runner::RunnerHandle>
        {
            unreachable!("no run is launched")
        }
        async fn is_running(&self, _handle: &runtara_environment::runner::RunnerHandle) -> bool {
            false
        }
        async fn stop(
            &self,
            _handle: &runtara_environment::runner::RunnerHandle,
        ) -> runtara_environment::runner::Result<()> {
            Ok(())
        }
        async fn collect_result(
            &self,
            _handle: &runtara_environment::runner::RunnerHandle,
        ) -> (
            Option<serde_json::Value>,
            Option<String>,
            runtara_environment::runner::ContainerMetrics,
        ) {
            unreachable!("no run is launched")
        }
        async fn connection_hook_elsewhere(
            &self,
            _hook: ConnectionHookElsewhere,
        ) -> Option<Result<Vec<u8>, String>> {
            Some(self.0.lock().unwrap().remove(0))
        }
    }

    struct NoRequests;
    impl HookHttp for NoRequests {
        fn send(
            &self,
            _request: HookHttpRequest,
        ) -> runtara_connections::hooks::HookFuture<'_, runtara_connections::hooks::HookHttpReply>
        {
            Box::pin(async { Err("no requests here".to_owned()) })
        }
    }

    fn placement(answers: Vec<Result<Vec<u8>, String>>) -> Placement {
        Placement {
            runner: Arc::new(Answers(Mutex::new(answers))),
            turns: tokio::sync::Semaphore::new(1),
        }
    }

    fn request() -> HookRequest {
        HookRequest {
            tenant_id: "acme".into(),
            connection_id: "c-1".into(),
            integration_id: "example_books".into(),
            component: runtara_artifact_store::Digest::of(b"hook")
                .as_str()
                .to_owned(),
            input: b"{}".to_vec(),
            max_requests: 1,
        }
    }

    #[tokio::test]
    async fn a_hook_that_was_not_placed_is_placed_once_more() {
        let placed = placement(vec![
            Err("no executor that serves tenant acme is here".into()),
            Ok(b"{\"fields\":{}}".to_vec()),
        ]);
        assert_eq!(
            run_on(&placed, request(), Arc::new(NoRequests))
                .await
                .unwrap(),
            b"{\"fields\":{}}"
        );
    }

    #[tokio::test]
    async fn a_hook_that_failed_on_its_own_is_not_run_again() {
        let placed = placement(vec![
            Err("the connection hook failed: boom (internal)".into()),
            Ok(b"{}".to_vec()),
        ]);
        let error = run_on(&placed, request(), Arc::new(NoRequests))
            .await
            .unwrap_err();
        assert!(error.contains("boom"), "{error}");
    }
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Pull mode (docs/runner-split.md, R46): the placement API carried the
//! other way, for a runner that listens for nothing.
//!
//! A pulling runner asks its server for the placement API calls meant for
//! it (`GET {EXECUTORS_PATH}/{boot}/requests?wait_ms=`), answers each through
//! its own placement routes, in-process, and posts the answer back
//! (`POST {EXECUTORS_PATH}/{boot}/replies`). Both calls go over the mutual
//! TLS it registers on. The server's half is a [`Tunnel`] per pulling runner:
//! a call waits there until the runner takes it and answers. Nothing about
//! placing a run changes: the calls are the placement API's own.
//!
//! ```text
//! server ── Tunnel::call ──▶ queue ◀── GET requests ── runner ── its placement routes
//!        ◀─ answer ───────── replies ◀── POST replies ─┘
//! ```

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use tower::ServiceExt;

use crate::protocol::{MAX_PULL_WAIT_MS, REPLIES, REQUESTS, Tunneled, TunneledReply};
use crate::tls::Client;

/// The largest answer a pulling runner sends, and the most calls one ask
/// takes.
const MAX_REPLY_BYTES: usize = 16 * 1024 * 1024;
const MAX_TAKEN: usize = 64;
/// How soon a runner asks again after its server did not answer.
const RETRY: Duration = Duration::from_secs(2);

/// How a call carried to a pulling runner went.
#[derive(Debug, PartialEq, Eq)]
pub enum Carried {
    /// It answered.
    Answered(TunneledReply),
    /// It never took the call: it was never sent, so another runner may be
    /// asked instead.
    NotTaken,
    /// It took the call and gave no answer in time: it may have acted on it.
    Unanswered,
}

/// The server's half of one pulling runner's tunnel.
#[derive(Default)]
pub struct Tunnel {
    next: AtomicU64,
    queued: Mutex<VecDeque<Tunneled>>,
    waiting: Mutex<HashMap<u64, tokio::sync::oneshot::Sender<TunneledReply>>>,
    arrived: tokio::sync::Notify,
}

impl Tunnel {
    pub fn new() -> Self {
        Self::default()
    }

    fn queued(&self) -> std::sync::MutexGuard<'_, VecDeque<Tunneled>> {
        self.queued
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn waiting(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<u64, tokio::sync::oneshot::Sender<TunneledReply>>> {
        self.waiting
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Carries one placement API call to the runner and waits up to
    /// `timeout` for its answer.
    pub async fn call(&self, method: &str, path: &str, body: String, timeout: Duration) -> Carried {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (answer, answered) = tokio::sync::oneshot::channel();
        self.waiting().insert(id, answer);
        self.queued().push_back(Tunneled {
            id,
            method: method.to_owned(),
            path: path.to_owned(),
            body,
        });
        self.arrived.notify_waiters();
        let reply = tokio::time::timeout(timeout, answered).await;
        self.waiting().remove(&id);
        match reply {
            Ok(Ok(reply)) => Carried::Answered(reply),
            _ => {
                // Still queued: the runner never saw it, and now never will.
                let mut queued = self.queued();
                let before = queued.len();
                queued.retain(|call| call.id != id);
                if queued.len() < before {
                    Carried::NotTaken
                } else {
                    Carried::Unanswered
                }
            }
        }
    }

    /// The calls waiting for the runner, after waiting up to `wait` for one.
    pub async fn take(&self, wait: Duration) -> Vec<Tunneled> {
        let arrived = self.arrived.notified();
        tokio::pin!(arrived);
        arrived.as_mut().enable();
        if self.queued().is_empty() {
            let _ = tokio::time::timeout(wait, arrived).await;
        }
        let mut queued = self.queued();
        let taken = queued.len().min(MAX_TAKEN);
        queued.drain(..taken).collect()
    }

    /// The runner's answers.
    pub fn answer(&self, replies: Vec<TunneledReply>) {
        let mut waiting = self.waiting();
        for reply in replies {
            if let Some(answer) = waiting.remove(&reply.id) {
                let _ = answer.send(reply);
            }
        }
    }
}

/// The runner's half: asks `base` (`{server}{EXECUTORS_PATH}/{boot}`) for
/// its calls and answers each through `api`, its own placement routes, for
/// as long as this is polled.
pub async fn pull(client: Client, base: String, api: axum::Router) {
    let mut said = false;
    loop {
        match take(&client, &base).await {
            Ok(calls) => {
                if !said {
                    tracing::info!(server = %base, "taking placements from the server");
                    said = true;
                }
                for call in calls {
                    let (client, base, api) = (client.clone(), base.clone(), api.clone());
                    tokio::spawn(async move {
                        let reply = answer(api, call).await;
                        if let Err(error) = send(&client, &base, &reply).await {
                            tracing::warn!(%error, id = reply.id, "an answer did not reach the server");
                        }
                    });
                }
            }
            Err(error) => {
                if said {
                    tracing::warn!(%error, "the server stopped giving placements");
                    said = false;
                }
                tokio::time::sleep(RETRY).await;
            }
        }
    }
}

async fn take(client: &Client, base: &str) -> Result<Vec<Tunneled>, String> {
    let request = http::Request::builder()
        .method(http::Method::GET)
        .uri(format!("{base}/{REQUESTS}?wait_ms={MAX_PULL_WAIT_MS}"))
        .body(Full::new(Bytes::new()))
        .map_err(|error| error.to_string())?;
    let exchange = async {
        let response = client
            .request(request)
            .await
            .map_err(|error| format!("the server could not be reached: {error}"))?;
        let status = response.status();
        let body = Limited::new(response.into_body(), MAX_REPLY_BYTES)
            .collect()
            .await
            .map_err(|_| "the server's answer broke off".to_owned())?
            .to_bytes();
        if !status.is_success() {
            return Err(format!("the server answered {status}"));
        }
        serde_json::from_slice(&body).map_err(|_| "the server's answer is not calls".to_owned())
    };
    tokio::time::timeout(
        Duration::from_millis(MAX_PULL_WAIT_MS) + Duration::from_secs(10),
        exchange,
    )
    .await
    .map_err(|_| "the server did not answer in time".to_owned())?
}

/// `call` answered by the runner's own placement routes.
async fn answer(api: axum::Router, call: Tunneled) -> TunneledReply {
    let failed = |status: http::StatusCode| TunneledReply {
        id: call.id,
        status: status.as_u16(),
        body: String::new(),
    };
    let Ok(method) = http::Method::from_bytes(call.method.as_bytes()) else {
        return failed(http::StatusCode::METHOD_NOT_ALLOWED);
    };
    let Ok(request) = http::Request::builder()
        .method(method)
        .uri(&call.path)
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(call.body.clone()))
    else {
        return failed(http::StatusCode::BAD_REQUEST);
    };
    let Ok(response) = api.oneshot(request).await;
    let status = response.status();
    match axum::body::to_bytes(response.into_body(), MAX_REPLY_BYTES).await {
        Ok(body) => TunneledReply {
            id: call.id,
            status: status.as_u16(),
            body: String::from_utf8_lossy(&body).into_owned(),
        },
        Err(_) => failed(http::StatusCode::INTERNAL_SERVER_ERROR),
    }
}

async fn send(client: &Client, base: &str, reply: &TunneledReply) -> Result<(), String> {
    let body = serde_json::to_vec(&[reply]).map_err(|error| error.to_string())?;
    let request = http::Request::builder()
        .method(http::Method::POST)
        .uri(format!("{base}/{REPLIES}"))
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body)))
        .map_err(|error| error.to_string())?;
    let response = tokio::time::timeout(Duration::from_secs(10), client.request(request))
        .await
        .map_err(|_| "the server did not answer in time".to_owned())?
        .map_err(|error| format!("the server could not be reached: {error}"))?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(format!("the server answered {}", response.status()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_call_is_taken_and_answered() {
        let tunnel = std::sync::Arc::new(Tunnel::new());
        let calling = {
            let tunnel = tunnel.clone();
            tokio::spawn(async move {
                tunnel
                    .call(
                        "GET",
                        "/v1/runs/r1?wait_ms=0",
                        String::new(),
                        Duration::from_secs(5),
                    )
                    .await
            })
        };
        let taken = tunnel.take(Duration::from_secs(5)).await;
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].path, "/v1/runs/r1?wait_ms=0");
        tunnel.answer(vec![TunneledReply {
            id: taken[0].id,
            status: 200,
            body: "{\"state\":\"running\"}".into(),
        }]);
        match calling.await.unwrap() {
            Carried::Answered(reply) => {
                assert_eq!(reply.status, 200);
                assert!(reply.body.contains("running"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn a_call_never_taken_was_never_sent_and_one_taken_but_unanswered_may_have_been() {
        let tunnel = Tunnel::new();
        assert_eq!(
            tunnel
                .call("POST", "/v1/runs", "{}".into(), Duration::from_millis(50))
                .await,
            Carried::NotTaken
        );
        // Gone from the queue: a runner that asks later does not act on it.
        assert!(tunnel.take(Duration::from_millis(10)).await.is_empty());

        let tunnel = std::sync::Arc::new(Tunnel::new());
        let calling = {
            let tunnel = tunnel.clone();
            tokio::spawn(async move {
                tunnel
                    .call("POST", "/v1/runs", "{}".into(), Duration::from_millis(200))
                    .await
            })
        };
        assert_eq!(tunnel.take(Duration::from_secs(5)).await.len(), 1);
        assert_eq!(calling.await.unwrap(), Carried::Unanswered);
    }

    #[tokio::test]
    async fn an_ask_with_nothing_waiting_returns_empty_after_its_wait() {
        let tunnel = Tunnel::new();
        let started = std::time::Instant::now();
        assert!(tunnel.take(Duration::from_millis(100)).await.is_empty());
        assert!(started.elapsed() >= Duration::from_millis(90));
    }

    #[tokio::test]
    async fn a_call_is_answered_by_the_runners_own_routes() {
        let api = axum::Router::new().route(
            "/v1/runs/{run}",
            axum::routing::delete(|| async { http::StatusCode::NO_CONTENT }),
        );
        let reply = answer(
            api.clone(),
            Tunneled {
                id: 3,
                method: "DELETE".into(),
                path: "/v1/runs/r1".into(),
                body: String::new(),
            },
        )
        .await;
        assert_eq!((reply.id, reply.status), (3, 204));
        let missing = answer(
            api,
            Tunneled {
                id: 4,
                method: "GET".into(),
                path: "/nowhere".into(),
                body: String::new(),
            },
        )
        .await;
        assert_eq!(missing.status, 404);
    }
}

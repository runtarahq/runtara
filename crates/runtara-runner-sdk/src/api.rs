// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The placement API's routes ([`crate::protocol`]). Who may call them is
//! decided before a request gets here: the listener serves only the server's
//! certificate ([`crate::tls::serve`]).

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;

use crate::protocol::{MAX_WAIT_MS, Place, Placed, Refusal, TENANT_NOT_SERVED};
use crate::runs::{Launcher, PlaceError, Runs};

/// What the routes act on.
pub struct Api<L: Launcher> {
    pub runs: Arc<Runs<L>>,
}

impl<L: Launcher> Clone for Api<L> {
    fn clone(&self) -> Self {
        Self {
            runs: self.runs.clone(),
        }
    }
}

fn refuse(status: StatusCode, error: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(Refusal {
            error: error.to_owned(),
            message: message.into(),
        }),
    )
        .into_response()
}

fn not_served(tenant: &str) -> Response {
    refuse(
        StatusCode::FORBIDDEN,
        TENANT_NOT_SERVED,
        format!("this executor does not serve tenant {tenant}"),
    )
}

async fn place<L: Launcher>(State(api): State<Api<L>>, Json(place): Json<Place>) -> Response {
    match api.runs.place(place).await {
        Ok(run) => Json(Placed { run }).into_response(),
        Err(PlaceError::Invalid(message)) => refuse(StatusCode::BAD_REQUEST, "invalid", message),
        Err(PlaceError::Capacity) => refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "capacity",
            "every run slot is taken",
        ),
        Err(PlaceError::NotServed(tenant)) => not_served(&tenant),
        Err(PlaceError::Internal(message)) => {
            tracing::error!(%message, "placing a run failed");
            refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                "the executor could not start the run",
            )
        }
    }
}

async fn prewarm<L: Launcher>(
    State(api): State<Api<L>>,
    Json(prewarm): Json<crate::protocol::Prewarm>,
) -> Response {
    match api.runs.prewarm(prewarm) {
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(PlaceError::Invalid(message)) => refuse(StatusCode::BAD_REQUEST, "invalid", message),
        Err(PlaceError::NotServed(tenant)) => not_served(&tenant),
        Err(_) => refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "the executor could not prewarm the workflow",
        ),
    }
}

#[derive(Deserialize)]
struct Wait {
    #[serde(default)]
    wait_ms: u64,
}

async fn state<L: Launcher>(
    State(api): State<Api<L>>,
    Path(run): Path<String>,
    Query(wait): Query<Wait>,
) -> Response {
    let wait = Duration::from_millis(wait.wait_ms.min(MAX_WAIT_MS));
    match api.runs.state(&run, wait).await {
        Some(state) => Json(state).into_response(),
        None => refuse(StatusCode::NOT_FOUND, "not_found", "no such run"),
    }
}

#[derive(Deserialize)]
struct OutputFrom {
    #[serde(default)]
    from: usize,
}

/// A run's guest output, once it ended.
async fn output<L: Launcher>(
    State(api): State<Api<L>>,
    Path(run): Path<String>,
    Query(from): Query<OutputFrom>,
) -> Response {
    match api.runs.output(&run, from.from) {
        Some(output) => (
            [(
                axum::http::header::CONTENT_TYPE,
                "text/plain; charset=utf-8",
            )],
            output,
        )
            .into_response(),
        None => refuse(
            StatusCode::NOT_FOUND,
            "not_found",
            "no such run, or it has not ended",
        ),
    }
}

async fn stop<L: Launcher>(State(api): State<Api<L>>, Path(run): Path<String>) -> Response {
    if api.runs.stop(&run) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        refuse(StatusCode::NOT_FOUND, "not_found", "no such run")
    }
}

/// The placement API.
pub fn router<L: Launcher>(api: Api<L>) -> Router {
    Router::new()
        .route("/v1/runs", post(place::<L>))
        .route(crate::protocol::PREWARM_PATH, post(prewarm::<L>))
        .route("/v1/runs/{run}", get(state::<L>).delete(stop::<L>))
        .route("/v1/runs/{run}/stderr", get(output::<L>))
        .with_state(api)
}

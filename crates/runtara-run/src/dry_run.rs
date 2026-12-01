// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! A dry run in this process: its guest's mock agents import
//! `runtara:dry-run/mocks`, linked only when the spec names a dry run, and
//! each `answer` is sent over the socket as a workflow API call
//! (`POST /v1/dry-run/answer`). The mocks stay with the run's host; this
//! process learns nothing of them. Its randomness is drawn from the seed the
//! spec gives, as `runtara-component-host`'s dry run draws it, so a dry run
//! gives the same result on either runner.

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use wasmtime::component::{ComponentType, Lift, Linker, Lower};

use crate::guest::State;

/// `runtara:dry-run/mocks@1.0.0` (`runtara-wit::dry_run::MOCKS`).
pub const MOCKS_INTERFACE: &str = "runtara:dry-run/mocks@1.0.0";

/// `runtara:agent/types.error-info`.
#[derive(ComponentType, Lift, Lower, Clone, Debug)]
#[component(record)]
pub struct ErrorInfo {
    code: String,
    message: String,
    category: String,
    severity: String,
    retryable: bool,
    #[component(name = "retry-after-ms")]
    retry_after_ms: Option<u64>,
    attributes: Option<String>,
    details: Option<String>,
}

/// Link `runtara:dry-run/mocks`: each call goes over the API socket. A
/// refused call traps, which ends the dry run at that effect.
pub(crate) fn add_mocks(linker: &mut Linker<State>) -> wasmtime::Result<()> {
    static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut instance = linker.instance(MOCKS_INTERFACE)?;
    instance.func_wrap_async(
        "answer",
        |store, (agent_id, capability_id, input): (String, String, Vec<u8>)| {
            let mut socket = store.data().api_socket();
            Box::new(async move {
                let body =
                    runtara_workflow_api::dry_run::request_body(&agent_id, &capability_id, &input)
                        .map_err(wasmtime::Error::msg)?;
                let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let request = http::Request::builder()
                    .method(http::Method::POST)
                    .uri(format!(
                        "{}{}",
                        runtara_workflow_api::ORIGIN,
                        runtara_workflow_api::dry_run::ANSWER_PATH
                    ))
                    .header(http::header::CONTENT_TYPE, "application/json")
                    .header(
                        runtara_workflow_api::headers::IDEMPOTENCY_KEY,
                        format!("dry-run-answer-{call}"),
                    )
                    .body(Full::new(Bytes::from(body)))
                    .map_err(|error| wasmtime::format_err!("dry-run call: {error}"))?;
                let response = socket
                    .send_request(request)
                    .await
                    .map_err(|error| wasmtime::format_err!("dry-run call: {error}"))?;
                let status = response.status().as_u16();
                let body = response
                    .into_body()
                    .collect()
                    .await
                    .map_err(|error| wasmtime::format_err!("dry-run answer: {error}"))?
                    .to_bytes();
                let answer = runtara_workflow_api::dry_run::read_answer(status, &body)
                    .map_err(wasmtime::Error::msg)?;
                Ok((answer.map_err(|error| ErrorInfo {
                    code: error.code,
                    message: error.message,
                    category: error.category,
                    severity: error.severity,
                    retryable: error.retryable,
                    retry_after_ms: error.retry_after_ms,
                    attributes: error.attributes.map(|attributes| attributes.to_string()),
                    details: None,
                }),))
            })
        },
    )?;
    Ok(())
}

/// A SplitMix64 generator, the one `runtara-component-host`'s dry run uses.
pub(crate) struct SeededRandom(u64);

impl SeededRandom {
    pub(crate) fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub(crate) fn draw(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

impl rand_core::TryRng for SeededRandom {
    type Error = std::convert::Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        Ok((self.draw() >> 32) as u32)
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        Ok(self.draw())
    }

    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Self::Error> {
        for chunk in dst.chunks_mut(8) {
            let bytes = self.draw().to_le_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
        Ok(())
    }
}

/// Seed `wasi`'s randomness from `seed`, as the embedded dry run does.
pub(crate) fn seed(wasi: &mut wasmtime_wasi::WasiCtxBuilder, seed: u64) {
    let mut seeded = SeededRandom::new(seed);
    let insecure_seed = (u128::from(seeded.draw()) << 64) | u128::from(seeded.draw());
    wasi.secure_random(SeededRandom::new(seeded.draw()))
        .insecure_random(SeededRandom::new(seeded.draw()))
        .insecure_random_seed(insecure_seed);
}

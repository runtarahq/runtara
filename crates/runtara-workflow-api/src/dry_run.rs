// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `POST /v1/dry-run/answer`: the mock of one agent call in a dry run.
//!
//! A dry run's mock agent imports `runtara:dry-run/mocks`, which only a
//! dry-run host links; that host asks for the answer here, for the launch it
//! runs, so the mocks stay with the run's host and never reach the guest's
//! process. A launch that is not a dry run is refused.

use serde::{Deserialize, Serialize};

use crate::ErrorInfo;

/// The path of the endpoint.
pub const ANSWER_PATH: &str = "/v1/dry-run/answer";

/// One agent call to answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnswerRequest {
    /// The agent the mock stands for.
    pub agent_id: String,
    /// The capability called.
    pub capability_id: String,
    /// The capability's input, as the workflow built it (JSON).
    pub input: serde_json::Value,
}

/// The body of a call of `capability_id` of `agent_id` with `input` (the
/// capability's JSON bytes, as the mock agent was handed them).
pub fn request_body(agent_id: &str, capability_id: &str, input: &[u8]) -> Result<Vec<u8>, String> {
    let input = serde_json::from_slice(input)
        .map_err(|error| format!("the agent input is not JSON: {error}"))?;
    serde_json::to_vec(&AnswerRequest {
        agent_id: agent_id.to_owned(),
        capability_id: capability_id.to_owned(),
        input,
    })
    .map_err(|error| error.to_string())
}

/// The answer in a response of `status` with `body`: the call's output (JSON
/// bytes) or the agent's error. A refusal, which ends the dry run, is the
/// outer error.
pub fn read_answer(status: u16, body: &[u8]) -> Result<Result<Vec<u8>, ErrorInfo>, String> {
    if !(200..300).contains(&status) {
        let message = serde_json::from_slice::<crate::ApiError>(body)
            .map(|error| error.message)
            .unwrap_or_else(|_| String::from_utf8_lossy(body).into_owned());
        return Err(format!("the dry run refused the call: {message}"));
    }
    match serde_json::from_slice::<Answer>(body) {
        Ok(Answer::Output(output)) => serde_json::to_vec(&output)
            .map(Ok)
            .map_err(|error| error.to_string()),
        Ok(Answer::Error(error)) => Ok(Err(error)),
        Err(error) => Err(format!("the dry-run answer is malformed: {error}")),
    }
}

/// What the call answers: the capability's output, or its error.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Answer {
    /// The capability's output (JSON).
    Output(serde_json::Value),
    /// The agent's error, as a capability returns one.
    Error(ErrorInfo),
}

// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `POST /v1/dry-run/answer`: the mock of one agent call in a dry run.
//!
//! A dry run runs the artifact a real run runs. Its run says it is a dry run
//! ([`crate::RunInfo::dry_run`]), and the runtime then asks here before each
//! agent call, naming the call's step, so the mocks stay with the run's host
//! and never reach the guest. The answer is the call's output, the agent's
//! error, or "call the agent for real". A launch that is not a dry run is
//! refused.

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
    /// The step making the call, as its step events name it. Absent from a
    /// call of an older dry-run build's mock agent: the host then takes the
    /// step that started last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<AnswerStep>,
}

/// The step an agent call is made in, as the step events name it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnswerStep {
    pub step_id: String,
    #[serde(default)]
    pub step_type: String,
    /// The pass the step is on (`scope_id` of its events).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
    /// The loop indices of the call (`loop_indices` of its events).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loop_indices: Vec<u32>,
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
        step: None,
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
        Ok(Answer::Real(_)) => Err("the dry run asked for a real call of a mocked agent".into()),
        Ok(Answer::UnderWay(_)) => Err("the dry run said a mocked call is under way".into()),
        Err(error) => Err(format!("the dry-run answer is malformed: {error}")),
    }
}

/// What the call answers: the capability's output, its error, or that the
/// agent is to be called for real.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Answer {
    /// The capability's output (JSON).
    Output(serde_json::Value),
    /// The agent's error, as a capability returns one.
    Error(ErrorInfo),
    /// Call the agent for real (`{"real": true}`): it has no side effects
    /// and no mock, and the dry run runs it.
    Real(bool),
    /// The call is under way (`{"underWay": true}`): the run was making it
    /// when it parked, and it has not ended. The run suspends on it, as it
    /// would until the call ends, and its other calls go on. An upgrade
    /// check's replay answers so; a dry run never does.
    UnderWay(bool),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_under_way_is_its_own_answer() {
        let answer: Answer = serde_json::from_str(r#"{"underWay":true}"#).unwrap();
        assert_eq!(answer, Answer::UnderWay(true));
        assert_eq!(
            serde_json::to_string(&answer).unwrap(),
            r#"{"underWay":true}"#
        );
    }

    #[test]
    fn a_real_call_is_its_own_answer() {
        let answer: Answer = serde_json::from_str(r#"{"real":true}"#).unwrap();
        assert_eq!(answer, Answer::Real(true));
        assert_eq!(serde_json::to_string(&answer).unwrap(), r#"{"real":true}"#);
    }

    #[test]
    fn a_call_names_its_step() {
        let request: AnswerRequest = serde_json::from_value(serde_json::json!({
            "agentId": "http",
            "capabilityId": "http-request",
            "input": {"url": "x"},
            "step": {"stepId": "fetch", "stepType": "Agent", "scopeId": "rows~1", "loopIndices": [1]},
        }))
        .unwrap();
        let step = request.step.unwrap();
        assert_eq!(step.step_id, "fetch");
        assert_eq!(step.loop_indices, vec![1]);
        // An older mock agent's call names none.
        let old: AnswerRequest = serde_json::from_slice(
            &request_body("http", "http-request", br#"{"url":"x"}"#).unwrap(),
        )
        .unwrap();
        assert!(old.step.is_none());
    }
}

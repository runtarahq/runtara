// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! How a workflow run ended. Every run's guest runs on a runner, elsewhere;
//! [`remote_invoke_result`] maps how its runner saw it end, and the outcome
//! it posted through the workflow API, to the run's [`InvokeRunResult`].

use std::time::Duration;

/// A posted error field as persisted: a JSON string is the producer's own
/// text, kept as it was; any other value is its JSON.
fn verbatim(value: serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text,
        other => other.to_string(),
    }
}

/// The lifecycle result of an outcome posted through the workflow API.
// Same shape as the lifted WIT result of the lifecycle entry it stands in for.
#[allow(clippy::result_large_err)]
fn posted_outcome(
    outcome: runtara_workflow_api::PostedOutcome,
) -> Result<crate::lifecycle::WorkflowOutcome, crate::lifecycle::WorkflowErrorInfo> {
    use crate::lifecycle::{
        SignalWait, WorkflowErrorInfo, WorkflowOutcome, WorkflowSuspension, WorkflowWake,
    };
    use runtara_workflow_api::{PostedOutcome, Wake};
    match outcome {
        PostedOutcome::Completed(output) => Ok(WorkflowOutcome::Completed(output)),
        PostedOutcome::Suspended(suspension) => {
            Ok(WorkflowOutcome::Suspended(WorkflowSuspension {
                wakes: suspension
                    .wakes
                    .into_iter()
                    .map(|wake| match wake {
                        Wake::At(ms) => WorkflowWake::At(ms),
                        Wake::OnSignal(wait) => WorkflowWake::OnSignal(SignalWait {
                            checkpoint_id: wait.checkpoint_id,
                            deadline_ms: wait.deadline_ms,
                        }),
                        Wake::OnResume => WorkflowWake::OnResume,
                        Wake::Instances(id) => WorkflowWake::Instances(id),
                    })
                    .collect(),
                // A workflow keeps its state in checkpoints.
                state: Vec::new(),
            }))
        }
        PostedOutcome::Failed(error) => Err(WorkflowErrorInfo {
            code: error.code,
            message: error.message,
            category: error.category,
            severity: error.severity,
            retryable: error.retryable,
            retry_after_ms: error.retry_after_ms,
            attributes: error.attributes.map(verbatim),
            details: error.details.map(verbatim),
        }),
    }
}

/// Why a workflow run ended: the outcome it posted through the workflow
/// API, or how its runner saw it end.
#[derive(Debug)]
pub enum InvokeExit {
    /// It posted `completed`: the terminal output.
    Completed(Vec<u8>),
    /// It posted `suspended`: re-invoke when ANY wake fires. A workflow's
    /// suspension state is always empty, so only the wakes remain.
    Suspended(Vec<crate::lifecycle::WorkflowWake>),
    /// It posted `failed`: the terminal failure.
    Failed(crate::lifecycle::WorkflowErrorInfo),
    /// The guest trapped, or its process or VM failed.
    Trapped { reason: String },
    /// The wall-clock budget elapsed.
    Timeout,
    /// The cancel flag was raised.
    Cancelled,
    /// Cleanup exceeded its grace; no cooperative acknowledgement is implied.
    CleanupAborted,
}

/// A run names the waits it parks on as `instances` wakes; take them out of
/// its lifecycle wakes to report apart.
fn split_instance_waits(exit: &mut InvokeExit) -> Vec<String> {
    let mut instance_waits = Vec::new();
    if let InvokeExit::Suspended(wakes) = exit {
        wakes.retain(|wake| match wake {
            crate::lifecycle::WorkflowWake::Instances(id) => {
                if !instance_waits.contains(id) {
                    instance_waits.push(id.clone());
                }
                false
            }
            _ => true,
        });
    }
    instance_waits
}

/// How a `wasi:cli/run` guest that ran outside this process ended, as its
/// runner observed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteGuestExit {
    /// `run` returned, whatever it returned.
    Returned,
    /// The guest's process exited with this non-zero code. What it posted
    /// decides, as for `Returned` (a failed workflow exits so too); with
    /// nothing posted it trapped, and the code says so.
    ExitedWith(i32),
    /// The guest trapped, or its process or VM failed, with this reason.
    Trapped(String),
    /// The wall-clock budget elapsed.
    Timeout,
    /// The run was cancelled.
    Cancelled,
}

/// The result of a `wasi:cli/run` workflow whose guest ran elsewhere, from
/// how it ended and what it posted to the launch `launch_id` in `launches`:
/// The launch stops being served.
pub fn remote_invoke_result(
    launches: &crate::api_launches::ApiLaunches,
    launch_id: &str,
    ended: RemoteGuestExit,
    duration: Duration,
) -> InvokeRunResult {
    let fault = launches.fault(launch_id);
    let cleanup_aborted = launches.cleanup_aborted(launch_id);
    let posted = launches.finish(launch_id);
    let mut exit = match (ended, fault, posted) {
        // The runner stopped it because its cleanup alarm expired.
        _ if cleanup_aborted => InvokeExit::CleanupAborted,
        (RemoteGuestExit::Timeout, ..) => InvokeExit::Timeout,
        (RemoteGuestExit::Cancelled, ..) => InvokeExit::Cancelled,
        (_, Some(fault), _) => InvokeExit::Trapped { reason: fault },
        (RemoteGuestExit::Trapped(reason), ..) => InvokeExit::Trapped { reason },
        (RemoteGuestExit::Returned | RemoteGuestExit::ExitedWith(_), None, Some(outcome)) => {
            match posted_outcome(outcome) {
                Ok(crate::lifecycle::WorkflowOutcome::Completed(output)) => {
                    InvokeExit::Completed(output)
                }
                Ok(crate::lifecycle::WorkflowOutcome::Suspended(suspension)) => {
                    InvokeExit::Suspended(suspension.wakes)
                }
                Err(error) => InvokeExit::Failed(error),
            }
        }
        (RemoteGuestExit::Returned, None, None) => InvokeExit::Trapped {
            reason: "workflow run returned without posting an outcome".into(),
        },
        (RemoteGuestExit::ExitedWith(code), None, None) => InvokeExit::Trapped {
            reason: format!("the guest exited with code {code} without posting an outcome"),
        },
    };
    let instance_waits = split_instance_waits(&mut exit);
    InvokeRunResult {
        exit,
        // Measured where the guest ran, not here.
        memory_peak_bytes: 0,
        duration,
        instance_waits,
    }
}

/// Result of one workflow run.
#[derive(Debug)]
pub struct InvokeRunResult {
    pub exit: InvokeExit,
    /// Largest total guest linear memory observed, in bytes, where the
    /// runner reports it; 0 otherwise.
    pub memory_peak_bytes: u64,
    pub duration: Duration,
    /// Instance-wait ids the run's WaitForInstances steps left pending. A
    /// suspended run is woken when any of them settles, besides its
    /// lifecycle wakes.
    pub instance_waits: Vec<String>,
}

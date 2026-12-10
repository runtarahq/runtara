// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The process runner's launcher: each guest is a `runtara-run` process of
//! its own, sandboxed (seccomp and Landlock), its workflow compiled ahead and
//! kept by tenant ([`crate::artifacts::Artifacts`]).
//!
//! The process is handed its compiled workflow on descriptor 3 and on
//! descriptor 4 one
//! end of a socket pair: its workflow API calls come out there, and the
//! runner's [`Relay`] takes them to the run channel. It prints one line when
//! its guest ends (`{"ended": "returned" | "failed" | "trapped" | "timeout"}`),
//! which says what to post for a guest that posted no outcome.

use std::process::Stdio;

use async_trait::async_trait;
use runtara_runner_sdk::protocol::{Isolation, RunSpec, RunState, RunnerDescription, capability};
use runtara_runner_sdk::{Ended, Failure, Guest, Launcher, Relay, RunChannel, Work};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::artifacts::{Artifacts, Runner, StageError};

/// The most of a process's report line, and of its output, kept.
pub const MAX_REPORT_BYTES: u64 = 64 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// Starts each guest as a `runtara-run` process.
pub struct ProcessLauncher {
    artifacts: Artifacts,
    runner: Runner,
}

impl ProcessLauncher {
    /// Keeping compiled workflows in `artifacts`, starting `runner`.
    pub fn new(artifacts: Artifacts, runner: Runner) -> Self {
        Self { artifacts, runner }
    }

    fn opened(&self, work: &Work<'_>) -> Option<Ready> {
        let compiled = self.artifacts.open(work.tenant, work.artifact)?;
        Some(Ready { compiled })
    }
}

/// A compiled workflow, ready to start.
pub struct Ready {
    compiled: std::fs::File,
}

fn staged(what: &str, error: StageError) -> String {
    match error {
        StageError::Fetch(why) => format!("{what} could not be fetched: {why}"),
        StageError::Invalid(why) => format!("{what} is not usable: {why}"),
        StageError::Compile(why) => format!("{what} was refused: {why}"),
        StageError::Internal(message) => {
            tracing::error!(%message, "preparing {what} failed");
            format!("the executor could not prepare {what}")
        }
    }
}

#[async_trait]
impl Launcher for ProcessLauncher {
    type Ready = Ready;
    type Guest = Process;

    fn describe(&self) -> RunnerDescription {
        RunnerDescription {
            kind: "process".to_owned(),
            version: Some(env!("CARGO_PKG_VERSION").to_owned()),
            isolation: Isolation::Process,
            memory_mib: None,
            cpu_millis: None,
            capabilities: vec![
                capability::PREWARM.to_owned(),
                capability::STDERR.to_owned(),
            ],
        }
    }

    fn ready(&self, work: &Work<'_>) -> Option<Ready> {
        self.opened(work)
    }

    async fn prepare(&self, work: &Work<'_>, channel: &RunChannel) -> Result<Ready, String> {
        self.artifacts
            .ensure(work.tenant, work.artifact, || {
                channel.workflow(work.artifact)
            })
            .await
            .map_err(|error| staged("the workflow", error))?;
        self.opened(work)
            .ok_or_else(|| "the executor could not prepare the workflow".to_owned())
    }

    /// Starts a run's process on its compiled workflow, its calls served by
    /// `relay` over a socket pair.
    async fn start(&self, ready: Ready, spec: &RunSpec, relay: &Relay) -> std::io::Result<Process> {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
        ours.set_nonblocking(true)?;
        let ours = tokio::net::UnixStream::from_std(ours)?;
        let mut child = self
            .runner
            .command("run", ready.compiled.into(), theirs.into())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(told(spec).to_string().as_bytes()).await?;
        }
        relay.serve(ours);
        let report = tokio::spawn(read_capped(child.stdout.take(), MAX_REPORT_BYTES));
        let output = tokio::spawn(read_capped(child.stderr.take(), MAX_OUTPUT_BYTES as u64));
        Ok(Process {
            child,
            report: Some(report),
            output: Some(output),
            captured: Vec::new(),
            execution: spec.run.execution.clone(),
        })
    }
}

/// One run's `runtara-run` process.
pub struct Process {
    child: tokio::process::Child,
    report: Option<tokio::task::JoinHandle<Vec<u8>>>,
    output: Option<tokio::task::JoinHandle<Vec<u8>>>,
    /// Its output, once read.
    captured: Vec<u8>,
    execution: String,
}

#[async_trait]
impl Guest for Process {
    async fn ended(&mut self) -> Ended {
        let status = self.child.wait().await;
        let report = match self.report.take() {
            Some(report) => report.await.unwrap_or_default(),
            None => Vec::new(),
        };
        if let Some(output) = self.output.take() {
            self.captured = output.await.unwrap_or_default();
        }
        run_ended(status, &report, &self.captured, &self.execution)
    }

    async fn kill(&mut self) {
        let _ = self.child.start_kill();
        let _ = self.child.wait().await;
    }

    async fn output(&mut self) -> bytes::Bytes {
        // Killed: its pipe closed with it, so what it wrote is all there.
        if let Some(output) = self.output.take() {
            self.captured = output.await.unwrap_or_default();
        }
        bytes::Bytes::from(std::mem::take(&mut self.captured))
    }
}

/// What `runtara-run run` is told on its standard input for `spec`: the
/// guest's limits, and nothing of where its calls go or as whom.
pub fn told(spec: &RunSpec) -> Value {
    let mut told = json!({
        "wasm_memory_bytes": spec.wasm_memory_bytes,
        "lifetime_seconds": spec.lifetime_seconds,
        "env": spec.env,
    });
    if let Some(dry_run) = spec.dry_run {
        told["dry_run"] = json!({ "seed": dry_run.seed });
    }
    told
}

/// How a `runtara-run run` ended, from its exit `status`, the `report` it
/// printed on standard output (`{"ended": "returned" | "failed" | "trapped"
/// | "timeout", "reason": ...}`, its last line) and its `output` on standard
/// error: the run's state, and the failed outcome to post for a guest that
/// posted none. For any launcher that starts `runtara-run` itself (in a
/// process, a container), as `ProcessLauncher` does.
pub fn run_ended(
    status: std::io::Result<std::process::ExitStatus>,
    report: &[u8],
    output: &[u8],
    execution: &str,
) -> Ended {
    let report: Value = String::from_utf8_lossy(report)
        .lines()
        .last()
        .and_then(|line| serde_json::from_str(line).ok())
        .unwrap_or(Value::Null);
    if !output.is_empty() {
        tracing::debug!(execution = %execution, output = %String::from_utf8_lossy(output), "run output");
    }
    let status = match status {
        Ok(status) => status,
        Err(error) => {
            return Ended {
                state: RunState::Failed {
                    reason: format!("waiting for the process failed: {error}"),
                },
                failure: Some(Failure::permanent(
                    "GUEST_KILLED",
                    "the run's process was lost",
                )),
            };
        }
    };
    match status.code() {
        Some(code) => {
            let reason = report["reason"].as_str().unwrap_or_default();
            let failure = match (code, report["ended"].as_str()) {
                (_, Some("timeout")) => Failure::lifetime(),
                (_, Some("trapped")) => {
                    Failure::permanent("GUEST_FAILED", format!("the run trapped: {reason}"))
                }
                (_, Some("returned" | "failed")) => {
                    Failure::permanent("NO_OUTCOME", "the run ended without posting an outcome")
                }
                (2, _) => Failure::permanent("LAUNCH_FAILED", "the run could not be started"),
                _ => Failure::permanent(
                    "GUEST_FAILED",
                    format!("the run's process exited with {code}"),
                ),
            };
            if code == 2 {
                tracing::error!(
                    execution = %execution,
                    output = %String::from_utf8_lossy(output),
                    "the runner refused to start a run"
                );
            }
            Ended {
                state: RunState::Exited {
                    code: i64::from(code),
                },
                failure: Some(failure),
            }
        }
        None => {
            use std::os::unix::process::ExitStatusExt;
            let signal = status.signal().unwrap_or_default();
            Ended {
                state: RunState::Failed {
                    reason: format!("killed by signal {signal}"),
                },
                failure: Some(Failure::permanent(
                    "GUEST_KILLED",
                    format!("the run's process was killed by signal {signal}"),
                )),
            }
        }
    }
}

/// Reads up to `limit` bytes of `reader`, then reads on and keeps nothing: a
/// process blocked on a full pipe would never end.
pub async fn read_capped(reader: Option<impl tokio::io::AsyncRead + Unpin>, limit: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Some(reader) = reader {
        let mut reader = reader.take(limit);
        let _ = reader.read_to_end(&mut bytes).await;
        // Past the limit, read on and keep nothing: a process blocked on a
        // full pipe would never end.
        let mut reader = reader.into_inner();
        let mut discard = [0u8; 8192];
        while matches!(reader.read(&mut discard).await, Ok(read) if read > 0) {}
    }
    bytes
}

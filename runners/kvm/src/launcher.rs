// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Each run in a KVM virtual machine of its own: the sandbox's shim (its
//! spec is shim/src/spec.rs), started in a cgroup scope of its own, which
//! starts `launch` and runs `runtime.elf` and the workflow in the VM.
//!
//! The shim is given a run channel of this runner's ([`crate::channel`]),
//! never the run's real one: the launch credential stays here.
//!
//! Rootless, every run's shim runs as the runner's own user, in the cgroup
//! subtree systemd delegates to that user. That is for a host whose runs all
//! belong to one owner (dev, CI, single-tenant): a uid of each run's own
//! needs root, which this runner does not hold itself.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use runtara_runner_sdk::protocol::{
    GuestLimits, Isolation, Registered, RunSpec, RunState, RunnerDescription, capability,
};
use runtara_runner_sdk::{Ended, Failure, Guest, Launcher, Relay, RunChannel, Work};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

use crate::cache::{Cache, Held};
use crate::channel::{Endpoint, Lease, ShimOutcome};
use crate::fds;

/// The prefix of every unit this runner starts.
pub const UNIT_PREFIX: &str = "runtara-kvm-";
/// The shim's log kept per run, for its end report.
const MAX_LOG_BYTES: u64 = 256 * 1024;
/// How long a stopped shim has to tear its VM down before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(15);

const MIB: u64 = 1024 * 1024;
/// The longest a run that refuels may live: its lifetime, not its fuel,
/// bounds its work.
const MAX_REFUELLING_LIFETIME: u64 = 15 * 60;
/// Compiled code takes about five times its component's size in guest RAM;
/// this leaves a margin.
const CODE_PER_COMPONENT_BYTE: u64 = 6;

/// The sandbox: `shim`, `launch`, `runtime.elf` and `compile`.
#[derive(Clone, Debug)]
pub struct Sandbox {
    pub dir: PathBuf,
}

impl Sandbox {
    pub const FILES: [&str; 4] = ["shim", "launch", "runtime.elf", "compile"];

    pub fn shim(&self) -> PathBuf {
        self.dir.join("shim")
    }

    pub fn compile(&self) -> PathBuf {
        self.dir.join("compile")
    }
}

/// How a run's shim is started.
#[derive(Clone, Debug)]
pub enum Mode {
    /// By the root helper at this socket (`runtara-runner-kvm-helper`):
    /// each run a uid of its own.
    Helper(PathBuf),
    /// By the runner itself, as its own user: every run that one uid.
    Rootless,
}

pub struct KvmLauncher {
    sandbox: Sandbox,
    cache: Cache,
    channel: Endpoint,
    mode: Mode,
    /// What must stay free on the cache's volume for a workflow to be
    /// fetched and compiled.
    min_free_bytes: u64,
}

impl KvmLauncher {
    pub async fn new(
        sandbox: Sandbox,
        state: &Path,
        mode: Mode,
        min_free_bytes: u64,
    ) -> Result<Self, String> {
        let cache = Cache::new(state, &sandbox.compile())?;
        let channel = Endpoint::bind().await?;
        if matches!(mode, Mode::Rootless) {
            stop_left_behind().await;
        }
        Ok(Self {
            sandbox,
            cache,
            channel,
            mode,
            min_free_bytes,
        })
    }
}

/// Asks the helper at `socket` which sandbox it runs: the SHA-256 of its
/// files, which must be this runner's, whose `compile` makes what its
/// runtime loads.
pub async fn helper_sandbox(socket: &Path) -> Result<String, String> {
    let socket = socket.to_owned();
    tokio::task::spawn_blocking(move || {
        let stream = std::os::unix::net::UnixStream::connect(&socket)
            .map_err(|error| format!("the helper at {}: {error}", socket.display()))?;
        fds::send(&stream, br#"{"op":"hello"}"#, &[]).map_err(|error| error.to_string())?;
        let answer: Value = serde_json::from_slice(
            &fds::read_line(&stream).map_err(|error| format!("the helper: {error}"))?,
        )
        .map_err(|_| "the helper's answer is not JSON".to_owned())?;
        answer["sandbox"]
            .as_str()
            .filter(|digest| !digest.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| "the helper could not read its sandbox".to_owned())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// The SHA-256 of a sandbox's files, as the helper reports its own.
pub fn sandbox_digest(sandbox: &Sandbox) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    for file in ["shim", "launch", "runtime.elf", "compile"] {
        digest.update(std::fs::read(sandbox.dir.join(file))?);
    }
    Ok(crate::cache::hex(&digest.finalize()))
}

/// `systemctl --user`, for units of the runner's own user.
fn systemctl() -> tokio::process::Command {
    let mut command = tokio::process::Command::new("systemctl");
    command
        .arg("--user")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    command
}

/// Stops the shims a runner before this one left running (it was killed):
/// their runs are reported lost by their servers, which place them again.
pub async fn stop_left_behind() {
    let Ok(listed) = systemctl()
        .args(["list-units", "--plain", "--no-legend", "--type=scope"])
        .arg(format!("{UNIT_PREFIX}*"))
        .output()
        .await
    else {
        return;
    };
    for unit in String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|unit| unit.starts_with(UNIT_PREFIX))
    {
        tracing::warn!(unit, "stopping a shim left behind");
        let _ = systemctl().args(["stop", unit]).status().await;
    }
}

/// A guest's memory in its VM: its WASM limit, and enough guest RAM for it
/// (twice, as a growing memory moves), for the compiled code of a component
/// of `component_bytes`, and for the runtime's 16 MiB. As MiB: the VM's, and
/// the guest's linear memory.
fn memory(limit_bytes: u64, component_bytes: u64) -> (u64, u64) {
    let wasm = limit_bytes.div_ceil(MIB).clamp(4, 504);
    let code = (component_bytes * CODE_PER_COMPONENT_BYTE).div_ceil(MIB);
    let guest = (wasm * 2 + 16 + code).max(64).next_multiple_of(2).min(1024);
    (
        guest,
        wasm.min((guest - 16 - code.min(guest - 16)) / 2).max(4),
    )
}

/// The shim's spec for `spec`'s run of `held` (shim/src/spec.rs).
fn shim_spec(
    spec: &RunSpec,
    limits: &GuestLimits,
    held: &Held,
    sandbox: &Sandbox,
    channel: Value,
) -> Value {
    let (guest, wasm) = memory(spec.wasm_memory_bytes, held.component_bytes);
    let mut run = json!({
        "execution": spec.run.execution,
        "generation": spec.run.generation,
    });
    if let Some(trace) = &spec.run.trace_id {
        run["trace_id"] = json!(trace);
    }
    let lifetime = spec.lifetime_seconds.clamp(1, 86_400);
    let mut made = json!({
        "protocol": 1,
        "run": run,
        "channel": channel,
        "artifact": {"component": held.compiled},
        "runtime": {"dir": sandbox.dir},
        "guest": {
            "cpu_percent": 100,
            "guest_memory_mib": guest,
            "host_memory_mib": guest + 32,
            "wasm_memory_mib": wasm,
            "lifetime_seconds": lifetime,
            // A composed workflow instantiates one core instance per agent
            // and shim.
            "instances": 1000,
            "tables": 1000,
            "memories": 1000,
            "table_elements": 1_000_000,
            "host_origin": "http://api.runtara.internal",
            "env": spec.env,
        },
    });
    // The server's own guests (its compiler, its validator): the stack they
    // need, and fuel refilled as they yield, bounded by their lifetime.
    if let Some(stack) = limits.wasm_stack_kib {
        made["guest"]["wasm_stack_kib"] = json!(stack);
    }
    if limits.refuel_on_yield {
        made["guest"]["fuel_refuel"] = json!("yield");
        made["guest"]["lifetime_seconds"] = json!(lifetime.min(MAX_REFUELLING_LIFETIME));
    }
    made
}

/// A workflow made ready: what a run starts from.
pub struct Prepared {
    held: Held,
    limits: GuestLimits,
}

pub enum Ready {
    Prepared(Prepared),
    /// Not held, and no room to make it ready: the run is refused as lost,
    /// for its server to place again elsewhere.
    NoRoom(String),
}

#[async_trait]
impl Launcher for KvmLauncher {
    type Ready = Ready;
    type Guest = Run;

    fn describe(&self) -> RunnerDescription {
        RunnerDescription {
            kind: "kvm".to_owned(),
            version: Some(env!("CARGO_PKG_VERSION").to_owned()),
            isolation: Isolation::Vm,
            memory_mib: None,
            cpu_millis: None,
            capabilities: vec![
                capability::PREWARM.to_owned(),
                capability::STDERR.to_owned(),
            ],
        }
    }

    fn ready(&self, work: &Work<'_>) -> Option<Ready> {
        self.cache.get(work.tenant, work.artifact).map(|held| {
            Ready::Prepared(Prepared {
                held,
                limits: work.limits,
            })
        })
    }

    async fn prepare(&self, work: &Work<'_>, channel: &RunChannel) -> Result<Ready, String> {
        // Disk admission: a workflow not held is fetched and compiled only
        // with room left on the cache's volume.
        if self.cache.get(work.tenant, work.artifact).is_none()
            && let Some(free) = self.cache.short_of(self.min_free_bytes)
        {
            tracing::warn!(
                free_mib = free / MIB,
                needed_mib = self.min_free_bytes / MIB,
                "no room to make a workflow ready: refusing its run as lost"
            );
            return Ok(Ready::NoRoom(format!(
                "the runner has {} MiB free for workflows, under its {} MiB",
                free / MIB,
                self.min_free_bytes / MIB
            )));
        }
        let held = self
            .cache
            .ensure(work.tenant, work.artifact, channel.workflow(work.artifact))
            .await?;
        Ok(Ready::Prepared(Prepared {
            held,
            limits: work.limits,
        }))
    }

    async fn start(&self, ready: Ready, spec: &RunSpec, relay: &Relay) -> std::io::Result<Run> {
        let ready = match ready {
            Ready::NoRoom(reason) => return Ok(Run::Refused(reason)),
            Ready::Prepared(prepared) => prepared,
        };
        let lease = self
            .channel
            .lease(relay)
            .await
            .map_err(std::io::Error::other)?;
        let run = uuid::Uuid::new_v4().simple().to_string();
        let unit = format!("{UNIT_PREFIX}{run}");
        let shim_spec = shim_spec(
            spec,
            &ready.limits,
            &ready.held,
            &self.sandbox,
            lease.channel(),
        );
        let (process, stdout, stderr) = match &self.mode {
            Mode::Rootless => {
                let mut command = tokio::process::Command::new("systemd-run");
                command
                    .args([
                        "--user",
                        "--scope",
                        "--quiet",
                        "--collect",
                        "-p",
                        "Delegate=yes",
                    ])
                    .arg(format!("--unit={unit}"))
                    .arg("--")
                    .arg(self.sandbox.shim())
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .kill_on_drop(true);
                let mut child = command.spawn()?;
                if let Some(mut stdin) = child.stdin.take() {
                    // The spec carries the run's credential: written, never logged.
                    let mut bytes = shim_spec.to_string().into_bytes();
                    let written = stdin.write_all(&bytes).await;
                    bytes.fill(0);
                    written?;
                    // A run's spec ends with its input.
                    drop(stdin);
                }
                let stdout: Reader = Box::new(child.stdout.take().ok_or_else(no_pipe)?);
                let stderr: Reader = Box::new(child.stderr.take().ok_or_else(no_pipe)?);
                (Process::Own(child), stdout, stderr)
            }
            Mode::Helper(socket) => {
                let (stdout, stdout_end) = pipe()?;
                let (stderr, stderr_end) = pipe()?;
                let component = std::fs::File::open(&ready.held.compiled)?;
                let mut request = json!({
                    "op": "start",
                    "run": run,
                    "execution": shim_spec["run"]["execution"],
                    "generation": shim_spec["run"]["generation"],
                    "channel": shim_spec["channel"],
                    "guest": shim_spec["guest"],
                });
                if let Some(trace) = shim_spec["run"].get("trace_id") {
                    request["trace_id"] = trace.clone();
                }
                let socket = socket.clone();
                let stream = tokio::task::spawn_blocking(move || {
                    let stream = std::os::unix::net::UnixStream::connect(&socket)?;
                    // The request carries the run's credential: sent, never logged.
                    let mut bytes = request.to_string().into_bytes();
                    let sent = fds::send(
                        &stream,
                        &bytes,
                        &[
                            component.as_raw_fd(),
                            stdout_end.as_raw_fd(),
                            stderr_end.as_raw_fd(),
                        ],
                    );
                    bytes.fill(0);
                    sent?;
                    // Its ends are the shim's now: closed here, so the pipes
                    // end when the shim does.
                    drop((component, stdout_end, stderr_end));
                    let answer: Value = serde_json::from_slice(&fds::read_line(&stream)?)
                        .map_err(|_| std::io::Error::other("the helper's answer is not JSON"))?;
                    if answer["started"] != true {
                        return Err(std::io::Error::other(format!(
                            "the helper did not start the run: {}",
                            answer["error"].as_str().unwrap_or("no reason")
                        )));
                    }
                    Ok(stream)
                })
                .await
                .map_err(std::io::Error::other)??;
                let stdout: Reader =
                    Box::new(tokio::net::unix::pipe::Receiver::from_owned_fd(stdout)?);
                let stderr: Reader =
                    Box::new(tokio::net::unix::pipe::Receiver::from_owned_fd(stderr)?);
                (Process::helped(stream), stdout, stderr)
            }
        };
        let words = tokio::spawn(async move {
            let mut words = Vec::new();
            let mut lines = tokio::io::BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                words.push(line);
            }
            words
        });
        let log = tokio::spawn(async move {
            let mut log = Vec::new();
            let _ = stderr.take(MAX_LOG_BYTES).read_to_end(&mut log).await;
            log
        });
        Ok(Run::Shim(Box::new(Shim {
            process,
            unit,
            lease,
            words: Some(words),
            log: Some(log),
            execution: spec.run.execution.clone(),
        })))
    }

    fn tenants_changed(&self, told: &Registered) {
        self.cache.keep_served(told);
    }
}

/// One run's shim, in its scope.
pub struct Shim {
    process: Process,
    unit: String,
    lease: Lease,
    words: Option<tokio::task::JoinHandle<Vec<String>>>,
    log: Option<tokio::task::JoinHandle<Vec<u8>>>,
    execution: String,
}

type Reader = Box<dyn tokio::io::AsyncRead + Send + Unpin>;

fn no_pipe() -> std::io::Error {
    std::io::Error::other("the shim's pipes")
}

/// A pipe: its read end, and its write end for the shim.
fn pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut ends = [0 as RawFd; 2];
    // SAFETY: pipe2 writes two descriptors into `ends`.
    if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: two new descriptors the kernel just gave.
    Ok(unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) })
}

/// A run's shim: started by this runner, or by the helper.
enum Process {
    Own(tokio::process::Child),
    Helped {
        stream: Arc<std::os::unix::net::UnixStream>,
        /// The shim's exit status, as the helper says it.
        exited: Option<tokio::task::JoinHandle<Option<i32>>>,
        code: Option<Option<i32>>,
    },
}

impl Process {
    fn helped(stream: std::os::unix::net::UnixStream) -> Self {
        let stream = Arc::new(stream);
        let listening = stream.clone();
        let exited = tokio::task::spawn_blocking(move || {
            loop {
                let Ok(line) = fds::read_line(&listening) else {
                    return None;
                };
                if let Ok(answer) = serde_json::from_slice::<Value>(&line)
                    && let Some(code) = answer.get("exited")
                {
                    return code.as_i64().map(|code| code as i32);
                }
            }
        });
        Self::Helped {
            stream,
            exited: Some(exited),
            code: None,
        }
    }

    /// Waits for the shim to exit: its exit status.
    async fn wait(&mut self) -> Option<i32> {
        match self {
            Self::Own(child) => child.wait().await.ok().and_then(|status| status.code()),
            Self::Helped { exited, code, .. } => {
                if let Some(waiting) = exited.take() {
                    *code = Some(waiting.await.ok().flatten());
                }
                code.flatten()
            }
        }
    }

    /// Asks the shim to tear its VM down, and kills it with its scope if it
    /// has not in time.
    async fn stop(&mut self, unit: &str) {
        match self {
            Self::Own(child) => {
                if let Some(pid) = child.id() {
                    // SAFETY: a signal to the shim this runner started.
                    unsafe {
                        libc::kill(pid as libc::pid_t, libc::SIGTERM);
                    }
                }
                if tokio::time::timeout(STOP_GRACE, child.wait())
                    .await
                    .is_err()
                {
                    let _ = systemctl()
                        .args(["kill", "--signal=KILL"])
                        .arg(format!("{unit}.scope"))
                        .status()
                        .await;
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                }
            }
            Self::Helped { stream, .. } => {
                // The helper signals and, past its grace, kills the scope.
                let _ = fds::send(stream, br#"{"op":"stop"}"#, &[]);
                if tokio::time::timeout(STOP_GRACE * 2, self.wait())
                    .await
                    .is_err()
                    && let Self::Helped { stream, .. } = self
                {
                    // Gone from here, the helper stops it all the same.
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                }
            }
        }
    }
}

/// The shim's end report: its `run ended` log line.
fn end_report(log: &[u8]) -> Option<Value> {
    String::from_utf8_lossy(log)
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|line| line["message"] == "run ended")
}

/// The codes the shim reports, as runtara's failures carry them.
fn code(code: &str) -> &'static str {
    match code {
        "STOPPED" => "STOPPED",
        "OUT_OF_MEMORY" => "OUT_OF_MEMORY",
        "GUEST_KILLED" => "GUEST_KILLED",
        "NO_OUTCOME" => "NO_OUTCOME",
        "GUEST_VIOLATION" => "GUEST_VIOLATION",
        "LAUNCH_FAILED" => "LAUNCH_FAILED",
        _ => "GUEST_FAILED",
    }
}

/// How a run ended, from the shim's exit status, its end report and the
/// failed outcome it posted, if any.
fn ended(status: Option<i32>, report: Option<&Value>, posted: Option<ShimOutcome>) -> Ended {
    // Exit 0: the guest posted its outcome.
    if status == Some(0) {
        return Ended {
            state: RunState::Exited { code: 0 },
            failure: None,
        };
    }
    let reason = report
        .and_then(|report| report["reason"].as_str())
        .map(str::to_owned);
    let failure = match (posted, report) {
        (Some(posted), _) => Failure::permanent(code(&posted.code), posted.message),
        (None, Some(report)) => Failure::permanent(
            code(report["code"].as_str().unwrap_or_default()),
            reason
                .clone()
                .unwrap_or_else(|| "the guest failed".to_owned()),
        ),
        (None, None) => Failure::permanent(
            "LAUNCH_FAILED",
            match status {
                Some(2) => "the sandbox refused the run's spec",
                _ => "the sandbox ended without reporting the run",
            },
        ),
    };
    let state = match report {
        Some(report) if report["state"] == "exited" => RunState::Exited {
            code: report["exit_code"].as_i64().unwrap_or(0),
        },
        _ => RunState::Failed {
            reason: reason.unwrap_or_else(|| failure.message.clone()),
        },
    };
    Ended {
        state,
        failure: Some(failure),
    }
}

impl Shim {
    async fn reports(&mut self) -> (Vec<String>, Vec<u8>) {
        let words = match self.words.take() {
            Some(words) => words.await.unwrap_or_default(),
            None => Vec::new(),
        };
        let log = match self.log.take() {
            Some(log) => log.await.unwrap_or_default(),
            None => Vec::new(),
        };
        (words, log)
    }
}

#[async_trait]
impl Guest for Run {
    async fn ended(&mut self) -> Ended {
        match self {
            Self::Shim(shim) => shim.ended().await,
            Self::Refused(reason) => Ended {
                state: RunState::Lost {
                    reason: reason.clone(),
                },
                failure: None,
            },
        }
    }

    async fn kill(&mut self) {
        if let Self::Shim(shim) = self {
            shim.kill().await;
        }
    }

    async fn output(&mut self) -> bytes::Bytes {
        match self {
            Self::Shim(shim) => shim.output().await,
            Self::Refused(_) => bytes::Bytes::new(),
        }
    }
}

/// A placed run: its shim, or refused for want of room.
pub enum Run {
    Shim(Box<Shim>),
    Refused(String),
}

#[async_trait]
impl Guest for Shim {
    async fn ended(&mut self) -> Ended {
        let status = self.process.wait().await;
        let (_, log) = self.reports().await;
        let report = end_report(&log);
        if report.is_none() {
            tracing::warn!(
                execution = %self.execution,
                status = ?status,
                log = %String::from_utf8_lossy(&log[log.len().saturating_sub(2048)..]),
                "the shim ended without its end report"
            );
        }
        ended(status, report.as_ref(), self.lease.outcome())
    }

    async fn kill(&mut self) {
        // The shim tears its VM down on SIGTERM; one that does not in time is
        // killed with everything in its scope.
        self.process.stop(&self.unit).await;
        let _ = self.reports().await;
    }

    async fn output(&mut self) -> bytes::Bytes {
        self.lease.output()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_ram_covers_the_wasm_limit_and_the_code() {
        assert_eq!(memory(4 * MIB, 0), (64, 4));
        assert_eq!(memory(100 * MIB, 0), (216, 100));
        assert_eq!(memory(u64::MAX, 0), (1024, 504));
        assert_eq!(memory(16 * MIB, 5_833_255), (82, 16));
    }

    #[test]
    fn a_run_ends_as_its_guest_or_its_shim_said() {
        let posted = ended(Some(0), None, None);
        assert_eq!(posted.state, RunState::Exited { code: 0 });
        assert!(posted.failure.is_none());

        let report = json!({"message": "run ended", "state": "failed", "code": "OUT_OF_MEMORY",
            "reason": "the run ran out of memory", "outcome": "host"});
        let oom = ended(
            Some(1),
            Some(&report),
            Some(ShimOutcome {
                code: "OUT_OF_MEMORY".into(),
                message: "the run ran out of memory".into(),
            }),
        );
        assert_eq!(
            oom.state,
            RunState::Failed {
                reason: "the run ran out of memory".into()
            }
        );
        assert_eq!(oom.failure.unwrap().code, "OUT_OF_MEMORY");

        let quiet = json!({"message": "run ended", "state": "exited", "code": "NO_OUTCOME",
            "exit_code": 0, "reason": "the guest exited without posting an outcome"});
        let quiet = ended(Some(1), Some(&quiet), None);
        assert_eq!(quiet.state, RunState::Exited { code: 0 });
        assert_eq!(quiet.failure.unwrap().code, "NO_OUTCOME");

        let refused = ended(Some(2), None, None);
        assert_eq!(refused.failure.unwrap().code, "LAUNCH_FAILED");
    }

    #[test]
    fn the_end_report_is_the_last_run_ended_line() {
        let log = b"{\"message\":\"launcher\"}\nnot json\n{\"message\":\"run ended\",\"state\":\"stopped\"}\n";
        assert_eq!(end_report(log).unwrap()["state"], "stopped");
        assert!(end_report(b"{\"message\":\"launcher\"}\n").is_none());
    }

    #[test]
    fn a_shims_spec_has_no_way_out_but_the_workflow_api() {
        let spec: RunSpec = serde_json::from_value(json!({
            "protocol": 1,
            "run": {"execution": "e-1", "generation": 2},
            "channel": {"endpoint": "https://runtara:7444", "credential": "secret",
                        "trust": {"ca_pem": "x"}},
            "wasm_memory_bytes": 64 * MIB,
            "lifetime_seconds": 30,
            "env": {"A": "b"},
        }))
        .unwrap_or_else(|error| panic!("{error}"));
        let held = Held {
            compiled: "/state/c.cwasm".into(),
            component_bytes: 1000,
        };
        let sandbox = Sandbox {
            dir: "/sandbox".into(),
        };
        let made = shim_spec(
            &spec,
            &GuestLimits::default(),
            &held,
            &sandbox,
            json!({"endpoint": "x"}),
        );
        let guest = &made["guest"];
        for absent in [
            "tcp_allow",
            "http_allow",
            "http_public_targets",
            "egress_budget",
            "dns_server",
        ] {
            assert!(guest.get(absent).is_none(), "{absent}");
        }
        assert_eq!(guest["wasm_memory_mib"], 64);
        assert_eq!(guest["env"]["A"], "b");
        assert_eq!(made["channel"]["endpoint"], "x");
        // The runtara credential is not in the shim's spec.
        assert!(!made.to_string().contains("secret"));
        // A tenant's run has the sandbox's fuel and stack.
        assert!(guest.get("fuel_refuel").is_none());
        assert!(guest.get("wasm_stack_kib").is_none());
        // The server's own guests refuel as they yield, for at most 15 minutes.
        let platform = GuestLimits {
            wasm_stack_kib: Some(8192),
            refuel_on_yield: true,
        };
        let mut long = spec;
        long.lifetime_seconds = 3600;
        let made = shim_spec(&long, &platform, &held, &sandbox, json!({}));
        assert_eq!(made["guest"]["fuel_refuel"], "yield");
        assert_eq!(made["guest"]["wasm_stack_kib"], 8192);
        assert_eq!(made["guest"]["lifetime_seconds"], 900);
    }
}

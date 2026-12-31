// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The OCI runner's launcher: each guest is `runtara-run` inside an OCI
//! container of its own, started by an OCI runtime (`runc`, or gVisor's
//! `runsc`) from a bundle made for the run.
//!
//! What a run's container is:
//!
//! - a root filesystem that holds `runtara-run` and nothing else, read-only,
//!   shared by every run, with the host's libraries bound in read-only;
//! - new PID, IPC, UTS, mount, cgroup and network namespaces: the network
//!   namespace has no interface but loopback, so the guest's only way out is
//!   descriptor 4, the socket its workflow API calls go over;
//! - an unprivileged user (65534), no capabilities, no new privileges; or,
//!   for a runner that is not root ([`Runtime::rootless`]), a user namespace
//!   of its own in which the guest's root is the runner's own unprivileged
//!   user, with its cgroup in the subtree systemd delegates to that user;
//! - a cgroup of its own: memory held to the guest's linear memory plus
//!   [`OVERHEAD_BYTES`], and a PID limit, both enforced by the kernel;
//! - under `runsc`, gVisor's user-space kernel beneath all of that.
//!
//! Inside, `runtara-run` sandboxes itself as it does in a process of its own
//! (seccomp, and Landlock where the kernel has it: gVisor's has none, so under
//! `runsc` it runs `--no-landlock`). It gets the compiled workflow on
//! descriptor 3 and the API socket on descriptor 4 (`runc --preserve-fds 2`,
//! `runsc --pass-fd 3:3 --pass-fd 4:4`), and its spec on standard input, as
//! from `runtara-executor`; how it ended is read the same way
//! (`runtara_executor::launcher::run_ended`).
//!
//! Workflows are compiled on the host, by a sandboxed `runtara-run compile`,
//! into the compile cache the process runner keeps
//! (`runtara_executor::artifacts::Artifacts`).

use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use async_trait::async_trait;
use runtara_executor::artifacts::{Artifacts, StageError};
use runtara_executor::launcher::{
    MAX_OUTPUT_BYTES, MAX_REPORT_BYTES, read_capped, run_ended, told,
};
use runtara_runner_sdk::protocol::{Isolation, RunSpec, RunnerDescription, capability};
use runtara_runner_sdk::{Ended, Guest, Launcher, Relay, RunChannel, Work};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

/// What a run's container may use beyond its guest's linear memory: the
/// runtime, Wasmtime and the compiled workflow.
pub const OVERHEAD_BYTES: u64 = 256 * 1024 * 1024;
/// The most processes and threads one run's container holds.
const PIDS: u64 = 128;
/// Container ids this runner makes, so it can tell them from others' after
/// it started again.
const PREFIX: &str = "rr-";

/// Which OCI runtime starts the containers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Runc,
    /// gVisor: a user-space kernel beneath each container.
    Runsc,
}

impl Kind {
    pub fn parse(name: &str) -> Result<Self, String> {
        match name {
            "runc" => Ok(Self::Runc),
            "runsc" => Ok(Self::Runsc),
            other => Err(format!(
                "{other} is not an OCI runtime this runner knows (runc, runsc)"
            )),
        }
    }

    /// Runtime-specific `run` flags that pass host descriptors 3 and 4 into
    /// the guest container at the same descriptor numbers.
    fn preserve_fds_args(self) -> &'static [&'static str] {
        match self {
            Self::Runc => &["--preserve-fds", "2"],
            Self::Runsc => &["--pass-fd", "3:3", "--pass-fd", "4:4"],
        }
    }
}

/// An OCI runtime, and where it keeps its containers' state.
#[derive(Clone, Debug)]
pub struct Runtime {
    pub kind: Kind,
    pub binary: PathBuf,
    /// Its `--root`: this runner's containers alone.
    pub state: PathBuf,
    /// The runner's own uid and gid when it is not root: containers are then
    /// rootless (`runc` only), each in a user namespace that maps them alone,
    /// with cgroups through systemd's delegation.
    pub rootless: Option<(u32, u32)>,
}

impl Runtime {
    fn command(&self) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(&self.binary);
        command.arg("--root").arg(&self.state);
        if let Some((uid, _)) = self.rootless {
            command.args(["--rootless", "true", "--systemd-cgroup"]);
            // Where systemd's user manager listens, for the run's cgroup.
            if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
                command.env("XDG_RUNTIME_DIR", format!("/run/user/{uid}"));
            }
        }
        if self.kind == Kind::Runsc {
            // No interface in the sandbox at all.
            command.arg("--network=none");
        }
        command
    }

    /// Runs `runtime <args>` to its end; its standard output.
    async fn run(&self, args: &[&str]) -> Result<String, String> {
        let output = self
            .command()
            .args(args)
            .stdin(Stdio::null())
            .output()
            .await
            .map_err(|error| format!("{}: {error}", self.binary.display()))?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Err(format!(
                "{} {}: {}",
                self.binary.display(),
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }
    }

    /// Ends and removes every container this runner made.
    pub async fn remove_all(&self) {
        if let Ok(listed) = self.run(&["list", "--quiet"]).await {
            for id in listed
                .lines()
                .map(str::trim)
                .filter(|id| id.starts_with(PREFIX))
            {
                self.remove(id).await;
            }
        }
    }

    /// Ends container `id`, if it runs, and removes it.
    async fn remove(&self, id: &str) {
        let _ = self.run(&["kill", id, "KILL"]).await;
        let _ = self.run(&["delete", "--force", id]).await;
    }
}

/// Starts each guest in a container of its own.
pub struct OciLauncher {
    artifacts: Artifacts,
    runtime: Runtime,
    /// Where each run's bundle is made.
    bundles: PathBuf,
    /// The root filesystem every run's container shares, read-only.
    rootfs: PathBuf,
    /// What `runtara-run` is told besides its subcommand.
    flags: Vec<String>,
}

impl OciLauncher {
    /// Keeping compiled workflows in `artifacts` and its containers' bundles
    /// and root filesystem under `state`, with `runtara-run` from
    /// `run_binary` placed in every container. Containers this runner left
    /// behind (it was killed) are removed first.
    pub async fn new(
        artifacts: Artifacts,
        runtime: Runtime,
        state: &Path,
        run_binary: &Path,
        mut flags: Vec<String>,
    ) -> Result<Self, String> {
        let bundles = state.join("bundles");
        let rootfs = state.join("rootfs");
        for directory in [&runtime.state, &bundles, &rootfs] {
            std::fs::create_dir_all(directory)
                .map_err(|error| format!("{}: {error}", directory.display()))?;
        }
        for point in ["proc", "dev", "tmp", "lib", "lib64", "usr"] {
            std::fs::create_dir_all(rootfs.join(point))
                .map_err(|error| format!("the container root: {error}"))?;
        }
        let placed = rootfs.join("runtara-run");
        std::fs::copy(run_binary, &placed)
            .map_err(|error| format!("{}: {error}", run_binary.display()))?;
        set_mode(&placed, 0o755)?;
        if runtime.kind == Kind::Runsc && !flags.iter().any(|flag| flag == "--no-landlock") {
            // gVisor's kernel has no Landlock; gVisor is that layer here.
            flags.push("--no-landlock".to_owned());
        }
        let launcher = Self {
            artifacts,
            runtime,
            bundles,
            rootfs,
            flags,
        };
        launcher.remove_left_behind().await;
        Ok(launcher)
    }

    /// Removes the containers and bundles a runner before this one left.
    async fn remove_left_behind(&self) {
        self.runtime.remove_all().await;
        if let Ok(entries) = std::fs::read_dir(&self.bundles) {
            for entry in entries.flatten() {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    }

    /// Whether `runtara-run`'s sandbox holds inside a container here: what
    /// `runtara-run selftest` reports from one.
    pub async fn selftest(&self) -> Result<String, String> {
        let id = format!("{PREFIX}selftest-{}", uuid::Uuid::new_v4().simple());
        let bundle = self.bundle(&id, &["selftest"], 64 * 1024 * 1024)?;
        let output = self
            .runtime
            .command()
            .args(["run", "--bundle"])
            .arg(&bundle)
            .arg(&id)
            .stdin(Stdio::null())
            .output()
            .await
            .map_err(|error| format!("{}: {error}", self.runtime.binary.display()));
        self.runtime.remove(&id).await;
        let _ = std::fs::remove_dir_all(&bundle);
        let output = output?;
        let report = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if output.status.success() {
            Ok(report)
        } else {
            Err(format!(
                "the sandbox does not hold in a container here: {report} {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }
    }

    /// Makes container `id`'s bundle: `runtara-run <args>` held to
    /// `memory_bytes`. Its directory.
    fn bundle(&self, id: &str, args: &[&str], memory_bytes: u64) -> Result<PathBuf, String> {
        let bundle = self.bundles.join(id);
        std::fs::create_dir_all(&bundle).map_err(|error| format!("a run's bundle: {error}"))?;
        let mut process_args = vec!["/runtara-run".to_owned()];
        process_args.extend(args.iter().map(|arg| (*arg).to_owned()));
        process_args.extend(self.flags.iter().cloned());
        let config = config(
            &self.rootfs,
            &process_args,
            memory_bytes,
            self.runtime.rootless,
        );
        std::fs::write(bundle.join("config.json"), config.to_string())
            .map_err(|error| format!("a run's bundle: {error}"))?;
        Ok(bundle)
    }
}

/// An OCI runtime configuration for one run: see the module's description.
fn config(
    rootfs: &Path,
    args: &[String],
    memory_bytes: u64,
    rootless: Option<(u32, u32)>,
) -> Value {
    let mut mounts = vec![
        json!({"destination": "/proc", "type": "proc", "source": "proc"}),
        json!({"destination": "/dev", "type": "tmpfs", "source": "tmpfs",
               "options": ["nosuid", "strictatime", "mode=755", "size=65536k"]}),
        json!({"destination": "/tmp", "type": "tmpfs", "source": "tmpfs",
               "options": ["nosuid", "nodev", "noexec", "size=1m"]}),
    ];
    // The host's libraries, for a dynamically linked runtara-run.
    for library in ["/lib", "/lib64", "/usr"] {
        if Path::new(library).exists() {
            mounts.push(
                json!({"destination": library, "type": "bind", "source": library,
                               "options": ["rbind", "ro", "nosuid", "nodev"]}),
            );
        }
    }
    let mut namespaces = vec![
        json!({"type": "pid"}),
        json!({"type": "ipc"}),
        json!({"type": "uts"}),
        json!({"type": "mount"}),
        json!({"type": "network"}),
        json!({"type": "cgroup"}),
    ];
    // Rootless: the guest's root is the runner's own user, mapped alone.
    let (user, mappings) = match rootless {
        Some((uid, gid)) => {
            namespaces.push(json!({"type": "user"}));
            (
                json!({"uid": 0, "gid": 0}),
                Some((
                    json!([{"containerID": 0, "hostID": uid, "size": 1}]),
                    json!([{"containerID": 0, "hostID": gid, "size": 1}]),
                )),
            )
        }
        None => (json!({"uid": 65534, "gid": 65534}), None),
    };
    let mut config = json!({
        "ociVersion": "1.0.2",
        "process": {
            "terminal": false,
            "user": user,
            "args": args,
            "env": [],
            "cwd": "/",
            "noNewPrivileges": true,
            "capabilities": {"bounding": [], "effective": [], "permitted": [], "ambient": []},
            "rlimits": [{"type": "RLIMIT_NOFILE", "hard": 1024, "soft": 1024}],
        },
        "root": {"path": rootfs, "readonly": true},
        "hostname": "run",
        "mounts": mounts,
        "linux": {
            "namespaces": namespaces,
            "resources": {
                "memory": {"limit": memory_bytes, "swap": memory_bytes},
                "pids": {"limit": PIDS},
            },
            "maskedPaths": [
                "/proc/acpi", "/proc/kcore", "/proc/keys", "/proc/latency_stats",
                "/proc/timer_list", "/proc/timer_stats", "/proc/sched_debug",
                "/proc/scsi", "/sys/firmware",
            ],
            "readonlyPaths": [
                "/proc/asound", "/proc/bus", "/proc/fs", "/proc/irq",
                "/proc/sys", "/proc/sysrq-trigger",
            ],
        },
    });
    if let Some((uids, gids)) = mappings {
        config["linux"]["uidMappings"] = uids;
        config["linux"]["gidMappings"] = gids;
    }
    config
}

fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// A compiled workflow, open.
pub struct Ready {
    compiled: std::fs::File,
}

fn staged(error: StageError) -> String {
    match error {
        StageError::Fetch(why) => format!("the workflow could not be fetched: {why}"),
        StageError::Invalid(why) => format!("the workflow is not usable: {why}"),
        StageError::Compile(why) => format!("the workflow was refused: {why}"),
        StageError::Internal(message) => {
            tracing::error!(%message, "preparing the workflow failed");
            "the runner could not prepare the workflow".to_owned()
        }
    }
}

#[async_trait]
impl Launcher for OciLauncher {
    type Ready = Ready;
    type Guest = Container;

    fn describe(&self) -> RunnerDescription {
        RunnerDescription {
            kind: match self.runtime.kind {
                Kind::Runc => "oci",
                Kind::Runsc => "oci-gvisor",
            }
            .to_owned(),
            version: Some(env!("CARGO_PKG_VERSION").to_owned()),
            isolation: Isolation::Container,
            memory_mib: None,
            cpu_millis: None,
            capabilities: vec![
                capability::PREWARM.to_owned(),
                capability::STDERR.to_owned(),
            ],
        }
    }

    fn ready(&self, work: &Work<'_>) -> Option<Ready> {
        self.artifacts
            .open(work.tenant, work.artifact)
            .map(|compiled| Ready { compiled })
    }

    async fn prepare(&self, work: &Work<'_>, channel: &RunChannel) -> Result<Ready, String> {
        self.artifacts
            .ensure(work.tenant, work.artifact, || {
                channel.workflow(work.artifact)
            })
            .await
            .map_err(staged)?;
        self.ready(work)
            .ok_or_else(|| "the runner could not prepare the workflow".to_owned())
    }

    /// Starts a run's container on its compiled workflow, its calls served by
    /// `relay` over a socket pair.
    async fn start(
        &self,
        ready: Ready,
        spec: &RunSpec,
        relay: &Relay,
    ) -> std::io::Result<Container> {
        let id = format!("{PREFIX}{}", uuid::Uuid::new_v4().simple());
        let memory = spec.wasm_memory_bytes.saturating_add(OVERHEAD_BYTES);
        let bundle = self
            .bundle(&id, &["run"], memory)
            .map_err(std::io::Error::other)?;
        let (ours, theirs) = std::os::unix::net::UnixStream::pair()?;
        ours.set_nonblocking(true)?;
        let ours = tokio::net::UnixStream::from_std(ours)?;
        let mut command = self.runtime.command();
        command
            .arg("run")
            .args(self.runtime.kind.preserve_fds_args())
            .arg("--bundle")
            .arg(&bundle)
            .arg(&id)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        on_three_and_four(&mut command, ready.compiled.into(), theirs.into());
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                let _ = std::fs::remove_dir_all(&bundle);
                return Err(error);
            }
        };
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(told(spec).to_string().as_bytes()).await?;
        }
        relay.serve(ours);
        let report = tokio::spawn(read_capped(child.stdout.take(), MAX_REPORT_BYTES));
        let output = tokio::spawn(read_capped(child.stderr.take(), MAX_OUTPUT_BYTES as u64));
        Ok(Container {
            child,
            id,
            bundle,
            runtime: self.runtime.clone(),
            report: Some(report),
            output: Some(output),
            captured: Vec::new(),
            execution: spec.run.execution.clone(),
            removed: false,
        })
    }
}

/// Has `command`'s process (the OCI runtime, which hands them on as the
/// container's via [`Kind::preserve_fds_args`]) hold `three` and `four` as
/// descriptors 3 and 4.
fn on_three_and_four(command: &mut tokio::process::Command, three: OwnedFd, four: OwnedFd) {
    use std::os::fd::AsRawFd;
    // SAFETY: only fcntl, dup2 and close, which are async-signal-safe.
    unsafe {
        command.pre_exec(move || {
            // Out of the way first: either descriptor may already sit on 3 or 4.
            let high_three = libc::fcntl(three.as_raw_fd(), libc::F_DUPFD, 10);
            let high_four = libc::fcntl(four.as_raw_fd(), libc::F_DUPFD, 10);
            if high_three < 0
                || high_four < 0
                || libc::dup2(high_three, 3) < 0
                || libc::dup2(high_four, 4) < 0
            {
                return Err(std::io::Error::last_os_error());
            }
            libc::close(high_three);
            libc::close(high_four);
            Ok(())
        });
    }
}

/// One run's container.
pub struct Container {
    /// The runtime, running the container in the foreground.
    child: tokio::process::Child,
    id: String,
    bundle: PathBuf,
    runtime: Runtime,
    report: Option<tokio::task::JoinHandle<Vec<u8>>>,
    output: Option<tokio::task::JoinHandle<Vec<u8>>>,
    captured: Vec<u8>,
    execution: String,
    removed: bool,
}

impl Container {
    async fn remove(&mut self) {
        if !self.removed {
            self.runtime.remove(&self.id).await;
            let _ = std::fs::remove_dir_all(&self.bundle);
            self.removed = true;
        }
    }
}

#[async_trait]
impl Guest for Container {
    async fn ended(&mut self) -> Ended {
        let status = self.child.wait().await;
        let report = match self.report.take() {
            Some(report) => report.await.unwrap_or_default(),
            None => Vec::new(),
        };
        if let Some(output) = self.output.take() {
            self.captured = output.await.unwrap_or_default();
        }
        self.remove().await;
        run_ended(status, &report, &self.captured, &self.execution)
    }

    async fn kill(&mut self) {
        // The runtime in the foreground does not pass on a kill of itself:
        // the container is ended by its id.
        self.remove().await;
        let _ = self.child.start_kill();
        let _ = self.child.wait().await;
    }

    async fn output(&mut self) -> bytes::Bytes {
        if let Some(output) = self.output.take() {
            self.captured = output.await.unwrap_or_default();
        }
        bytes::Bytes::from(std::mem::take(&mut self.captured))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_runs_container_holds_runtara_run_alone_with_no_way_out_but_its_socket() {
        let config = config(
            Path::new("/state/rootfs"),
            &["/runtara-run".into(), "run".into()],
            512 * 1024 * 1024,
            None,
        );
        assert_eq!(config["root"]["readonly"], true);
        assert_eq!(config["process"]["user"]["uid"], 65534);
        assert_eq!(config["process"]["noNewPrivileges"], true);
        assert_eq!(config["process"]["capabilities"]["bounding"], json!([]));
        assert_eq!(config["process"]["env"], json!([]));
        let namespaces: Vec<&str> = config["linux"]["namespaces"]
            .as_array()
            .unwrap()
            .iter()
            .map(|namespace| namespace["type"].as_str().unwrap())
            .collect();
        for namespace in ["pid", "ipc", "uts", "mount", "network", "cgroup"] {
            assert!(namespaces.contains(&namespace), "{namespace}");
        }
        assert_eq!(
            config["linux"]["resources"]["memory"]["limit"],
            512 * 1024 * 1024
        );
        // Nothing but the libraries is bound in, and each read-only.
        for mount in config["mounts"].as_array().unwrap() {
            if mount["type"] == "bind" {
                assert!(
                    mount["options"].as_array().unwrap().contains(&json!("ro")),
                    "{mount}"
                );
                assert!(["/lib", "/lib64", "/usr"].contains(&mount["source"].as_str().unwrap()));
            }
        }
    }

    #[test]
    fn a_rootless_runs_root_is_the_runners_own_user_alone() {
        let config = config(
            Path::new("/state/rootfs"),
            &["/runtara-run".into(), "run".into()],
            512 * 1024 * 1024,
            Some((1003, 1004)),
        );
        assert_eq!(config["process"]["user"]["uid"], 0);
        assert_eq!(
            config["linux"]["uidMappings"],
            json!([{"containerID": 0, "hostID": 1003, "size": 1}])
        );
        assert_eq!(
            config["linux"]["gidMappings"],
            json!([{"containerID": 0, "hostID": 1004, "size": 1}])
        );
        assert!(
            config["linux"]["namespaces"]
                .as_array()
                .unwrap()
                .contains(&json!({"type": "user"}))
        );
        assert_eq!(config["process"]["capabilities"]["bounding"], json!([]));
        assert_eq!(config["process"]["noNewPrivileges"], true);
    }

    /// A container the launcher's way, running `args` (a program of the
    /// host's, bound in through `/usr`), held to `memory_bytes`: its exit
    /// status and standard output. Rootless unless root, as the runner is.
    async fn contain(
        dir: &Path,
        name: &str,
        args: &[&str],
        memory_bytes: u64,
    ) -> (std::process::ExitStatus, String) {
        let rootfs = dir.join("rootfs");
        for point in ["proc", "dev", "tmp", "lib", "lib64", "usr"] {
            std::fs::create_dir_all(rootfs.join(point)).unwrap();
        }
        // SAFETY: geteuid, getuid and getgid have no preconditions.
        let rootless =
            (unsafe { libc::geteuid() } != 0).then(|| unsafe { (libc::getuid(), libc::getgid()) });
        let runtime = Runtime {
            kind: Kind::Runc,
            binary: "runc".into(),
            state: dir.join("state"),
            rootless,
        };
        let bundle = dir.join(name);
        std::fs::create_dir_all(&bundle).unwrap();
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        std::fs::write(
            bundle.join("config.json"),
            config(&rootfs, &args, memory_bytes, rootless).to_string(),
        )
        .unwrap();
        let id = format!("{PREFIX}test-{name}-{}", uuid::Uuid::new_v4().simple());
        let output = runtime
            .command()
            .args(["run", "--bundle"])
            .arg(&bundle)
            .arg(&id)
            .stdin(Stdio::null())
            .output()
            .await
            .unwrap();
        runtime.remove(&id).await;
        (
            output.status,
            String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        )
    }

    /// The kernel holds a run's container to its memory: one that takes more
    /// is killed, alone, and another beside it goes on. And a container has
    /// no network interface but loopback. Needs `runc` and cgroup v2 (and,
    /// not as root, systemd's delegation): `RUNTARA_RUNNER_OCI_TEST=1`.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_run_over_its_memory_is_killed_alone_and_has_no_way_out() {
        if std::env::var_os("RUNTARA_RUNNER_OCI_TEST").is_none() {
            eprintln!("skipped: set RUNTARA_RUNNER_OCI_TEST=1 where runc can start containers");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let held = 64 * 1024 * 1024;
        let over = "b = bytearray(512 * 1024 * 1024); b[::4096] = b'x' * len(b[::4096]); print('survived')";
        let calm = [
            "/usr/bin/python3",
            "-c",
            "import time; time.sleep(3); print('fine')",
        ];
        let greedy_args = ["/usr/bin/python3", "-c", over];
        let (beside, greedy) = tokio::join!(
            contain(dir.path(), "beside", &calm, held),
            contain(dir.path(), "greedy", &greedy_args, held),
        );
        assert!(
            !greedy.0.success(),
            "the greedy run was not stopped: {greedy:?}"
        );
        assert_ne!(greedy.1, "survived");
        // Killed (SIGKILL, 128 + 9), as the kernel's OOM killer does.
        assert_eq!(greedy.0.code(), Some(137), "{greedy:?}");
        assert!(beside.0.success(), "{beside:?}");
        assert_eq!(beside.1, "fine");
        // The control: the same program, held to more than it takes, lives.
        // So it was the limit that killed it above, and nothing else.
        let roomy = contain(dir.path(), "roomy", &greedy_args, 1024 * 1024 * 1024).await;
        assert!(roomy.0.success(), "{roomy:?}");
        assert_eq!(roomy.1, "survived");
        let (status, interfaces) = contain(
            dir.path(),
            "network",
            &[
                "/usr/bin/python3",
                "-c",
                "import socket; print(sorted(name for _, name in socket.if_nameindex()))",
            ],
            held,
        )
        .await;
        assert!(status.success(), "{interfaces}");
        assert_eq!(interfaces, "['lo']");
    }

    #[test]
    fn runtimes_are_named() {
        assert_eq!(Kind::parse("runc").unwrap(), Kind::Runc);
        assert_eq!(Kind::parse("runsc").unwrap(), Kind::Runsc);
        assert!(Kind::parse("crun").is_err());
    }

    #[test]
    fn each_runtime_uses_its_own_fd_passing_flags() {
        assert_eq!(Kind::Runc.preserve_fds_args(), &["--preserve-fds", "2"]);
        assert_eq!(
            Kind::Runsc.preserve_fds_args(),
            &["--pass-fd", "3:3", "--pass-fd", "4:4"]
        );
    }
}

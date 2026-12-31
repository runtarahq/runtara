// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `runtara-runner-kvm-helper`: what runtara-runner-kvm cannot do without
//! root, and nothing else. It starts each run's `shim` as root, in a
//! system scope of its own, and the shim drops to a uid of that run's own.
//! So a guest that escaped its VM and the VMM's confinement holds a uid that
//! owns nothing, not the runner's, and not another run's.
//!
//! It serves one runner, by uid (`SO_PEERCRED`), on a Unix socket. The
//! runner never names what root acts on:
//! - the uid is the helper's pick, from its range;
//! - the sandbox (`shim`, `launch`, `runtime.elf`) is the helper's;
//! - the compiled workflow comes as an open descriptor, copied into the
//!   run's own directory, readable by the run's uid alone;
//! - the shim's spec is written by the helper, from the fields it takes:
//!   the run, its channel (HTTPS on loopback), and the guest's sizing, which
//!   may carry no network of its own;
//! - it stops only the units it started, through a pidfd.
//!
//! ```text
//! runtara-runner-kvm-helper, as root:
//!     RUNTARA_RUNNER_KVM_HELPER_SOCKET   default /run/runtara-runner-kvm/helper.sock
//!     RUNTARA_RUNNER_KVM_HELPER_RUNNER   the runner's user: the one uid served
//!     RUNTARA_RUNNER_KVM_HELPER_SANDBOX  the sandbox, root's own
//!     RUNTARA_RUNNER_KVM_HELPER_UIDS     the runs' uids, default 61000-61999
//!     RUNTARA_RUNNER_KVM_HELPER_STATE    default /var/lib/runtara-runner-kvm-helper
//! ```
//!
//! One connection per run: the runner sends `start` with the run's
//! descriptors (its compiled workflow, and the shim's standard output and
//! error); the helper answers `{"started": true}` or `{"error": ...}`, then
//! `{"exited": code}` when the shim has. `{"op": "stop"}`, or the runner
//! going away, stops the run.

#[path = "../fds.rs"]
mod fds;

use std::collections::BTreeSet;
use std::io::Write;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

const UNIT_PREFIX: &str = "runtara-kvm-";
const SLICE: &str = "runtara-kvm.slice";
/// How long a stopped shim has to tear its VM down before its scope is
/// killed.
const STOP_GRACE: Duration = Duration::from_secs(15);
/// What a guest may not be given: a network of its own.
const NO_NETWORK: [&str; 7] = [
    "tcp_allow",
    "http_allow",
    "http_public_targets",
    "http_runtime_digest",
    "http_trust",
    "dns_server",
    "egress_budget",
];

struct Helper {
    runner: u32,
    sandbox: PathBuf,
    runs: PathBuf,
    uids: (u32, u32),
    taken: Mutex<BTreeSet<u32>>,
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn uid_of(user: &str) -> Result<u32, String> {
    if let Ok(uid) = user.parse() {
        return Ok(uid);
    }
    let name = std::ffi::CString::new(user).map_err(|_| "not a user name".to_owned())?;
    // SAFETY: getpwnam reads a NUL-terminated name; the entry is read at once.
    let entry = unsafe { libc::getpwnam(name.as_ptr()) };
    if entry.is_null() {
        return Err(format!("no user {user}"));
    }
    // SAFETY: a non-null entry from getpwnam.
    Ok(unsafe { (*entry).pw_uid })
}

fn parse_uids(range: &str) -> Result<(u32, u32), String> {
    let (low, high) = range
        .split_once('-')
        .ok_or("RUNTARA_RUNNER_KVM_HELPER_UIDS is LOW-HIGH")?;
    let (low, high): (u32, u32) = (
        low.parse().map_err(|_| "not a uid")?,
        high.parse().map_err(|_| "not a uid")?,
    );
    if low < 1000 || high < low || high - low > 1_000_000 {
        return Err("RUNTARA_RUNNER_KVM_HELPER_UIDS must be at least 1000, LOW-HIGH".into());
    }
    Ok((low, high))
}

impl Helper {
    fn take_uid(&self) -> Option<u32> {
        let mut taken = self.taken.lock().unwrap_or_else(|p| p.into_inner());
        let uid = (self.uids.0..=self.uids.1).find(|uid| !taken.contains(uid))?;
        taken.insert(uid);
        Some(uid)
    }

    fn give_back(&self, uid: u32) {
        self.taken
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&uid);
    }
}

/// The shim's spec, from what the runner may say. `None` says what is
/// wrong.
fn spec_for(
    request: &Value,
    component: &Path,
    sandbox: &Path,
    uid: u32,
) -> Result<Value, &'static str> {
    let execution = request["execution"].as_str().ok_or("no execution")?;
    let generation = request["generation"].as_u64().ok_or("no generation")?;
    let channel = &request["channel"];
    let endpoint = channel["endpoint"].as_str().ok_or("no endpoint")?;
    // The runner's own endpoint: on loopback, never elsewhere.
    if !loopback_endpoint(endpoint) {
        return Err("the channel is not the runner's loopback endpoint");
    }
    let credential = channel["credential"].as_str().ok_or("no credential")?;
    let ca_pem = channel["trust"]["ca_pem"]
        .as_str()
        .ok_or("no channel trust")?;
    let guest = request["guest"].as_object().ok_or("no guest")?;
    if NO_NETWORK.iter().any(|field| guest.contains_key(*field)) {
        return Err("a guest gets no network of its own");
    }
    let mut run = json!({"execution": execution, "generation": generation});
    if let Some(trace) = request["trace_id"].as_str() {
        run["trace_id"] = json!(trace);
    }
    Ok(json!({
        "protocol": 1,
        "run": run,
        "channel": {"endpoint": endpoint, "credential": credential, "trust": {"ca_pem": ca_pem}},
        "artifact": {"component": component},
        "runtime": {"dir": sandbox},
        "uid": uid,
        "gid": uid,
        "guest": guest,
    }))
}

/// Whether `endpoint` is a run's place on the runner's endpoint, exactly:
/// `https://127.0.0.1:<port>/r/<lease>`. Not a prefix: `https://127.0.0.1:1@host/`
/// names `host`, with `127.0.0.1:1` as its user.
fn loopback_endpoint(endpoint: &str) -> bool {
    let Some(rest) = endpoint.strip_prefix("https://127.0.0.1:") else {
        return false;
    };
    let Some((port, lease)) = rest.split_once("/r/") else {
        return false;
    };
    !port.is_empty()
        && port.len() <= 5
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|port| port != 0)
        && valid_run(lease)
}

fn reply(stream: &UnixStream, message: Value) {
    let _ = fds::send(stream, message.to_string().as_bytes(), &[]);
}

/// A run's directory, owned by its uid alone, holding its compiled
/// workflow, copied from `component`.
fn prepare(runs: &Path, run: &str, uid: u32, component: OwnedFd) -> std::io::Result<PathBuf> {
    let directory = runs.join(run);
    std::fs::create_dir(&directory)?;
    std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
    let path = directory.join("component.cwasm");
    let mut copy = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o400)
        .open(&path)?;
    std::io::copy(&mut std::fs::File::from(component), &mut copy)?;
    copy.sync_all()?;
    drop(copy);
    std::os::unix::fs::chown(&path, Some(uid), Some(uid))?;
    std::os::unix::fs::chown(&directory, Some(uid), Some(uid))?;
    Ok(path)
}

fn valid_run(run: &str) -> bool {
    run.len() == 32
        && run
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Signals the process `pidfd` refers to: never another one that took its
/// pid.
fn signal(pidfd: RawFd, signal: libc::c_int) {
    // SAFETY: pidfd_send_signal with a pidfd this helper holds.
    unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd,
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        );
    }
}

fn kill_unit(unit: &str) {
    let _ = Command::new("systemctl")
        .args(["kill", "--signal=KILL"])
        .arg(format!("{unit}.scope"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Serves one run's connection, start to end.
fn serve(helper: &Helper, stream: UnixStream) {
    match fds::peer_uid(&stream) {
        Ok(uid) if uid == helper.runner => {}
        _ => return,
    }
    let Ok((line, descriptors)) = fds::receive(&stream) else {
        return;
    };
    let Ok(request) = serde_json::from_slice::<Value>(&line) else {
        return reply(&stream, json!({"error": "not JSON"}));
    };
    match request["op"].as_str() {
        Some("hello") => {
            return reply(
                &stream,
                json!({"sandbox": sandbox_digest(&helper.sandbox).unwrap_or_default()}),
            );
        }
        Some("start") => {}
        _ => return reply(&stream, json!({"error": "no such op"})),
    }
    let run = request["run"].as_str().unwrap_or_default().to_owned();
    if !valid_run(&run) {
        return reply(&stream, json!({"error": "not a run id"}));
    }
    let [component, stdout, stderr]: [OwnedFd; 3] = match descriptors.try_into() {
        Ok(three) => three,
        Err(_) => return reply(&stream, json!({"error": "three descriptors"})),
    };
    let Some(uid) = helper.take_uid() else {
        return reply(&stream, json!({"error": "no uid free"}));
    };
    let directory = helper.runs.join(&run);
    let cleanup = |helper: &Helper| {
        let _ = std::fs::remove_dir_all(&directory);
        helper.give_back(uid);
    };
    let path = match prepare(&helper.runs, &run, uid, component) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("runtara-runner-kvm-helper: preparing run {run}: {error}");
            cleanup(helper);
            return reply(&stream, json!({"error": "the run could not be prepared"}));
        }
    };
    let mut spec = match spec_for(&request, &path, &helper.sandbox, uid) {
        Ok(spec) => spec.to_string().into_bytes(),
        Err(why) => {
            cleanup(helper);
            return reply(&stream, json!({"error": why}));
        }
    };
    let unit = format!("{UNIT_PREFIX}{run}");
    let child = Command::new("systemd-run")
        .args(["--scope", "--quiet", "--collect", "-p", "Delegate=yes"])
        .arg(format!("--slice={SLICE}"))
        .arg(format!("--unit={unit}"))
        .arg("--")
        .arg(helper.sandbox.join("shim"))
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(error) => {
            spec.fill(0);
            eprintln!("runtara-runner-kvm-helper: starting run {run}: {error}");
            cleanup(helper);
            return reply(&stream, json!({"error": "the shim could not be started"}));
        }
    };
    // SAFETY: pidfd_open on the child this helper just started, not yet reaped.
    let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, child.id() as libc::pid_t, 0) };
    let pidfd = if pidfd < 0 {
        None
    } else {
        // SAFETY: a new descriptor the kernel just gave.
        Some(Arc::new(unsafe {
            <OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(pidfd as RawFd)
        }))
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&spec);
    }
    spec.fill(0);
    reply(&stream, json!({"started": true}));
    // The runner asks for a stop, or goes away: the run stops.
    let watcher = {
        let (stream, pidfd, unit) = (stream.try_clone(), pidfd.clone(), unit.clone());
        std::thread::spawn(move || {
            if let Ok(stream) = stream {
                let _ = fds::read_line(&stream);
            }
            if let Some(pidfd) = &pidfd {
                signal(pidfd.as_raw_fd(), libc::SIGTERM);
                // SAFETY: poll on the pidfd: readable once the shim exits.
                let mut ready = libc::pollfd {
                    fd: pidfd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                let ended = unsafe { libc::poll(&mut ready, 1, STOP_GRACE.as_millis() as i32) };
                if ended == 0 {
                    kill_unit(&unit);
                }
            }
        })
    };
    let code = child.wait().ok().and_then(|status| status.code());
    // Whatever the VMM left in the scope goes with it.
    kill_unit(&unit);
    cleanup(helper);
    reply(&stream, json!({"exited": code}));
    let _ = stream.shutdown(std::net::Shutdown::Both);
    let _ = watcher.join();
}

/// The SHA-256 of the sandbox's files, in order: a runner checks that it
/// compiles for the runtime the helper runs.
fn sandbox_digest(sandbox: &Path) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    for file in ["shim", "launch", "runtime.elf", "compile"] {
        digest.update(std::fs::read(sandbox.join(file))?);
    }
    Ok(digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Stops the units and removes the runs a helper before this one left.
fn stop_left_behind(runs: &Path) {
    if let Ok(listed) = Command::new("systemctl")
        .args(["list-units", "--plain", "--no-legend", "--type=scope"])
        .arg(format!("{UNIT_PREFIX}*"))
        .output()
    {
        for unit in String::from_utf8_lossy(&listed.stdout)
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .filter(|unit| unit.starts_with(UNIT_PREFIX))
        {
            let _ = Command::new("systemctl").args(["stop", unit]).status();
        }
    }
    if let Ok(entries) = std::fs::read_dir(runs) {
        for entry in entries.flatten() {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn main() {
    if let Err(error) = helper() {
        eprintln!("runtara-runner-kvm-helper: {error}");
        std::process::exit(2);
    }
}

fn helper() -> Result<(), String> {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return Err("it runs as root: it starts each run's shim as root".into());
    }
    let runner = uid_of(
        &var("RUNTARA_RUNNER_KVM_HELPER_RUNNER")
            .ok_or("RUNTARA_RUNNER_KVM_HELPER_RUNNER (the runner's user) is required")?,
    )?;
    if runner == 0 {
        return Err("the runner is not root".into());
    }
    let sandbox: PathBuf = var("RUNTARA_RUNNER_KVM_HELPER_SANDBOX")
        .ok_or("RUNTARA_RUNNER_KVM_HELPER_SANDBOX is required")?
        .into();
    // Root starts these, and the runner runs `compile`: nobody else may
    // change them, or the directory that holds them.
    for file in ["", "shim", "launch", "runtime.elf", "compile"] {
        let metadata = std::fs::metadata(sandbox.join(file))
            .map_err(|error| format!("the sandbox's {file}: {error}"))?;
        use std::os::unix::fs::MetadataExt;
        if metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
            return Err(format!(
                "the sandbox's {} must be root's and not writable by others",
                if file.is_empty() { "directory" } else { file }
            ));
        }
    }
    let uids = parse_uids(
        &var("RUNTARA_RUNNER_KVM_HELPER_UIDS").unwrap_or_else(|| "61000-61999".to_owned()),
    )?;
    if (uids.0..=uids.1).contains(&runner) {
        return Err("the runner's uid is in the runs' range".into());
    }
    let state: PathBuf = var("RUNTARA_RUNNER_KVM_HELPER_STATE")
        .unwrap_or_else(|| "/var/lib/runtara-runner-kvm-helper".to_owned())
        .into();
    let runs = state.join("runs");
    std::fs::create_dir_all(&runs).map_err(|error| format!("{}: {error}", runs.display()))?;
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o711))
        .and_then(|()| std::fs::set_permissions(&runs, std::fs::Permissions::from_mode(0o711)))
        .map_err(|error| error.to_string())?;
    stop_left_behind(&runs);

    let socket: PathBuf = var("RUNTARA_RUNNER_KVM_HELPER_SOCKET")
        .unwrap_or_else(|| "/run/runtara-runner-kvm/helper.sock".to_owned())
        .into();
    if let Some(parent) = socket.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let _ = std::fs::remove_file(&socket);
    let listener =
        UnixListener::bind(&socket).map_err(|error| format!("{}: {error}", socket.display()))?;
    // Only the runner connects: the socket is its, the uid checked as well.
    std::os::unix::fs::chown(&socket, Some(runner), None).map_err(|error| error.to_string())?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600))
        .map_err(|error| error.to_string())?;
    eprintln!(
        "runtara-runner-kvm-helper: serving uid {runner} on {}, runs as uids {}-{}",
        socket.display(),
        uids.0,
        uids.1
    );
    let helper = Arc::new(Helper {
        runner,
        sandbox,
        runs,
        uids,
        taken: Mutex::default(),
    });
    for stream in listener.incoming().flatten() {
        let helper = helper.clone();
        std::thread::spawn(move || serve(&helper, stream));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Value {
        json!({
            "op": "start",
            "run": "0".repeat(32),
            "execution": "e-1",
            "generation": 1,
            "channel": {"endpoint": format!("https://127.0.0.1:4000/r/{}", "0".repeat(32)),
                        "credential": "c",
                        "trust": {"ca_pem": "pem"}},
            "guest": {"mode": "command", "uid": 0},
        })
    }

    #[test]
    fn the_helper_writes_the_spec_and_picks_what_root_acts_on() {
        let mut asked = request();
        // Whatever the runner says of these, the helper's own are used.
        asked["uid"] = json!(0);
        asked["runtime"] = json!({"dir": "/tmp/evil"});
        asked["artifact"] = json!({"component": "/etc/shadow"});
        let spec = spec_for(
            &asked,
            Path::new("/runs/x/component.cwasm"),
            Path::new("/sandbox"),
            61000,
        )
        .unwrap();
        assert_eq!(spec["uid"], 61000);
        assert_eq!(spec["gid"], 61000);
        assert_eq!(spec["runtime"]["dir"], "/sandbox");
        assert_eq!(spec["artifact"]["component"], "/runs/x/component.cwasm");
        assert!(spec.get("launcher").is_none() && spec.get("share_core").is_none());
    }

    #[test]
    fn a_guest_gets_no_network_and_the_channel_stays_on_loopback() {
        let mut networked = request();
        networked["guest"]["tcp_allow"] = json!(["1.2.3.4:443"]);
        assert!(spec_for(&networked, Path::new("/c"), Path::new("/s"), 61000).is_err());
        let mut elsewhere = request();
        elsewhere["channel"]["endpoint"] = json!("https://10.0.0.1:4000/r/x");
        assert!(spec_for(&elsewhere, Path::new("/c"), Path::new("/s"), 61000).is_err());
        for sneaky in [
            "https://127.0.0.1.evil.example:4000/",
            "https://127.0.0.1:4000@evil.example/r/00000000000000000000000000000000",
            "https://127.0.0.1:4000/r/00000000000000000000000000000000@evil.example",
            "https://127.0.0.1:4000/r/00000000000000000000000000000000/../x",
            "https://127.0.0.1:0/r/00000000000000000000000000000000",
            "https://127.0.0.1:/r/00000000000000000000000000000000",
            "https://127.0.0.1:4000/x/r/00000000000000000000000000000000",
        ] {
            let mut asked = request();
            asked["channel"]["endpoint"] = json!(sneaky);
            assert!(
                spec_for(&asked, Path::new("/c"), Path::new("/s"), 61000).is_err(),
                "{sneaky}"
            );
        }
    }

    #[test]
    fn uids_come_from_the_range_one_run_each() {
        assert!(parse_uids("0-10").is_err());
        assert!(parse_uids("61000").is_err());
        let helper = Helper {
            runner: 1000,
            sandbox: "/s".into(),
            runs: "/r".into(),
            uids: parse_uids("61000-61001").unwrap(),
            taken: Mutex::default(),
        };
        assert_eq!(helper.take_uid(), Some(61000));
        assert_eq!(helper.take_uid(), Some(61001));
        assert_eq!(helper.take_uid(), None);
        helper.give_back(61000);
        assert_eq!(helper.take_uid(), Some(61000));
        assert!(valid_run(&"a".repeat(32)) && !valid_run("../x"));
    }
}

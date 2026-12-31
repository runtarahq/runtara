//! The shim: one per run. Reads the run's spec on standard input
//! ([`spec`]), starts and owns the VMM (`launch`), and relays the guest's
//! calls to the run channel over HTTPS with the run's credential
//! ([`relay`]). It sends the guest's standard output and error up the channel
//! ([`output`]). Nothing is written to disk.
//!
//! ```text
//! shim < spec.json          the run, in the cgroup it was started in
//!   └─ launch               the VMM, in <cgroup>/vm, confined
//! ```
//!
//! Started as root (by the runner's helper), it makes the VM's cgroup,
//! starts the VMM as the run's uid, and drops to that uid itself; started as
//! the runner's own user (rootless), it does the same as that user.
//!
//! It logs to standard error, a JSON object a line. It reports how the run
//! ended as one line, `run ended`, with the end's fields, which its runner
//! reads. It never logs the spec or the credential.
//!
//! Derived from Fenders' `fenders-shim` (Apache-2.0; see NOTICE).

mod confine;
mod destinations;
mod output;
mod path;
mod relay;
mod spec;
mod upstream;

use hyper::{
    Method,
    body::Bytes,
    header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue},
};
use serde_json::json;
use spec::Spec;
use std::{
    fs,
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{fs::MetadataExt, net::UnixStream, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

type Result<T> = std::result::Result<T, String>;

fn os(what: &str) -> impl FnOnce(std::io::Error) -> String + '_ {
    move |e| format!("{what}: {e}")
}

fn check(rc: libc::c_int, what: &str) -> Result<()> {
    if rc < 0 {
        Err(format!("{what}: {}", std::io::Error::last_os_error()))
    } else {
        Ok(())
    }
}

fn main() {
    unsafe {
        libc::umask(0o077);
    }
    tracing_subscriber::fmt()
        .json()
        .flatten_event(true)
        .with_current_span(false)
        .with_span_list(false)
        .with_writer(std::io::stderr)
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.as_slice() {
        [] => run(),
        [vmm] if vmm == "vmm" => match become_vmm() {
            Ok(()) => unreachable!(),
            Err(error) => {
                // Standard error here is the guest's: the failure goes where
                // the launcher's own messages go.
                match env_number::<RawFd>("RUNTARA_KVM_DIAGNOSTICS_FD") {
                    Ok(fd) => {
                        let mut pipe =
                            std::mem::ManuallyDrop::new(unsafe { fs::File::from_raw_fd(fd) });
                        let _ = pipe.write_all(format!("vmm failed: {error}\n").as_bytes());
                    }
                    Err(_) => tracing::error!(%error, "vmm failed"),
                }
                3
            }
        },
        _ => {
            eprintln!("usage: shim < spec.json");
            2
        }
    };
    std::process::exit(code);
}

/// The run channel's address: an IPv4 address and a port, as the runner's
/// endpoint on loopback is.
fn channel_address(endpoint: &url::Url) -> Result<std::net::SocketAddrV4> {
    let Some(url::Host::Ipv4(ip)) = endpoint.host() else {
        return Err("spec: the run channel is not an IPv4 address".into());
    };
    let port = endpoint
        .port_or_known_default()
        .ok_or("spec: the run channel has no port")?;
    Ok(std::net::SocketAddrV4::new(ip, port))
}

/// The shim's own memory bound: its calls in flight
/// ([`relay::CONCURRENCY`] bodies of at most 4 MiB), its output queue, and
/// its runtime, with room to spare.
const SHIM_MEMORY_BYTES: u64 = 256 * 1024 * 1024;

/// The run's cgroup: the one the shim was started in.
fn own_cgroup() -> Result<PathBuf> {
    let text = fs::read_to_string("/proc/self/cgroup").map_err(os("reading /proc/self/cgroup"))?;
    let path = text
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .ok_or("cgroup v2 required")?;
    if path == "/" {
        return Err("the shim must be started in its run's own cgroup, not the root".into());
    }
    Ok(Path::new("/sys/fs/cgroup").join(path.trim_start_matches('/')))
}

/// Makes `<cgroup>/shim` (holding the shim) and `<cgroup>/vm` (for the VMM,
/// with the run's limits). The run's cgroup must hold nothing else.
fn cgroup_leaves(cgroup: &Path, guest: &spec::Guest) -> Result<(PathBuf, PathBuf)> {
    let (shim, vm) = (cgroup.join("shim"), cgroup.join("vm"));
    fs::create_dir(&shim).map_err(os("creating the shim cgroup (one shim per run)"))?;
    fs::write(shim.join("cgroup.procs"), std::process::id().to_string())
        .map_err(os("joining the shim cgroup"))?;
    let available = fs::read_to_string(cgroup.join("cgroup.controllers")).unwrap_or_default();
    let wanted: Vec<String> = ["cpu", "memory", "pids"]
        .iter()
        .filter(|c| available.split_whitespace().any(|a| a == **c))
        .map(|c| format!("+{c}"))
        .collect();
    if wanted.len() != 3 {
        return Err(format!(
            "the run's cgroup has controllers `{}`: cpu, memory and pids are all required",
            available.trim()
        ));
    }
    fs::write(cgroup.join("cgroup.subtree_control"), wanted.join(" ")).map_err(os(
        "enabling controllers (is the shim alone in its run's cgroup?)",
    ))?;
    // The shim holds what its guest sends it (calls being relayed, output
    // being delivered) outside the VM's memory: its own leaf has a bound
    // too, well over what those take at most.
    for (name, value) in [
        ("memory.max", SHIM_MEMORY_BYTES.to_string()),
        ("memory.swap.max", "0".to_owned()),
        ("pids.max", "64".to_owned()),
    ] {
        fs::write(shim.join(name), value)
            .map_err(|error| format!("limiting the shim cgroup ({name}): {error}"))?;
    }
    fs::create_dir(&vm).map_err(os("creating the vm cgroup"))?;
    for (name, value) in [
        ("cpu.max", format!("{} 100000", guest.cpu_percent * 1000)),
        (
            "memory.max",
            (guest.host_memory_mib * 1024 * 1024).to_string(),
        ),
        ("memory.swap.max", "0".to_owned()),
        ("memory.oom.group", "1".to_owned()),
        ("pids.max", "16".to_owned()),
    ] {
        // A limit that cannot be set is not skipped: a VM would otherwise
        // start with none, and nothing would say so.
        fs::write(vm.join(name), value).map_err(|error| {
            format!("limiting the vm cgroup ({name}): {error}; its cpu, memory and pids controllers must be enabled")
        })?;
    }
    Ok((shim, vm))
}

fn inheritable(fd: RawFd) -> Result<()> {
    check(unsafe { libc::fcntl(fd, libc::F_SETFD, 0) }, "fcntl")
}

/// The guest environment in a sealed memfd: never a file.
fn environment(bytes: &[u8]) -> Result<OwnedFd> {
    let fd = unsafe {
        libc::memfd_create(
            c"guest-env".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        )
    };
    check(fd, "memfd_create")?;
    let mut file = unsafe { fs::File::from_raw_fd(fd) };
    file.write_all(bytes)
        .map_err(os("writing the guest environment"))?;
    check(
        unsafe {
            libc::fcntl(
                fd,
                libc::F_ADD_SEALS,
                libc::F_SEAL_SEAL | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE,
            )
        },
        "sealing the guest environment",
    )?;
    Ok(file.into())
}

/// Drops to `uid`/`gid` with only `groups`, for good.
fn drop_to(uid: u32, gid: u32, groups: &[libc::gid_t]) -> Result<()> {
    unsafe {
        check(libc::setgroups(groups.len(), groups.as_ptr()), "setgroups")?;
        check(libc::setresgid(gid, gid, gid), "setresgid")?;
        check(libc::setresuid(uid, uid, uid), "setresuid")?;
        if libc::setuid(0) == 0 {
            return Err("privileges were not dropped".into());
        }
    }
    Ok(())
}

/// No core dumps and no ptrace or /proc/<pid>/mem access by the same uid.
fn undumpable() -> Result<()> {
    let none = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    check(
        unsafe { libc::setrlimit(libc::RLIMIT_CORE, &none) },
        "RLIMIT_CORE",
    )?;
    check(
        unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) },
        "PR_SET_DUMPABLE",
    )
}

fn env_number<T: std::str::FromStr>(name: &str) -> Result<T> {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("{name} missing"))
}

/// The descriptors `launch` is started with, each named by the variable
/// that tells it of one.
const VMM_DESCRIPTORS: [&str; 5] = [
    "RUNTARA_KVM_SHIM_RUNTIME_FD",
    "RUNTARA_KVM_SHIM_COMPONENT_FD",
    "RUNTARA_KVM_SHIM_ENV_FD",
    "RUNTARA_KVM_HOST_ORIGIN_FD",
    "RUNTARA_KVM_DIAGNOSTICS_FD",
];

/// The internal `vmm` step, in a fresh single-threaded process: join the vm
/// cgroup, drop to the run's uid, confine, and become `launch`.
fn become_vmm() -> Result<()> {
    let parent: libc::pid_t = env_number("RUNTARA_KVM_SHIM_PARENT")?;
    let vm = PathBuf::from(
        std::env::var("RUNTARA_KVM_SHIM_VM_CGROUP").map_err(|_| "vm cgroup missing")?,
    );
    fs::write(vm.join("cgroup.procs"), std::process::id().to_string())
        .map_err(os("joining the vm cgroup"))?;
    let files = libc::rlimit {
        rlim_cur: 128,
        rlim_max: 128,
    };
    check(
        unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &files) },
        "RLIMIT_NOFILE",
    )?;
    if let (Ok(uid), Ok(gid)) = (
        env_number::<u32>("RUNTARA_KVM_SHIM_UID"),
        env_number::<u32>("RUNTARA_KVM_SHIM_GID"),
    ) {
        let kvm: Vec<libc::gid_t> = std::env::var("RUNTARA_KVM_SHIM_KVM_GID")
            .ok()
            .and_then(|g| g.parse().ok())
            .into_iter()
            .collect();
        drop_to(uid, gid, &kvm)?;
    }
    // The VM shares no core with another run's at the same moment.
    confine::core_alone().map_err(os("a core-scheduling cookie"))?;
    undumpable()?;
    // Set after the uid change, which clears it: the VMM dies with its shim.
    check(
        unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) },
        "PR_SET_PDEATHSIG",
    )?;
    if unsafe { libc::getppid() } != parent {
        return Err("the shim exited".into());
    }
    let launch =
        PathBuf::from(std::env::var("RUNTARA_KVM_SHIM_LAUNCH").map_err(|_| "launch missing")?);
    let args: Vec<String> = VMM_DESCRIPTORS[..3]
        .iter()
        .map(|name| env_number::<RawFd>(name).map(|fd| format!("fd:{fd}")))
        .collect::<Result<_>>()?;
    // The launcher starts with the descriptors it is told of and no other.
    // Each of the shim's is opened to close on exec, which is what kept the
    // rest out; this is the same thing, said once more where it matters.
    let mut kept: Vec<RawFd> = vec![0, 1, 2];
    for name in VMM_DESCRIPTORS {
        kept.extend(env_number::<RawFd>(name).ok());
    }
    close_others(&kept)?;
    confine::vmm(&launch).map_err(|why| format!("confinement: {why}"))?;
    let mut command = Command::new(&launch);
    command.args(&args);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("RUNTARA_KVM_SHIM_") {
            command.env_remove(name);
        }
    }
    Err(format!("exec launch: {}", command.exec()))
}

/// Sets close-on-exec on every open descriptor not in `kept`: the next
/// program starts without it. Not closed here, since what the standard
/// library holds to start that program is among them.
fn close_others(kept: &[RawFd]) -> Result<()> {
    let open: Vec<RawFd> = fs::read_dir("/proc/self/fd")
        .map_err(os("listing descriptors"))?
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    for fd in open {
        if !kept.contains(&fd) {
            // One that is gone already (the listing's own) is nothing to keep out.
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        }
    }
    Ok(())
}

/// The group a VMM is given for `/dev/kvm`: its owning group, never root's.
/// Where /dev/kvm is root's own, a VMM is given no group for it, and opens
/// it only if everyone may.
fn kvm_gid() -> Option<u32> {
    fs::metadata("/dev/kvm")
        .ok()
        .map(|m| m.gid())
        .filter(|gid| *gid != 0)
}

/// What an endpoint's status for a batch of output means for the batch.
/// Asked to wait (408) or to slow down (429) is not a refusal; any other
/// client error, or 501, is one for good; no answer or a server's failure
/// is tried again.
fn output_answer(status: Option<u16>) -> output::Sent {
    match status {
        Some(200..=299) => output::Sent::Accepted,
        Some(408 | 429) => output::Sent::Retry,
        Some(code @ (400..=499 | 501)) => output::Sent::Refused(code),
        _ => output::Sent::Retry,
    }
}

/// Kills the VMM through `vmm`, the descriptor that names that process and
/// no other. Without one (a kernel that has none), by number, and only
/// while it has not been reaped: its number may be another process's after.
fn kill_vmm(vmm: Option<&OwnedFd>, pid: libc::pid_t, reaped: bool) {
    match vmm {
        Some(vmm) => unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                vmm.as_raw_fd(),
                libc::SIGKILL,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            );
        },
        None if !reaped => unsafe {
            libc::kill(pid, libc::SIGKILL);
        },
        None => {}
    }
}

/// How the run ended, as the shim reports it.
struct End {
    state: &'static str,
    code: &'static str,
    reason: String,
    category: &'static str,
    exit_code: Option<i32>,
    signal: Option<i32>,
}

impl End {
    fn failed(code: &'static str, reason: String) -> Self {
        Self {
            state: "failed",
            code,
            reason,
            category: "permanent",
            exit_code: None,
            signal: None,
        }
    }
}

/// Drops the shim to the run's uid (when started as root) and makes it
/// non-dumpable: it holds the credential. Fails closed if started as root
/// without a non-root uid and gid.
fn unprivileged(spec: &Spec) -> Result<()> {
    if unsafe { libc::geteuid() } == 0 {
        let (uid, gid) = spec
            .ids
            .ok_or("spec: uid and gid are required when started as root")?;
        drop_to(uid, gid, &[])?;
    }
    undumpable()
}

fn run() -> i32 {
    let mut bytes = Vec::new();
    if let Err(error) = std::io::stdin()
        .take(spec::MAX_SPEC_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
    {
        tracing::error!(%error, "reading the spec failed");
        return 2;
    }
    if bytes.len() > spec::MAX_SPEC_BYTES {
        tracing::error!("spec over {} bytes", spec::MAX_SPEC_BYTES);
        return 2;
    }
    let spec = Spec::parse(&bytes);
    // The spec carries the credential; keep only the parsed form.
    bytes.fill(0);
    drop(bytes);
    let spec = match spec {
        Ok(spec) => spec,
        Err(error) => {
            tracing::error!("{error}");
            return 2;
        }
    };
    match start(&spec) {
        Ok(started) => finish(&spec, Ok(started)),
        Err(error) => {
            tracing::error!(execution = spec.run.execution, "{error}");
            // A launch that never started still ends its run, with the
            // reason, posted unprivileged like any other.
            if let Err(error) = unprivileged(&spec) {
                tracing::error!("{error}");
                return 1;
            }
            finish(&spec, Err(error))
        }
    }
}

/// A started VMM: the process, the shim's end of the guest's host-origin
/// stream, the VM's cgroup, and the shim's ends of the guest's output and
/// the launcher's messages.
struct Started {
    child: std::process::Child,
    host_origin: UnixStream,
    vm: PathBuf,
    output: output::Pipes,
}

/// The root phase: cgroup leaves, descriptors, the VMM started, then the
/// shim itself dropped to the run's uid.
fn start(spec: &Spec) -> Result<Started> {
    let root = unsafe { libc::geteuid() } == 0;
    if root && spec.ids.is_none() {
        return Err("spec: uid and gid are required when started as root".into());
    }
    let runtime_dir = match &spec.runtime_dir {
        Some(dir) => dir.clone(),
        None => std::env::current_exe()
            .map_err(os("locating the shim"))?
            .parent()
            .ok_or("locating the shim")?
            .to_owned(),
    };
    let launch = runtime_dir.join("launch");
    let runtime =
        fs::File::open(runtime_dir.join("runtime.elf")).map_err(os("opening runtime.elf"))?;
    let component = fs::File::open(&spec.component).map_err(os("opening the component"))?;
    let env = environment(&spec.guest.environment)?;
    let (guest_end, shim_end) = UnixStream::pair().map_err(os("socketpair"))?;
    let (shim_cgroup, vm) = cgroup_leaves(&own_cgroup()?, &spec.guest)?;
    // The guest's output and the launcher's own messages each go to a pipe
    // of their own: what the launcher says when it ends a guest (an exit it
    // did not expect, a pointer outside the guest) is in the shim's log.
    let (pipes, vm_ends) = output::pipes()?;
    let mut command = Command::new("/proc/self/exe");
    command
        .arg("vmm")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("RUNTARA_KVM_SHIM_PARENT", std::process::id().to_string())
        .env("RUNTARA_KVM_SHIM_VM_CGROUP", &vm)
        .env("RUNTARA_KVM_SHIM_LAUNCH", &launch)
        .env(
            "RUNTARA_KVM_SHIM_RUNTIME_FD",
            runtime.as_raw_fd().to_string(),
        )
        .env(
            "RUNTARA_KVM_SHIM_COMPONENT_FD",
            component.as_raw_fd().to_string(),
        )
        .env("RUNTARA_KVM_SHIM_ENV_FD", env.as_raw_fd().to_string())
        .env(
            "RUNTARA_KVM_HOST_ORIGIN_FD",
            guest_end.as_raw_fd().to_string(),
        )
        .env(
            "RUNTARA_KVM_DIAGNOSTICS_FD",
            vm_ends.diagnostics.as_raw_fd().to_string(),
        )
        .env(
            "RUNTARA_KVM_GUEST_MEMORY_MIB",
            spec.guest.guest_memory_mib.to_string(),
        )
        // The shim keeps the lifetime; the VMM keeps no alarm of its own.
        .env("RUNTARA_KVM_LIFETIME_SECONDS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::from(vm_ends.stdout))
        .stderr(Stdio::from(vm_ends.stderr));
    if let (true, Some((uid, gid))) = (root, spec.ids) {
        command
            .env("RUNTARA_KVM_SHIM_UID", uid.to_string())
            .env("RUNTARA_KVM_SHIM_GID", gid.to_string());
        if let Some(kvm) = kvm_gid() {
            command.env("RUNTARA_KVM_SHIM_KVM_GID", kvm.to_string());
        }
    }
    for fd in [
        runtime.as_raw_fd(),
        component.as_raw_fd(),
        env.as_raw_fd(),
        guest_end.as_raw_fd(),
        vm_ends.diagnostics.as_raw_fd(),
    ] {
        inheritable(fd)?;
    }
    // The kernel holds the VM's cgroup to no destination at all. Loading
    // that takes root; a shim without it has its VMM's confinement alone.
    if root {
        destinations::none(&vm).map_err(os("refusing the VM every destination"))?;
        // And the shim reaches its run channel, and nowhere else.
        let channel = channel_address(&spec.channel.endpoint)?;
        destinations::only(&shim_cgroup, channel)
            .map_err(os("holding the shim to its run channel"))?;
    }
    let mut child = command.spawn().map_err(os("starting the VMM"))?;
    // Only the VMM keeps these, so the pipes and the stream end with it.
    drop((runtime, component, env, guest_end, vm_ends.diagnostics));
    if let Err(error) = unprivileged(spec) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    Ok(Started {
        child,
        host_origin: shim_end,
        vm,
        output: pipes,
    })
}

/// The unprivileged phase: relay the guest's calls until the VMM exits, then
/// end the run with a failed outcome if the guest did not post one.
fn finish(spec: &Spec, started: std::result::Result<Started, String>) -> i32 {
    // From here the shim relays for the guest and reports for the run: it
    // is confined to that before it starts a thread or reads anything the
    // guest sent. It reaches its run channel's port, and nothing else.
    let port = spec.channel.endpoint.port_or_known_default().unwrap_or(443);
    // It reads the VM's cgroup (how the run ended), and no other file.
    let readable: Vec<PathBuf> = started.iter().map(|started| started.vm.clone()).collect();
    if let Err(error) = confine::shim(&[port], &readable) {
        tracing::error!("confining the shim: {error}");
        if let Ok(mut started) = started {
            let _ = started.child.kill();
            let _ = started.child.wait();
        }
        return 1;
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(%error, "starting the runtime failed");
            return 1;
        }
    };
    runtime.block_on(async move {
        let relay = match upstream::Upstream::new(&spec.channel) {
            Ok(upstream) => Arc::new(relay::Relay {
                upstream,
                guest: spec.guest.host_origin.is_some(),
                trace_id: spec
                    .run
                    .trace_id
                    .as_deref()
                    .and_then(|t| HeaderValue::from_str(t).ok()),
                outcome_posted: Default::default(),
            }),
            Err(error) => {
                tracing::error!("{error}");
                if let Ok(mut started) = started {
                    let _ = started.child.kill();
                    let _ = started.child.wait();
                }
                return 1;
            }
        };
        let end = match started {
            Ok(started) => {
                let captured = capture_output(&relay, started.output);
                let end = supervise(
                    spec,
                    started.child,
                    started.host_origin,
                    &started.vm,
                    relay.clone(),
                )
                .await;
                close_output(captured).await;
                end
            }
            Err(error) => End::failed(
                "LAUNCH_FAILED",
                format!("the run could not be started: {error}"),
            ),
        };
        let guest_outcome = relay.outcome_posted.load(Ordering::SeqCst);
        let outcome = if guest_outcome {
            "guest"
        } else if post_failed(spec, &relay, &end).await {
            "host"
        } else {
            "none"
        };
        // A run whose guest posted its outcome ended as the guest said; the
        // VMM's exit is only reported.
        let (state, reason) = if guest_outcome && end.code == "NO_OUTCOME" {
            ("exited", None)
        } else {
            (end.state, Some(end.reason.as_str()))
        };
        tracing::info!(
            execution = spec.run.execution,
            generation = spec.run.generation,
            state,
            reason,
            code = (!guest_outcome).then_some(end.code),
            exit_code = end.exit_code,
            signal = end.signal,
            outcome,
            "run ended"
        );
        if guest_outcome { 0 } else { 1 }
    })
}

async fn supervise(
    spec: &Spec,
    child: std::process::Child,
    host_origin: UnixStream,
    vm: &Path,
    relay: Arc<relay::Relay>,
) -> End {
    use std::os::unix::process::ExitStatusExt;
    if host_origin.set_nonblocking(true).is_ok()
        && let Ok(stream) = tokio::net::UnixStream::from_std(host_origin)
    {
        tokio::spawn(relay::serve(stream, relay.clone()));
    }
    let pid = child.id() as libc::pid_t;
    // Open the pidfd before starting the reaper thread so the VMM's pid cannot
    // be reaped and recycled before pidfd_open binds to this process.
    let vmm = unsafe {
        let fd = libc::syscall(libc::SYS_pidfd_open, pid, 0);
        (fd >= 0).then(|| OwnedFd::from_raw_fd(fd as RawFd))
    };
    // The VMM's exit, collected on a blocking thread: waitid needs no SIGCHLD
    // handling and the std child is not tokio's.
    let reaped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reaping = reaped.clone();
    let mut waited = tokio::task::spawn_blocking(move || {
        let mut child = child;
        let status = child.wait();
        reaping.store(true, Ordering::SeqCst);
        status
    });
    let lifetime = Duration::from_secs(spec.guest.lifetime_seconds);
    let mut terminate =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    let mut interrupt =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();
    let kill = || kill_vmm(vmm.as_ref(), pid, reaped.load(Ordering::SeqCst));
    let stopped = || {
        Some((
            "STOPPED",
            "permanent",
            "the run was stopped by its launcher".to_owned(),
        ))
    };
    let mut stopped_for = None;
    let status = tokio::select! {
        status = &mut waited => status,
        _ = tokio::time::sleep(lifetime) => {
            kill();
            stopped_for = Some(("LIFETIME_EXCEEDED", "timeout", format!("the run reached its lifetime limit of {}s", lifetime.as_secs())));
            (&mut waited).await
        }
        _ = async { match terminate.as_mut() { Some(s) => { s.recv().await; } None => std::future::pending().await } } => {
            kill();
            stopped_for = stopped();
            (&mut waited).await
        }
        _ = async { match interrupt.as_mut() { Some(s) => { s.recv().await; } None => std::future::pending().await } } => {
            kill();
            stopped_for = stopped();
            (&mut waited).await
        }
    };
    // The run is over; what is left is to report it. A request to stop meant
    // the run until now: from here it means the shim, which ends at once.
    tokio::spawn(async move {
        let asked = |signal: Option<tokio::signal::unix::Signal>| async move {
            match signal {
                Some(mut signal) => {
                    signal.recv().await;
                }
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            _ = asked(terminate) => {}
            _ = asked(interrupt) => {}
        }
        tracing::warn!("stopped while reporting the run's end: not reported further");
        std::process::exit(1);
    });
    let status = status.ok().and_then(|s| s.ok());
    let exit_code = status.and_then(|s| s.code());
    let signal = status.and_then(|s| s.signal());
    let oom = fs::read_to_string(vm.join("memory.events"))
        .ok()
        .and_then(|events| {
            events.lines().find_map(|l| {
                l.strip_prefix("oom_kill ")
                    .and_then(|n| n.trim().parse::<u64>().ok())
            })
        })
        .is_some_and(|n| n > 0);
    let (state, code, category, reason) = if let Some((code, category, reason)) = stopped_for {
        (
            if code == "STOPPED" {
                "stopped"
            } else {
                "failed"
            },
            code,
            category,
            reason,
        )
    } else if oom {
        (
            "failed",
            "OUT_OF_MEMORY",
            "permanent",
            "the run ran out of memory".to_owned(),
        )
    } else if let Some(signal) = signal {
        (
            "failed",
            "GUEST_KILLED",
            "permanent",
            format!("the VMM was killed by signal {signal}"),
        )
    } else if exit_code == Some(0) {
        (
            "exited",
            "NO_OUTCOME",
            "permanent",
            "the guest exited without posting an outcome".to_owned(),
        )
    } else if exit_code == Some(3) {
        // Not a guest that failed: one that stepped outside what the
        // launcher gives a guest, and was ended for it.
        (
            "failed",
            "GUEST_VIOLATION",
            "permanent",
            "the guest broke the launcher's interface and was ended (exit 3)".to_owned(),
        )
    } else if exit_code == Some(2) {
        (
            "failed",
            "LAUNCH_FAILED",
            "permanent",
            "the VMM refused the run's configuration (exit 2)".to_owned(),
        )
    } else {
        (
            "failed",
            "GUEST_FAILED",
            "permanent",
            format!(
                "the guest trapped or failed before posting an outcome (exit {})",
                exit_code.map_or("unknown".into(), |c| c.to_string())
            ),
        )
    };
    End {
        state,
        code,
        reason,
        category,
        exit_code,
        signal,
    }
}

/// The tasks delivering the guest's output to the run channel and logging
/// the launcher's own messages.
fn capture_output(
    relay: &Arc<relay::Relay>,
    pipes: output::Pipes,
) -> (
    tokio::task::JoinHandle<output::Summary>,
    tokio::task::JoinHandle<()>,
) {
    let relay = relay.clone();
    let send = move |body: Bytes| {
        let relay = relay.clone();
        async move {
            let mut headers = HeaderMap::new();
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            output_answer(
                relay
                    .send(&Method::POST, output::PATH, headers, body)
                    .await
                    .ok()
                    .map(|(code, _, _)| code.as_u16()),
            )
        }
    };
    (
        tokio::spawn(output::capture(pipes.stdout, pipes.stderr, send)),
        tokio::spawn(output::diagnostics(pipes.diagnostics)),
    )
}

/// At the VM's exit: waits, within [`output::CLOSE_WAIT`], for the rest of
/// its output to be delivered, and logs what was not.
async fn close_output(
    (mut capture, diagnostics): (
        tokio::task::JoinHandle<output::Summary>,
        tokio::task::JoinHandle<()>,
    ),
) {
    match tokio::time::timeout(output::CLOSE_WAIT, &mut capture).await {
        Ok(Ok(summary)) => {
            if let Some(status) = summary.refused {
                tracing::warn!(status, "the endpoint refused the run's output");
            } else if summary.dropped > 0 {
                tracing::warn!(
                    dropped = summary.dropped,
                    delivered = summary.delivered,
                    "output was dropped unsent to stay within the memory bound"
                );
            }
        }
        _ => {
            capture.abort();
            tracing::warn!("the run's last output could not be delivered in time");
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(1), diagnostics).await;
}

/// Posts the run's failed outcome from the host side, with the run's
/// credential, retrying while the endpoint is unreachable or failing.
async fn post_failed(spec: &Spec, relay: &relay::Relay, end: &End) -> bool {
    let body = json!({
        "code": end.code,
        "message": end.reason,
        "category": end.category,
        "severity": "error",
        "retryable": false,
        "attributes": {
            "source": "runtara-runner-kvm-shim",
            "exitCode": end.exit_code,
            "signal": end.signal,
        },
    });
    let mut headers = HeaderMap::new();
    headers.insert(
        HeaderName::from_static("runtara-outcome"),
        HeaderValue::from_static("failed"),
    );
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    // The shim's own: a guest's request never carries this header.
    headers.insert(
        HeaderName::from_static(relay::SHIM_HEADER),
        HeaderValue::from_static("outcome"),
    );
    if let Ok(key) = HeaderValue::from_str(&format!(
        "runtara-kvm-shim-outcome-{}-{}",
        spec.run.execution, spec.run.generation
    )) {
        headers.insert(HeaderName::from_static("idempotency-key"), key);
    }
    let body = Bytes::from(body.to_string());
    for attempt in 0..4u32 {
        match relay
            .send(
                &Method::POST,
                relay::OUTCOME_PATH,
                headers.clone(),
                body.clone(),
            )
            .await
        {
            Ok((code, _, _)) if code.is_success() => return true,
            // The endpoint refused it for good (an outcome was already
            // posted, or the launch was fenced): nothing to retry.
            Ok((code, _, _)) if code.is_client_error() => {
                tracing::warn!(
                    code = code.as_u16(),
                    "the endpoint refused the run's failed outcome"
                );
                return false;
            }
            _ => tokio::time::sleep(Duration::from_secs(1 << attempt)).await,
        }
    }
    tracing::warn!("could not post the run's failed outcome");
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_endpoint_refusing_output_is_told_from_one_asking_to_wait() {
        assert!(matches!(output_answer(Some(200)), output::Sent::Accepted));
        assert!(matches!(output_answer(Some(429)), output::Sent::Retry));
        assert!(matches!(output_answer(Some(408)), output::Sent::Retry));
        assert!(matches!(
            output_answer(Some(404)),
            output::Sent::Refused(404)
        ));
        assert!(matches!(
            output_answer(Some(501)),
            output::Sent::Refused(501)
        ));
        assert!(matches!(output_answer(Some(503)), output::Sent::Retry));
        assert!(matches!(output_answer(None), output::Sent::Retry));
    }
}

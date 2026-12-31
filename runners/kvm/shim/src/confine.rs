//! What the shim confines itself and its VMM to: no new privileges and no
//! capabilities, Landlock, and seccomp. The VMM's is applied in the fresh
//! single-threaded process that becomes `launch` ([`vmm`]); the shim's own
//! once it has started its VMM and dropped to the run's uid ([`shim`]).
//!
//! Derived from Fenders' `fenders-node` (Apache-2.0; see NOTICE).
use libloading::Library;
use std::{
    ffi::{CString, c_void},
    io::{Read, Seek, SeekFrom},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};
type Result<T> = std::result::Result<T, String>;

fn internal() -> String {
    "a confinement call failed".to_owned()
}
#[repr(C)]
struct Ruleset {
    fs: u64,
    net: u64,
    scoped: u64,
}
#[repr(C, packed)]
struct PathRule {
    access: u64,
    fd: i32,
}
#[repr(C)]
struct NetRule {
    access: u64,
    port: u64,
}
#[repr(C)]
struct CapHeader {
    version: u32,
    pid: i32,
}
#[repr(C)]
#[derive(Default, Copy, Clone)]
struct CapData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct Compare {
    arg: u32,
    op: i32,
    a: u64,
    b: u64,
}
fn check(value: i64) -> Result<i64> {
    if value < 0 {
        Err(format!(
            "a confinement call failed: {}",
            std::io::Error::last_os_error()
        ))
    } else {
        Ok(value)
    }
}
fn abi() -> Result<i64> {
    let abi = check(unsafe { libc::syscall(444, 0, 0, 1) })?;
    if abi < 6 {
        return Err("Landlock ABI 6 or newer is required".into());
    }
    Ok(abi)
}
fn privileges() -> Result<()> {
    unsafe {
        check(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) as i64)?;
        check(libc::prctl(
            libc::PR_CAP_AMBIENT,
            libc::PR_CAP_AMBIENT_CLEAR_ALL,
            0,
            0,
            0,
        ) as i64)?;
        let header = CapHeader {
            version: 0x20080522,
            pid: 0,
        };
        let data = [CapData::default(); 2];
        check(libc::syscall(libc::SYS_capset, &header, data.as_ptr()))?;
    }
    Ok(())
}
fn landlock_scoped(
    paths: &[(PathBuf, u64)],
    fd_rules: &[(i32, u64)],
    ports: &[u16],
    scoped: u64,
) -> Result<i64> {
    let abi = abi()?;
    let attr = Ruleset {
        fs: (1 << 16) - 1,
        net: 3,
        scoped,
    };
    let fd = check(unsafe { libc::syscall(444, &attr, std::mem::size_of::<Ruleset>(), 0) })? as i32;
    struct Fd(i32);
    impl Drop for Fd {
        fn drop(&mut self) {
            unsafe {
                libc::close(self.0);
            }
        }
    }
    let guard = Fd(fd);
    for (path, access) in paths {
        let path = CString::new(path.as_os_str().as_bytes()).map_err(|_| internal())?;
        let opened =
            check(unsafe { libc::open(path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) as i64 })?
                as i32;
        let _opened = Fd(opened);
        let rule = PathRule {
            access: *access,
            fd: opened,
        };
        check(unsafe { libc::syscall(445, guard.0, 1, &rule, 0) })?;
    }
    for &(opened, access) in fd_rules {
        let rule = PathRule { access, fd: opened };
        check(unsafe { libc::syscall(445, guard.0, 1, &rule, 0) })?;
    }
    for port in ports
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>()
    {
        if port == 0 {
            return Err("port 0".into());
        }
        let rule = NetRule {
            access: 2,
            port: port as u64,
        };
        check(unsafe { libc::syscall(445, guard.0, 2, &rule, 0) })?;
    }
    check(unsafe { libc::syscall(446, guard.0, 0) })?;
    Ok(abi)
}
/// Gives this process a core-scheduling cookie of its own, which its threads
/// and children inherit: the kernel then never runs it on one hardware
/// thread of a core while a process with another cookie (another run's VM,
/// or the node itself) runs on the core's other thread. Two guests in ring 0
/// on sibling threads share what the threads share; this is what keeps them
/// off each other's core at the same moment, at the cost of the sibling
/// standing idle when no thread of the same run wants it.
///
/// `Ok(false)` where there is nothing to do it with: a host without
/// simultaneous multithreading, or a kernel built without core scheduling.
pub fn core_alone() -> std::io::Result<bool> {
    // PR_SCHED_CORE, PR_SCHED_CORE_CREATE, this process, its whole thread group.
    if unsafe { libc::prctl(62, 1, 0, 1, 0) } == 0 {
        return Ok(true);
    }
    let error = std::io::Error::last_os_error();
    match error.raw_os_error() {
        Some(libc::ENODEV) | Some(libc::EINVAL) => Ok(false),
        _ => Err(error),
    }
}
/// Every KVM `ioctl` request the launcher makes: `linux/kvm.h` on x86-64.
const VMM_KVM_REQUESTS: &[u64] = &[
    0x0000_ae00, // KVM_GET_API_VERSION
    0x0000_ae01, // KVM_CREATE_VM
    0x0000_ae03, // KVM_CHECK_EXTENSION
    0x0000_ae04, // KVM_GET_VCPU_MMAP_SIZE
    0xc008_ae05, // KVM_GET_SUPPORTED_CPUID
    0x0000_ae41, // KVM_CREATE_VCPU
    0x4020_ae46, // KVM_SET_USER_MEMORY_REGION
    0x0000_ae47, // KVM_SET_TSS_ADDR
    0x0000_ae80, // KVM_RUN
    0x8090_ae81, // KVM_GET_REGS
    0x4090_ae82, // KVM_SET_REGS
    0x8138_ae83, // KVM_GET_SREGS
    0x4138_ae84, // KVM_SET_SREGS
    0x4008_ae89, // KVM_SET_MSRS
    0x81a0_ae8c, // KVM_GET_FPU
    0x41a0_ae8d, // KVM_SET_FPU
    0x4008_ae90, // KVM_SET_CPUID2
    0x0000_aea3, // KVM_GET_TSC_KHZ
    0x4068_aea3, // KVM_ENABLE_CAP
    0x8188_aea6, // KVM_GET_XCRS
    0x4188_aea7, // KVM_SET_XCRS
    0x4188_aec6, // KVM_X86_SET_MSR_FILTER
    0x4018_aee1, // KVM_SET_DEVICE_ATTR
    0x4018_aee2, // KVM_GET_DEVICE_ATTR
];
/// The launcher's own calls, whatever their arguments: what its source
/// makes and what a traced command run and HTTP run showed it and its C
/// library making, and no more. It is not the compiler's list: the launcher
/// opens no path by the older calls, asks nothing of users, groups or the
/// host's name, and has no use for `select`, `dup2` or `close_range`.
/// Socket calls, `fcntl`, `ioctl`, `prctl` and the rest that are allowed by
/// argument are added beside these. `execve` is here because the filter is
/// loaded before the launcher is executed; the launcher's own filter then
/// refuses it.
const VMM: &str = "read write readv writev pread64 pwrite64 close fstat newfstatat statx lseek openat access readlinkat getdents64 mmap mprotect munmap mremap madvise brk rt_sigaction rt_sigprocmask rt_sigreturn futex set_robust_list set_tid_address rseq getrandom clock_gettime clock_nanosleep nanosleep getpid gettid getrusage sched_getaffinity sched_yield dup restart_syscall exit exit_group execve fadvise64 ftruncate fsync fdatasync poll ppoll epoll_create1 epoll_ctl epoll_wait epoll_pwait eventfd2";
fn seccomp(library: &Library) -> Result<()> {
    unsafe {
        let init: libloading::Symbol<unsafe extern "C" fn(u32) -> *mut c_void> =
            library.get(b"seccomp_init").map_err(|_| internal())?;
        let resolve: libloading::Symbol<unsafe extern "C" fn(*const libc::c_char) -> i32> = library
            .get(b"seccomp_syscall_resolve_name")
            .map_err(|_| internal())?;
        let add: libloading::Symbol<
            unsafe extern "C" fn(*mut c_void, u32, i32, u32, *const Compare) -> i32,
        > = library
            .get(b"seccomp_rule_add_array")
            .map_err(|_| internal())?;
        let load: libloading::Symbol<unsafe extern "C" fn(*mut c_void) -> i32> =
            library.get(b"seccomp_load").map_err(|_| internal())?;
        let release: libloading::Symbol<unsafe extern "C" fn(*mut c_void)> =
            library.get(b"seccomp_release").map_err(|_| internal())?;
        let context = init(0x00050000 | libc::EPERM as u32);
        if context.is_null() {
            return Err(internal());
        }
        let allow = 0x7fff0000;
        let rule = |name: &str, cmp: &[Compare], action: u32| -> Result<()> {
            let name = CString::new(name).unwrap();
            let number = resolve(name.as_ptr());
            if number < 0 {
                return Ok(());
            }
            if add(context, action, number, cmp.len() as u32, cmp.as_ptr()) != 0 {
                return Err(internal());
            }
            Ok(())
        };
        let eq = |arg, a| Compare {
            arg,
            op: 4,
            a,
            b: 0,
        };
        let masked = |arg, a, b| Compare { arg, op: 7, a, b };
        let result = (|| {
            for name in VMM.split_whitespace() {
                rule(name, &[], allow)?;
            }
            rule("prlimit64", &[eq(0, 0), eq(2, 0)], allow)?;
            for op in [0x1002, 0x1003] {
                rule("arch_prctl", &[eq(0, op)], allow)?;
            }
            rule("tgkill", &[eq(0, libc::getpid() as u64)], allow)?;
            rule("clone3", &[], 0x00050000 | libc::ENOSYS as u32)?;
            rule(
                "clone",
                &[masked(
                    0,
                    0x00020000
                        | 0x02000000
                        | 0x04000000
                        | 0x08000000
                        | 0x10000000
                        | 0x20000000
                        | 0x40000000
                        | 0x10000,
                    0x10000,
                )],
                allow,
            )?;
            {
                // The trusted launcher pins its current thread before KVM setup.
                // Keep affinity changes for every other process/thread forbidden.
                rule("sched_setaffinity", &[eq(0, 0)], allow)?;
                // The launcher makes itself non-dumpable (execve made it
                // dumpable again); it may only clear the flag, never set it.
                rule(
                    "prctl",
                    &[eq(0, libc::PR_SET_DUMPABLE as u64), eq(1, 0)],
                    allow,
                )?;
                // What the launcher calls on the one socket it has, the
                // guest's host-origin stream, and no more: it makes no
                // socket, connects, binds or accepts none, and sends and
                // receives with sendto and recvfrom, never with sendmsg or
                // recvmsg (which would also pass descriptors).
                for name in "shutdown getsockname getpeername".split_whitespace() {
                    rule(name, &[], allow)?;
                }
                // And with what arguments. An `int` argument is compared in
                // its low half: the high half of its register is not the
                // caller's to have set.
                let int = |arg, value: u64| masked(arg, 0xffff_ffff, value);
                // Message flags: those a guest may pass (guest_args.inc)
                // and the launcher's own MSG_NOSIGNAL; never MSG_FASTOPEN,
                // which connects, or MSG_OOB and MSG_ERRQUEUE.
                for name in ["sendto", "recvfrom"] {
                    rule(
                        name,
                        &[masked(
                            3,
                            0xffff_ffff & !(0x40 | 0x2 | 0x100 | 0x20 | 0x4000),
                            0,
                        )],
                        allow,
                    )?;
                }
                // Socket options: the ones the launcher reads and sets for
                // itself and passes on for a guest, by level and name.
                const SOCKET: u64 = 1;
                const TCP: u64 = 6;
                for (level, name) in [
                    (SOCKET, 2),  // SO_REUSEADDR
                    (SOCKET, 7),  // SO_SNDBUF
                    (SOCKET, 8),  // SO_RCVBUF
                    (SOCKET, 9),  // SO_KEEPALIVE
                    (SOCKET, 20), // SO_RCVTIMEO
                    (SOCKET, 21), // SO_SNDTIMEO
                    (TCP, 1),     // TCP_NODELAY
                    (TCP, 4),     // TCP_KEEPIDLE
                    (TCP, 5),     // TCP_KEEPINTVL
                    (TCP, 6),     // TCP_KEEPCNT
                ] {
                    rule("setsockopt", &[int(1, level), int(2, name)], allow)?;
                    rule("getsockopt", &[int(1, level), int(2, name)], allow)?;
                }
                for (level, name) in [
                    (SOCKET, 3),  // SO_TYPE
                    (SOCKET, 4),  // SO_ERROR
                    (SOCKET, 30), // SO_ACCEPTCONN
                    (SOCKET, 38), // SO_PROTOCOL
                    (SOCKET, 39), // SO_DOMAIN
                    (0, 2),       // IPPROTO_IP, IP_TTL
                ] {
                    rule("getsockopt", &[int(1, level), int(2, name)], allow)?;
                }
                // Descriptor control: duplicate, and the descriptor and
                // status flags. No owner, signal, lock, lease or pipe size.
                for command in [0, 1, 2, 3, 4, 1030] {
                    rule("fcntl", &[int(1, command)], allow)?;
                }
                // The launcher adds a filter of its own before its guest
                // first runs (runtime/native/running_filter.inc), which
                // refuses what only setting up takes. A filter can be added
                // and never removed: allowing that widens nothing.
                rule("seccomp", &[eq(0, 1)], allow)?;
                rule(
                    "prctl",
                    &[eq(0, libc::PR_SET_NO_NEW_PRIVS as u64), eq(1, 1)],
                    allow,
                )?;
                // The launcher's KVM calls, each by its whole request
                // value: direction and size as well as number. Matched on
                // the number alone, 0xa3 was KVM_ENABLE_CAP as much as the
                // KVM_GET_TSC_KHZ that was meant. KVM_GET_TSC_KHZ and
                // KVM_{SET,GET}_DEVICE_ATTR calibrate the guest vDSO's clock
                // page and keep every vCPU on one TSC offset;
                // KVM_X86_SET_MSR_FILTER refuses the guest every MSR.
                // KVM_ENABLE_CAP is here for one capability, set on each
                // vCPU as it is made (holding the guest to its paravirtual
                // feature leaf); the launcher's own filter refuses it, with
                // every other call that makes or shapes a VM, before the
                // guest first runs.
                for request in VMM_KVM_REQUESTS {
                    rule("ioctl", &[eq(1, *request)], allow)?;
                }
                rule("ioctl", &[eq(1, 0x5421)], allow)?;
            }
            if load(context) != 0 {
                return Err(internal());
            }
            Ok(())
        })();
        release(context);
        result
    }
}
fn executable_paths(binary: &Path) -> Result<Vec<(PathBuf, u64)>> {
    executable_paths_io(binary).map_err(|error| match error {
        Unreadable::Io(error) => format!("reading {}: {error}", binary.display()),
        Unreadable::Invalid(why) => why,
    })
}
enum Unreadable {
    Io(std::io::Error),
    Invalid(String),
}
impl From<std::io::Error> for Unreadable {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}
impl From<String> for Unreadable {
    fn from(why: String) -> Self {
        Self::Invalid(why)
    }
}
impl From<&str> for Unreadable {
    fn from(why: &str) -> Self {
        Self::Invalid(why.to_owned())
    }
}
fn executable_paths_io(binary: &Path) -> std::result::Result<Vec<(PathBuf, u64)>, Unreadable> {
    let binary = binary.canonicalize()?;
    let mut file = std::fs::File::open(&binary)?;
    let mut header = [0u8; 64];
    file.read_exact(&mut header)?;
    if &header[..6] != b"\x7fELF\x02\x01" {
        return Err("launch must be ELF64 little-endian".into());
    }
    let offset = u64::from_le_bytes(header[32..40].try_into().unwrap());
    let size = u16::from_le_bytes(header[54..56].try_into().unwrap());
    let count = u16::from_le_bytes(header[56..58].try_into().unwrap());
    if size != 56 || count > 128 {
        return Err("launch's ELF program headers".into());
    }
    let mut paths = vec![(binary, 5)];
    for index in 0..count {
        file.seek(SeekFrom::Start(offset + index as u64 * size as u64))?;
        let mut ph = [0u8; 56];
        file.read_exact(&mut ph)?;
        if u32::from_le_bytes(ph[..4].try_into().unwrap()) != 3 {
            continue;
        }
        let position = u64::from_le_bytes(ph[8..16].try_into().unwrap());
        let length = u64::from_le_bytes(ph[32..40].try_into().unwrap());
        if !(1..=4096).contains(&length) {
            return Err("launch's ELF interpreter".into());
        }
        file.seek(SeekFrom::Start(position))?;
        let mut bytes = vec![0; length as usize];
        file.read_exact(&mut bytes)?;
        while bytes.last() == Some(&0) {
            bytes.pop();
        }
        let interpreter = PathBuf::from(String::from_utf8(bytes).map_err(|_| internal())?);
        if !interpreter.is_absolute() {
            return Err("launch's ELF interpreter is not absolute".into());
        }
        paths.push((interpreter.canonicalize()?, 5));
    }
    for dir in ["/lib", "/lib64", "/usr/lib", "/usr/lib64"] {
        let path = Path::new(dir);
        if path.exists() {
            paths.push((path.canonicalize()?, 12));
        }
    }
    if Path::new("/etc/ld.so.cache").is_file() {
        paths.push((PathBuf::from("/etc/ld.so.cache"), 4));
    }
    Ok(paths)
}
/// Confines this process, which is to become `launch`: Landlock lets it
/// execute `launch` and its loader, read its libraries, and use `/dev/kvm`,
/// and nothing else of the filesystem, and connect no TCP port; seccomp
/// allows the calls `launch` makes ([`VMM`] and those allowed by argument),
/// and no socket of its own.
///
/// Call it in a fresh single-threaded process, just before it executes
/// `launch`.
pub fn vmm(launch: &Path) -> Result<i64> {
    if std::fs::read_dir("/proc/self/task")
        .map_err(|error| format!("/proc/self/task: {error}"))?
        .count()
        != 1
    {
        return Err("confinement requires a fresh single-threaded process".into());
    }
    let mut paths = executable_paths(launch)?;
    let library =
        unsafe { Library::new("libseccomp.so.2") }.map_err(|_| "libseccomp is required")?;
    paths.push((PathBuf::from("/dev/kvm"), 4 | 2 | (1 << 15)));
    privileges()?;
    // Abstract Unix sockets and signals of other domains are both out of
    // reach.
    let abi = landlock_scoped(&paths, &[], &[], 3)?;
    seccomp(&library)?;
    Ok(abi)
}
/// What a run's shim is confined to once it has started its VMM and dropped
/// to the run's uid, for the rest of its life. It relays and reports; it
/// needs to read, to speak to its run channel on `ports`, and to signal its
/// VMM. So:
///
/// - no new privileges, and no capabilities;
/// - Landlock: `readable` read-only and the rest of the filesystem not at
///   all (nothing created, written, removed or executed; no other run's or
///   tenant's file read), TCP connections only to `ports`, no TCP
///   listening, no abstract Unix socket of another domain. Signals are not
///   scoped: its VMM, started before this, is not in its domain;
/// - seccomp: what such a process has no use for is refused (see
///   [`SHIM_REFUSED`]), with every other call allowed. An allowlist, as the
///   compiler and the VMM have, would be tighter; the shim is an async
///   runtime with TLS, and what that calls changes with its dependencies.
///
/// Call it in the shim's single thread, before any other is started.
pub fn shim(ports: &[u16], readable: &[PathBuf]) -> Result<i64> {
    if std::fs::read_dir("/proc/self/task")
        .map_err(|error| format!("/proc/self/task: {error}"))?
        .count()
        != 1
    {
        return Err("confinement requires a single-threaded process".into());
    }
    let library =
        unsafe { Library::new("libseccomp.so.2") }.map_err(|_| "libseccomp is required")?;
    privileges()?;
    // READ_FILE and READ_DIR, under `readable` alone; nothing else,
    // anywhere. Everything else it uses (its libraries, the run's
    // credential and trust) it opened or read before this.
    let paths: Vec<_> = readable.iter().map(|path| (path.clone(), 4 | 8)).collect();
    let abi = landlock_scoped(&paths, &[], ports, 1)?;
    seccomp_refusing(&library)?;
    Ok(abi)
}

/// System calls a run's shim is refused. Not what it must not reach (its uid
/// and Landlock decide that) but what widens what a process can do to the
/// kernel or to other processes.
const SHIM_REFUSED: &str = "execve execveat ptrace process_vm_readv process_vm_writev kcmp pidfd_getfd process_madvise mount umount2 pivot_root chroot unshare setns bpf perf_event_open userfaultfd io_uring_setup io_uring_enter io_uring_register keyctl add_key request_key init_module finit_module delete_module kexec_load kexec_file_load open_by_handle_at name_to_handle_at swapon swapoff reboot acct quotactl quotactl_fd fanotify_init personality shmget shmat shmdt shmctl semget semop semtimedop semctl msgget msgsnd msgrcv msgctl mq_open mq_unlink mq_timedsend mq_timedreceive mq_notify mq_getsetattr memfd_secret mbind set_mempolicy migrate_pages move_pages setuid setgid setreuid setregid setresuid setresgid setgroups setfsuid setfsgid capset fsopen fsconfig fsmount fspick move_mount open_tree mount_setattr landlock_create_ruleset";

fn seccomp_refusing(library: &Library) -> Result<()> {
    unsafe {
        let init: libloading::Symbol<unsafe extern "C" fn(u32) -> *mut c_void> =
            library.get(b"seccomp_init").map_err(|_| internal())?;
        let resolve: libloading::Symbol<unsafe extern "C" fn(*const libc::c_char) -> i32> = library
            .get(b"seccomp_syscall_resolve_name")
            .map_err(|_| internal())?;
        let add: libloading::Symbol<
            unsafe extern "C" fn(*mut c_void, u32, i32, u32, *const Compare) -> i32,
        > = library
            .get(b"seccomp_rule_add_array")
            .map_err(|_| internal())?;
        let load: libloading::Symbol<unsafe extern "C" fn(*mut c_void) -> i32> =
            library.get(b"seccomp_load").map_err(|_| internal())?;
        let release: libloading::Symbol<unsafe extern "C" fn(*mut c_void)> =
            library.get(b"seccomp_release").map_err(|_| internal())?;
        // Allowed unless a rule refuses it.
        let context = init(0x7fff0000);
        if context.is_null() {
            return Err(internal());
        }
        let refuse = 0x00050000 | libc::EPERM as u32;
        let rule = |name: &str, cmp: &[Compare], action: u32| -> Result<()> {
            let name = CString::new(name).unwrap();
            let number = resolve(name.as_ptr());
            // A call this architecture or this libseccomp does not know is
            // not one the shim could make by name either.
            if number < 0 {
                return Ok(());
            }
            if add(context, action, number, cmp.len() as u32, cmp.as_ptr()) != 0 {
                return Err(internal());
            }
            Ok(())
        };
        let compare = |arg, op, a, b| Compare { arg, op, a, b };
        let result = (|| {
            for name in SHIM_REFUSED.split_whitespace() {
                rule(name, &[], refuse)?;
            }
            // Threads, not processes in new namespaces: one rule for each
            // namespace flag of `clone`, and `clone3` as unknown, so that
            // libc falls back to `clone`.
            rule("clone3", &[], 0x00050000 | libc::ENOSYS as u32)?;
            for flag in [
                0x00020000u64, // CLONE_NEWNS
                0x02000000,    // CLONE_NEWCGROUP
                0x04000000,    // CLONE_NEWUTS
                0x08000000,    // CLONE_NEWIPC
                0x10000000,    // CLONE_NEWUSER
                0x20000000,    // CLONE_NEWPID
                0x40000000,    // CLONE_NEWNET
                0x00000080,    // CLONE_NEWTIME
            ] {
                rule("clone", &[compare(0, 7, flag, flag)], refuse)?;
            }
            // Sockets: Unix, IPv4, IPv6, and netlink's routing protocol,
            // which the resolver asks for the host's addresses. Families 3
            // to 9, and every family over IPv6 but that one, are refused.
            for family in 3..=9u64 {
                rule("socket", &[compare(0, 4, family, 0)], refuse)?;
            }
            for family in 11..=15u64 {
                rule("socket", &[compare(0, 4, family, 0)], refuse)?;
            }
            rule("socket", &[compare(0, 5, 17, 0)], refuse)?;
            rule(
                "socket",
                &[compare(0, 4, 16, 0), compare(2, 1, 0, 0)],
                refuse,
            )?;
            // Never allow re-enabling dumpability after the shim dropped it.
            rule(
                "prctl",
                &[
                    compare(0, 4, libc::PR_SET_DUMPABLE as u64, 0),
                    compare(1, 1, 0, 0),
                ],
                refuse,
            )?;
            // socketpair is only needed for AF_UNIX internal channels.
            rule(
                "socketpair",
                &[compare(0, 1, libc::AF_UNIX as u64, 0)],
                refuse,
            )?;
            if load(context) != 0 {
                return Err(internal());
            }
            Ok(())
        })();
        release(context);
        result
    }
}

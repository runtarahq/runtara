//! What `compile` confines itself to before it reads a byte of the
//! component: it is the first thing on a host to parse a tenant's bytes, so
//! it is held as the VMM and the shim are, by no new privileges and no
//! capabilities, resource limits, Landlock, and seccomp. Once confined it
//! reaches no file by its path and no network: it reads the component and
//! writes the compiled code on the two descriptors it opened before, and
//! that is all.
//!
//! Derived from Fenders' `fenders-node` (Apache-2.0; see NOTICE), as the
//! shim's confinement is.
use anyhow::{Result, bail};
use libloading::Library;
use std::ffi::{CString, c_void};

/// The limits it runs under: its address space (a component of the largest
/// size compiles in far less), the processor time it may take, and the
/// largest file it may write.
const ADDRESS_SPACE_BYTES: u64 = 8 << 30;
const CPU_SECONDS: u64 = 600;
const FILE_BYTES: u64 = 2 << 30;

fn check(value: i64, what: &str) -> Result<i64> {
    if value < 0 {
        bail!(
            "confining compile ({what}): {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(value)
}

fn limit(resource: libc::__rlimit_resource_t, value: u64, what: &str) -> Result<()> {
    let limit = libc::rlimit {
        rlim_cur: value,
        rlim_max: value,
    };
    // SAFETY: setrlimit with a limit it reads.
    check(unsafe { libc::setrlimit(resource, &limit) } as i64, what).map(drop)
}

#[repr(C)]
struct Ruleset {
    fs: u64,
    net: u64,
    scoped: u64,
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

/// Calls it is refused: what widens what a process can do to the kernel or
/// to other processes, and every socket.
const REFUSED: &str = "socket socketpair execve execveat ptrace process_vm_readv process_vm_writev kcmp pidfd_open pidfd_getfd process_madvise mount umount2 pivot_root chroot unshare setns bpf perf_event_open userfaultfd io_uring_setup io_uring_enter io_uring_register keyctl add_key request_key init_module finit_module delete_module kexec_load kexec_file_load open_by_handle_at name_to_handle_at swapon swapoff reboot acct quotactl quotactl_fd fanotify_init personality shmget shmat shmdt shmctl semget semop semtimedop semctl msgget msgsnd msgrcv msgctl mq_open mq_unlink mq_timedsend mq_timedreceive mq_notify mq_getsetattr memfd_secret mbind set_mempolicy migrate_pages move_pages setuid setgid setreuid setregid setresuid setresgid setgroups setfsuid setfsgid capset fsopen fsconfig fsmount fspick move_mount open_tree mount_setattr landlock_create_ruleset prlimit64 setrlimit";

/// Confines this process. Call it in `compile`'s single thread, before any
/// other is started and before the component is read, with its input and
/// output already open.
pub fn compiler() -> Result<()> {
    if std::fs::read_dir("/proc/self/task")?.count() != 1 {
        bail!("confining compile: it must be single-threaded");
    }
    // SAFETY: loading the system's libseccomp, whose symbols are read below.
    let library = unsafe { Library::new("libseccomp.so.2") }
        .map_err(|_| anyhow::anyhow!("confining compile: libseccomp is required"))?;
    limit(libc::RLIMIT_AS, ADDRESS_SPACE_BYTES, "RLIMIT_AS")?;
    limit(libc::RLIMIT_CPU, CPU_SECONDS, "RLIMIT_CPU")?;
    limit(libc::RLIMIT_FSIZE, FILE_BYTES, "RLIMIT_FSIZE")?;
    limit(libc::RLIMIT_CORE, 0, "RLIMIT_CORE")?;
    // SAFETY: prctl and capset with arguments they read.
    unsafe {
        check(
            libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) as i64,
            "no_new_privs",
        )?;
        check(
            libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) as i64,
            "dumpable",
        )?;
        check(
            libc::prctl(
                libc::PR_CAP_AMBIENT,
                libc::PR_CAP_AMBIENT_CLEAR_ALL,
                0,
                0,
                0,
            ) as i64,
            "ambient capabilities",
        )?;
        let header = CapHeader {
            version: 0x2008_0522,
            pid: 0,
        };
        let data = [CapData::default(); 2];
        check(
            libc::syscall(libc::SYS_capset, &header, data.as_ptr()),
            "capabilities",
        )?;
    }
    landlock()?;
    seccomp(&library)
}

/// Every filesystem access and TCP bind and connect handled, none allowed;
/// abstract Unix sockets and signals of other domains out of reach.
fn landlock() -> Result<()> {
    // SAFETY: landlock_create_ruleset asking for the ABI version.
    let abi = check(unsafe { libc::syscall(444, 0, 0, 1) }, "Landlock")?;
    if abi < 6 {
        bail!("confining compile: Landlock ABI 6 or newer is required");
    }
    let attr = Ruleset {
        fs: (1 << 16) - 1,
        net: 3,
        scoped: 3,
    };
    // SAFETY: landlock_create_ruleset with an attribute of its size.
    let fd = check(
        unsafe { libc::syscall(444, &attr, std::mem::size_of::<Ruleset>(), 0) },
        "Landlock ruleset",
    )? as i32;
    // SAFETY: landlock_restrict_self on the ruleset just made, then closed.
    let restricted = unsafe { libc::syscall(446, fd, 0) };
    // SAFETY: closing the ruleset's descriptor, which it owns.
    unsafe { libc::close(fd) };
    check(restricted, "Landlock").map(drop)
}

fn seccomp(library: &Library) -> Result<()> {
    let failed = || anyhow::anyhow!("confining compile: seccomp");
    // SAFETY: libseccomp's functions, by their C signatures.
    unsafe {
        let init: libloading::Symbol<unsafe extern "C" fn(u32) -> *mut c_void> =
            library.get(b"seccomp_init").map_err(|_| failed())?;
        let resolve: libloading::Symbol<unsafe extern "C" fn(*const libc::c_char) -> i32> = library
            .get(b"seccomp_syscall_resolve_name")
            .map_err(|_| failed())?;
        let add: libloading::Symbol<
            unsafe extern "C" fn(*mut c_void, u32, i32, u32, *const Compare) -> i32,
        > = library
            .get(b"seccomp_rule_add_array")
            .map_err(|_| failed())?;
        let load: libloading::Symbol<unsafe extern "C" fn(*mut c_void) -> i32> =
            library.get(b"seccomp_load").map_err(|_| failed())?;
        let release: libloading::Symbol<unsafe extern "C" fn(*mut c_void)> =
            library.get(b"seccomp_release").map_err(|_| failed())?;
        // Allowed unless a rule refuses it.
        let context = init(0x7fff_0000);
        if context.is_null() {
            return Err(failed());
        }
        let refuse = 0x0005_0000 | libc::EPERM as u32;
        let rule = |name: &str, compare: &[Compare], action: u32| -> Result<()> {
            let name = CString::new(name).expect("a call's name");
            let number = resolve(name.as_ptr());
            // A call this architecture does not have is not one to refuse.
            if number < 0 {
                return Ok(());
            }
            if add(
                context,
                action,
                number,
                compare.len() as u32,
                compare.as_ptr(),
            ) != 0
            {
                return Err(failed());
            }
            Ok(())
        };
        let result = (|| {
            for name in REFUSED.split_whitespace() {
                rule(name, &[], refuse)?;
            }
            // Threads, not processes in new namespaces; `clone3` as unknown,
            // so that libc falls back to `clone`.
            rule("clone3", &[], 0x0005_0000 | libc::ENOSYS as u32)?;
            for flag in [
                0x0002_0000u64, // CLONE_NEWNS
                0x0200_0000,    // CLONE_NEWCGROUP
                0x0400_0000,    // CLONE_NEWUTS
                0x0800_0000,    // CLONE_NEWIPC
                0x1000_0000,    // CLONE_NEWUSER
                0x2000_0000,    // CLONE_NEWPID
                0x4000_0000,    // CLONE_NEWNET
                0x0000_0080,    // CLONE_NEWTIME
            ] {
                let masked = Compare {
                    arg: 0,
                    op: 7,
                    a: flag,
                    b: flag,
                };
                rule("clone", &[masked], refuse)?;
            }
            if load(context) != 0 {
                return Err(failed());
            }
            Ok(())
        })();
        release(context);
        result
    }
}

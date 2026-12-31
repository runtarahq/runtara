//! No network for the VM, and none for the shim but its run channel, held
//! by the kernel.
//!
//! A guest has no socket of its own: `launch` gives it none, and its
//! confinement refuses the VMM a socket of its own. [`none`] is the
//! backstop under both: programs attached to the VM's cgroup refuse every
//! IPv4 and IPv6 connect and every UDP send of its processes. They stay for
//! as long as the cgroup does and are not the VMM's to remove: it has no
//! `bpf` call, and no privilege.
//!
//! [`only`] is the shim's: its own leaf connects to its run channel and
//! nowhere else.
//!
//! Loading them takes root. A shim that is not root (rootless) has the
//! launcher's and its confinement's refusal alone.
//!
//! Derived from Fenders' `fenders-node` (Apache-2.0; see NOTICE).
use std::net::SocketAddrV4;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;

/// `struct bpf_insn`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Insn {
    code: u8,
    registers: u8,
    offset: i16,
    immediate: i32,
}

/// The program: `r0 = 0; exit`, a refusal.
const REFUSE: [Insn; 2] = [
    Insn {
        code: 0xb7,
        registers: 0,
        offset: 0,
        immediate: 0,
    },
    Insn {
        code: 0x95,
        registers: 0,
        offset: 0,
        immediate: 0,
    },
];

const PROG_LOAD: libc::c_long = 5;
const PROG_ATTACH: libc::c_long = 8;
const CGROUP_SOCK_ADDR: u32 = 18;
const INET4_CONNECT: u32 = 10;
const INET6_CONNECT: u32 = 11;
const UDP4_SENDMSG: u32 = 14;
const UDP6_SENDMSG: u32 = 15;

fn bpf(command: libc::c_long, attr: &[u8; 128]) -> std::io::Result<i32> {
    match unsafe { libc::syscall(libc::SYS_bpf, command, attr.as_ptr(), attr.len()) } {
        -1 => Err(std::io::Error::last_os_error()),
        value => Ok(value as i32),
    }
}

fn load(code: &[Insn], attach: u32) -> std::io::Result<OwnedFd> {
    // `union bpf_attr` for BPF_PROG_LOAD: the fields used, the rest zero.
    let mut attr = [0u8; 128];
    attr[0..4].copy_from_slice(&CGROUP_SOCK_ADDR.to_ne_bytes());
    attr[4..8].copy_from_slice(&(code.len() as u32).to_ne_bytes());
    attr[8..16].copy_from_slice(&(code.as_ptr() as u64).to_ne_bytes());
    attr[16..24].copy_from_slice(&(c"GPL".as_ptr() as u64).to_ne_bytes());
    attr[68..72].copy_from_slice(&attach.to_ne_bytes());
    bpf(PROG_LOAD, &attr).map(|fd| unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Attaches each `(program, attach type)` to `cgroup`, for as long as it
/// lasts.
fn attach(cgroup: &Path, programs: &[(&[Insn], u32)]) -> std::io::Result<()> {
    let directory = std::fs::File::open(cgroup)?;
    for &(code, attach) in programs {
        let loaded = load(code, attach)?;
        // BPF_PROG_ATTACH: target_fd, attach_bpf_fd, attach_type.
        let mut attr = [0u8; 128];
        attr[0..4].copy_from_slice(&directory.as_raw_fd().to_ne_bytes());
        attr[4..8].copy_from_slice(&loaded.as_raw_fd().to_ne_bytes());
        attr[8..12].copy_from_slice(&attach.to_ne_bytes());
        bpf(PROG_ATTACH, &attr)?;
    }
    Ok(())
}

/// From now on, a process in `cgroup` connects no socket and sends no
/// datagram anywhere, IPv4 or IPv6.
pub fn none(cgroup: &Path) -> std::io::Result<()> {
    attach(
        cgroup,
        &[
            (&REFUSE, INET4_CONNECT),
            (&REFUSE, UDP4_SENDMSG),
            (&REFUSE, INET6_CONNECT),
            (&REFUSE, UDP6_SENDMSG),
        ],
    )
}

/// The program that lets an IPv4 connect through to `to` alone: `r0` is 1
/// when the context's `user_ip4` and `user_port` (`struct bpf_sock_addr`,
/// both in network order) are `to`'s, else 0.
fn only_to(to: SocketAddrV4) -> [Insn; 8] {
    // Each read as the u32 it is stored in: the address's bytes in order,
    // the port's in its low half.
    let ip = u32::from_ne_bytes(to.ip().octets()) as i32;
    let port = u32::from(to.port().to_be()) as i32;
    let load = |offset| Insn {
        code: 0x61, // BPF_LDX | BPF_MEM | BPF_W
        registers: 2 | (1 << 4),
        offset,
        immediate: 0,
    };
    let unless = |value, skip| Insn {
        code: 0x55, // BPF_JMP | BPF_JNE | BPF_K
        registers: 2,
        offset: skip,
        immediate: value,
    };
    let answer = |value| Insn {
        code: 0xb7, // BPF_ALU64 | BPF_MOV | BPF_K
        registers: 0,
        offset: 0,
        immediate: value,
    };
    let exit = Insn {
        code: 0x95,
        registers: 0,
        offset: 0,
        immediate: 0,
    };
    [
        load(4), // user_ip4
        unless(ip, 4),
        load(24), // user_port
        unless(port, 2),
        answer(1),
        exit,
        answer(0),
        exit,
    ]
}

/// From now on, a process in `cgroup` connects to `to` alone: no other
/// address or port, nothing over IPv6, no datagram anywhere. Its run
/// channel's port alone is not enough (Landlock's network rules know ports,
/// not addresses): that port, on another host, is anyone's to listen on.
pub fn only(cgroup: &Path, to: SocketAddrV4) -> std::io::Result<()> {
    attach(
        cgroup,
        &[
            (&only_to(to), INET4_CONNECT),
            (&REFUSE, UDP4_SENDMSG),
            (&REFUSE, INET6_CONNECT),
            (&REFUSE, UDP6_SENDMSG),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_program_compares_address_and_port_as_the_kernel_stores_them() {
        let program = only_to("127.0.0.1:4000".parse().unwrap());
        // 127.0.0.1 read as a u32 from its bytes in order; 4000 is 0x0fa0,
        // stored 0x0f 0xa0.
        let ip: [u8; 4] = program[1].immediate.to_ne_bytes();
        assert_eq!(ip, [127, 0, 0, 1]);
        let port = (program[3].immediate as u32).to_ne_bytes();
        assert_eq!(&port[..2], &[0x0f, 0xa0]);
        assert_eq!(&port[2..], &[0, 0]);
    }

    /// As root, on cgroup v2: a process in the cgroup reaches the one
    /// address and port, and not another port on it.
    /// `sudo -E cargo test -p runtara-kvm-shim -- --ignored`
    #[test]
    #[ignore = "needs root and cgroup v2"]
    fn a_process_in_the_cgroup_connects_to_the_one_destination_alone() {
        let allowed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = |listener: &std::net::TcpListener| listener.local_addr().unwrap().port();
        let cgroup =
            Path::new("/sys/fs/cgroup").join(format!("runtara-kvm-test-{}", std::process::id()));
        std::fs::create_dir(&cgroup).unwrap();
        only(
            &cgroup,
            SocketAddrV4::new([127, 0, 0, 1].into(), port(&allowed)),
        )
        .unwrap();
        let connects = |to: u16| {
            std::process::Command::new("bash")
                .arg("-c")
                .arg(format!(
                    "echo $$ > {}/cgroup.procs && exec 3<>/dev/tcp/127.0.0.1/{to}",
                    cgroup.display()
                ))
                .status()
                .unwrap()
                .success()
        };
        let (reached, refused) = (connects(port(&allowed)), connects(port(&other)));
        std::fs::remove_dir(&cgroup).unwrap();
        assert!(reached, "the allowed destination");
        assert!(!refused, "another port");
    }
}

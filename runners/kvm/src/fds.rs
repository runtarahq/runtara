// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Between the runner and its helper, over a Unix socket: one JSON line per
//! message, the first of a request carrying open descriptors with it
//! (`SCM_RIGHTS`), and the uid of the process at the other end
//! (`SO_PEERCRED`).

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;

/// The most descriptors one message carries.
pub const MAX_FDS: usize = 4;
/// The longest line either side reads.
pub const MAX_LINE: usize = 1024 * 1024;

/// Sends `line` (and a newline) with `fds`, which go with its first byte.
pub fn send(stream: &UnixStream, line: &[u8], fds: &[RawFd]) -> io::Result<()> {
    assert!(fds.len() <= MAX_FDS);
    let mut bytes = line.to_vec();
    bytes.push(b'\n');
    let mut space = [0u8; 64];
    // SAFETY: CMSG_SPACE only computes a size.
    let control = unsafe { libc::CMSG_SPACE(size_of_val(fds) as u32) } as usize;
    let mut iov = libc::iovec {
        iov_base: bytes.as_mut_ptr().cast(),
        iov_len: bytes.len(),
    };
    // SAFETY: a zeroed msghdr is valid; every pointer set below outlives the call.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    if !fds.is_empty() {
        message.msg_control = space.as_mut_ptr().cast();
        message.msg_controllen = control as _;
        // SAFETY: the control buffer holds one header and `fds`.
        unsafe {
            let header = libc::CMSG_FIRSTHDR(&message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(size_of_val(fds) as u32) as _;
            std::ptr::copy_nonoverlapping(
                fds.as_ptr(),
                libc::CMSG_DATA(header).cast::<RawFd>(),
                fds.len(),
            );
        }
    }
    // SAFETY: `message` is valid for the call.
    let sent = unsafe { libc::sendmsg(stream.as_raw_fd(), &message, libc::MSG_NOSIGNAL) };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }
    let sent = sent as usize;
    if sent < bytes.len() {
        use std::io::Write;
        (&*stream).write_all(&bytes[sent..])?;
    }
    Ok(())
}

/// Receives one line, and the descriptors that came with its first bytes.
pub fn receive(stream: &UnixStream) -> io::Result<(Vec<u8>, Vec<OwnedFd>)> {
    let mut first = vec![0u8; 64 * 1024];
    let mut space = [0u8; 64];
    let mut iov = libc::iovec {
        iov_base: first.as_mut_ptr().cast(),
        iov_len: first.len(),
    };
    // SAFETY: a zeroed msghdr is valid; every pointer set below outlives the call.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = space.as_mut_ptr().cast();
    message.msg_controllen = space.len() as _;
    // SAFETY: `message` is valid for the call.
    let read = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut message, libc::MSG_CMSG_CLOEXEC) };
    if read < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut fds = Vec::new();
    // SAFETY: walking the control messages the kernel wrote.
    unsafe {
        let mut header = libc::CMSG_FIRSTHDR(&message);
        while !header.is_null() {
            if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
                let count =
                    ((*header).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / size_of::<RawFd>();
                let data = libc::CMSG_DATA(header).cast::<RawFd>();
                for index in 0..count {
                    fds.push(OwnedFd::from_raw_fd(*data.add(index)));
                }
            }
            header = libc::CMSG_NXTHDR(&message, header);
        }
    }
    if message.msg_flags & libc::MSG_CTRUNC != 0 || fds.len() > MAX_FDS {
        return Err(io::Error::other("too many descriptors"));
    }
    first.truncate(read as usize);
    if read == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    // A request is answered before the next is sent: a first read that
    // holds more than one message is not this protocol.
    let mut line = first;
    if let Some(end) = line.iter().position(|byte| *byte == b'\n') {
        if end + 1 != line.len() {
            return Err(io::Error::other("more than one message at once"));
        }
        line.pop();
        return Ok((line, fds));
    }
    let rest = read_line(stream)?;
    if line.len() + rest.len() > MAX_LINE {
        return Err(io::Error::other("a line over the limit"));
    }
    line.extend_from_slice(&rest);
    Ok((line, fds))
}

/// Reads one plain line (no descriptors), without its newline.
pub fn read_line(stream: &UnixStream) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    let mut reader = stream;
    let mut byte = [0u8; 1];
    loop {
        use std::io::Read;
        if reader.read(&mut byte)? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if byte[0] == b'\n' {
            return Ok(line);
        }
        if line.len() >= MAX_LINE {
            return Err(io::Error::other("a line over the limit"));
        }
        line.push(byte[0]);
    }
}

/// The uid of the process at the other end of `stream`.
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    // SAFETY: a zeroed ucred is valid; getsockopt writes at most its size.
    let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: valid pointers to a ucred and its length.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut length,
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(credentials.uid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, Write};

    #[test]
    fn a_line_carries_its_descriptors() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"component").unwrap();
        file.rewind().unwrap();
        send(&ours, br#"{"op":"start"}"#, &[file.as_raw_fd()]).unwrap();
        let (line, fds) = receive(&theirs).unwrap();
        send(&ours, b"second", &[]).unwrap();
        assert_eq!(line, br#"{"op":"start"}"#);
        assert_eq!(fds.len(), 1);
        let mut got = String::new();
        std::fs::File::from(fds.into_iter().next().unwrap())
            .read_to_string(&mut got)
            .unwrap();
        assert_eq!(got, "component");
        assert_eq!(read_line(&theirs).unwrap(), b"second");
        // SAFETY: getuid has no preconditions.
        assert_eq!(peer_uid(&theirs).unwrap(), unsafe { libc::getuid() });
    }
}

//! Noticing new programs the moment they start, so a blocked app is closed in
//! a fraction of a second instead of at the next 5 s scan.
//!
//! Uses the kernel's process events connector (netlink, `NETLINK_CONNECTOR` /
//! `CN_IDX_PROC`; needs root, which the agent is). Each `exec` of a non-system
//! user (uid ≥ 1000) is passed on as that uid; the heartbeat loop then runs a
//! quick enforcement pass. This is only a trigger: if the socket can't be
//! opened, the regular scan still closes everything, just later.

use std::io;
use std::mem::size_of;

use tokio::sync::mpsc;

const NETLINK_CONNECTOR: libc::c_int = 11;
const CN_IDX_PROC: u32 = 1;
const CN_VAL_PROC: u32 = 1;
const PROC_CN_MCAST_LISTEN: u32 = 1;
const PROC_EVENT_EXEC: u32 = 0x0000_0002;

/// `struct nlmsghdr`
const NLMSG_HDR: usize = 16;
/// `struct cn_msg` without its data: id (idx, val), seq, ack, len (u16), flags (u16)
const CN_MSG_HDR: usize = 20;
/// `struct proc_event` up to the event data: what, cpu, timestamp_ns
const PROC_EVENT_HDR: usize = 16;

/// Starts watching; `None` (logged once) when the kernel interface is missing
/// or not allowed. Events of uids below 1000 are dropped right in the thread.
pub fn start() -> Option<mpsc::Receiver<u32>> {
    let fd = match open() {
        Ok(fd) => fd,
        Err(e) => {
            tracing::warn!("Process start events unavailable ({e}): blocked apps are closed by the regular scan only");
            return None;
        }
    };
    let (tx, rx) = mpsc::channel(256);
    let spawned = std::thread::Builder::new().name("exec-watch".into()).spawn(move || run(fd, tx));
    if let Err(e) = spawned {
        tracing::warn!("Process start watcher thread failed: {e}");
        // SAFETY: closing the socket we opened; nothing else uses it.
        unsafe { libc::close(fd) };
        return None;
    }
    tracing::info!("Watching process starts: blocked apps are closed as soon as they start");
    Some(rx)
}

fn open() -> io::Result<libc::c_int> {
    // SAFETY: plain socket/bind/send syscalls on a socket owned by this function;
    // the buffers passed live for the duration of each call.
    unsafe {
        let fd = libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, NETLINK_CONNECTOR);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut addr: libc::sockaddr_nl = std::mem::zeroed();
        addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
        addr.nl_groups = CN_IDX_PROC;
        addr.nl_pid = 0; // the kernel picks a unique port id
        if libc::bind(fd, &addr as *const _ as *const libc::sockaddr, size_of::<libc::sockaddr_nl>() as libc::socklen_t) < 0 {
            let e = io::Error::last_os_error();
            libc::close(fd);
            return Err(e);
        }
        let msg = listen_message();
        if libc::send(fd, msg.as_ptr() as *const libc::c_void, msg.len(), 0) < 0 {
            let e = io::Error::last_os_error();
            libc::close(fd);
            return Err(e);
        }
        Ok(fd)
    }
}

/// nlmsghdr + cn_msg + `PROC_CN_MCAST_LISTEN`.
fn listen_message() -> Vec<u8> {
    let total = NLMSG_HDR + CN_MSG_HDR + 4;
    let mut m = Vec::with_capacity(total);
    m.extend_from_slice(&(total as u32).to_ne_bytes()); // nlmsg_len
    m.extend_from_slice(&(libc::NLMSG_DONE as u16).to_ne_bytes()); // nlmsg_type
    m.extend_from_slice(&0u16.to_ne_bytes()); // nlmsg_flags
    m.extend_from_slice(&0u32.to_ne_bytes()); // nlmsg_seq
    m.extend_from_slice(&std::process::id().to_ne_bytes()); // nlmsg_pid
    m.extend_from_slice(&CN_IDX_PROC.to_ne_bytes());
    m.extend_from_slice(&CN_VAL_PROC.to_ne_bytes());
    m.extend_from_slice(&0u32.to_ne_bytes()); // seq
    m.extend_from_slice(&0u32.to_ne_bytes()); // ack
    m.extend_from_slice(&4u16.to_ne_bytes()); // len
    m.extend_from_slice(&0u16.to_ne_bytes()); // flags
    m.extend_from_slice(&PROC_CN_MCAST_LISTEN.to_ne_bytes());
    m
}

/// The pid of an exec event in one received datagram, if it is one.
fn exec_pid(buf: &[u8]) -> Option<u32> {
    let u32_at = |off: usize| buf.get(off..off + 4).map(|b| u32::from_ne_bytes(b.try_into().unwrap()));
    let ev = NLMSG_HDR + CN_MSG_HDR;
    if u32_at(NLMSG_HDR)? != CN_IDX_PROC || u32_at(ev)? != PROC_EVENT_EXEC {
        return None;
    }
    // exec event data: process_pid, process_tgid — the thread group is the process
    u32_at(ev + PROC_EVENT_HDR + 4)
}

fn real_uid(pid: u32) -> Option<u32> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    status.lines().find_map(|l| l.strip_prefix("Uid:")?.split_whitespace().next()?.parse().ok())
}

fn run(fd: libc::c_int, tx: mpsc::Sender<u32>) {
    let mut buf = vec![0u8; 4096];
    loop {
        // SAFETY: recv into a buffer we own, of the length we pass.
        let n = unsafe { libc::recv(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
        if n < 0 {
            let e = io::Error::last_os_error();
            match e.raw_os_error() {
                Some(libc::EINTR) => continue,
                // the kernel dropped events (a burst of starts): nothing to recover,
                // the next start or the regular scan catches up
                Some(libc::ENOBUFS) => continue,
                _ => {
                    tracing::warn!("Process start events stopped ({e}): blocked apps are closed by the regular scan only");
                    break;
                }
            }
        }
        let Some(pid) = exec_pid(&buf[..n as usize]) else { continue };
        let Some(uid) = real_uid(pid).filter(|&u| u >= 1000) else { continue };
        // full: a pass is already due, dropping is fine; closed: the agent is stopping
        if let Err(mpsc::error::TrySendError::Closed(_)) = tx.try_send(uid) {
            break;
        }
    }
    // SAFETY: closing the socket this thread owns.
    unsafe { libc::close(fd) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(what: u32, pid: u32) -> Vec<u8> {
        let mut m = vec![0u8; NLMSG_HDR];
        m.extend_from_slice(&CN_IDX_PROC.to_ne_bytes());
        m.extend_from_slice(&CN_VAL_PROC.to_ne_bytes());
        m.extend_from_slice(&[0u8; 12]); // seq, ack, len, flags
        m.extend_from_slice(&what.to_ne_bytes());
        m.extend_from_slice(&0u32.to_ne_bytes()); // cpu
        m.extend_from_slice(&0u64.to_ne_bytes()); // timestamp
        m.extend_from_slice(&pid.to_ne_bytes()); // process_pid (a thread)
        m.extend_from_slice(&(pid + 1).to_ne_bytes()); // process_tgid
        m
    }

    #[test]
    fn parses_exec_events_only() {
        assert_eq!(exec_pid(&event(PROC_EVENT_EXEC, 4242)), Some(4243));
        assert_eq!(exec_pid(&event(0x1, 4242)), None); // fork
        assert_eq!(exec_pid(&event(PROC_EVENT_EXEC, 1)[..30]), None); // truncated
    }

    #[test]
    fn listen_message_layout() {
        let m = listen_message();
        assert_eq!(m.len(), 40);
        assert_eq!(u32::from_ne_bytes(m[0..4].try_into().unwrap()), 40);
        assert_eq!(u32::from_ne_bytes(m[36..40].try_into().unwrap()), PROC_CN_MCAST_LISTEN);
    }

    #[test]
    fn reads_the_real_uid() {
        assert_eq!(real_uid(std::process::id()), Some(unsafe { libc::getuid() }));
    }
}

//! Process starts from the kernel's proc connector, so a blocked or limited app
//! is closed right after it starts instead of at the next `/proc` scan.
//!
//! The connector multicasts a `struct proc_event` (linux/cn_proc.h) inside a
//! `struct cn_msg` inside a netlink message for every fork/exec/exit. A blocking
//! thread reads them, keeps the execs of watched children (real UID from
//! `/proc/<pid>/status`) and wakes the heartbeat loop, which coalesces a burst
//! into one enforcement pass. Without the connector (no `CAP_NET_ADMIN` on old
//! kernels, a container) the periodic scan still closes apps, only later.

use std::collections::HashSet;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, watch};

/// Wait after the first exec before the pass: launchers, browsers and Steam
/// start many processes at once, and the app's own process may come a moment
/// after its launcher.
pub const BATCH_DELAY: Duration = Duration::from_millis(150);

const NLMSG_HDRLEN: usize = 16;
const NLMSG_DONE: u16 = 3;
const CN_MSG_HDRLEN: usize = 20;
const CN_IDX_PROC: u32 = 1;
const CN_VAL_PROC: u32 = 1;
const PROC_CN_MCAST_LISTEN: u32 = 1;
const PROC_EVENT_EXEC: u32 = 0x0000_0002;
/// `what`, `cpu`, `timestamp_ns` before the event's union.
const PROC_EVENT_HDRLEN: usize = 16;

/// What the listener thread tells the heartbeat loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wake {
    /// A watched child's process (tgid) ran `exec`.
    Exec(u32),
    /// The socket buffer overflowed and events were lost.
    Overrun,
}

/// Coalesces wake-ups into one pass `BATCH_DELAY` after the first, which also
/// caps passes at one per `BATCH_DELAY`.
#[derive(Debug, Default)]
pub struct ExecBatch {
    due: Option<Instant>,
    pids: HashSet<u32>,
}

impl ExecBatch {
    pub fn add(&mut self, now: Instant, wake: Wake) {
        self.due.get_or_insert(now + BATCH_DELAY);
        if let Wake::Exec(pid) = wake {
            self.pids.insert(pid);
        }
    }

    /// When the pending pass should run; `None` when nothing is pending.
    pub fn due(&self) -> Option<Instant> {
        self.due
    }

    /// Clears the pending pass, returning the processes that ran `exec`.
    pub fn take(&mut self) -> HashSet<u32> {
        self.due = None;
        std::mem::take(&mut self.pids)
    }
}

/// The heartbeat loop's end of the listener.
pub struct ExecEvents {
    pub rx: mpsc::Receiver<Wake>,
    lost: Arc<AtomicBool>,
}

impl ExecEvents {
    /// Whether events were lost since the last call (socket overrun, or the loop
    /// fell behind): any cached identity may then be stale.
    pub fn take_lost(&self) -> bool {
        self.lost.swap(false, Ordering::AcqRel)
    }
}

/// The listener thread's end.
struct Sink {
    tx: mpsc::Sender<Wake>,
    lost: Arc<AtomicBool>,
}

impl Sink {
    /// `false` once the heartbeat loop is gone.
    fn wake(&self, w: Wake) -> bool {
        match self.tx.try_send(w) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) => {
                self.lost.store(true, Ordering::Release);
                true
            }
            Err(TrySendError::Closed(_)) => false,
        }
    }

    fn overrun(&self) -> bool {
        self.lost.store(true, Ordering::Release);
        self.wake(Wake::Overrun)
    }
}

/// Starts the listener thread. `watched` holds the UIDs whose app starts matter
/// right now; `None` when the connector can't be used.
pub fn listen(watched: watch::Receiver<HashSet<u32>>) -> Option<ExecEvents> {
    let sock = match open() {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("Process start events unavailable ({e}); blocked apps are closed at the next scan");
            return None;
        }
    };
    let (tx, rx) = mpsc::channel(1024);
    let lost = Arc::new(AtomicBool::new(false));
    let sink = Sink { tx, lost: lost.clone() };
    if let Err(e) = std::thread::Builder::new().name("proc-events".into()).spawn(move || run(&sock, &watched, &sink)) {
        tracing::warn!("Process start events unavailable ({e}); blocked apps are closed at the next scan");
        return None;
    }
    tracing::info!("Listening for process starts (proc connector)");
    Some(ExecEvents { rx, lost })
}

fn open() -> io::Result<OwnedFd> {
    // SAFETY: plain socket(2); the fd is owned right away.
    let fd = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, libc::NETLINK_CONNECTOR) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a fresh descriptor nobody else owns.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: all-zero is a valid sockaddr_nl.
    let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    addr.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    addr.nl_groups = CN_IDX_PROC;
    // SAFETY: `addr` is a valid sockaddr_nl of the given size.
    let r = unsafe {
        libc::bind(
            fd.as_raw_fd(),
            (&raw const addr).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
        )
    };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    send(&fd, &subscribe(&PROC_CN_MCAST_LISTEN.to_ne_bytes()))?;
    // Linux ≥ 6.6 takes a `struct proc_input { op, event_type }` and then sends
    // only those events; older kernels drop a message of this length unread.
    let mut exec_only = [0u8; 8];
    exec_only[..4].copy_from_slice(&PROC_CN_MCAST_LISTEN.to_ne_bytes());
    exec_only[4..].copy_from_slice(&PROC_EVENT_EXEC.to_ne_bytes());
    send(&fd, &subscribe(&exec_only))?;
    Ok(fd)
}

/// A netlink message carrying a `cn_msg` to the proc connector.
fn subscribe(data: &[u8]) -> Vec<u8> {
    let len = NLMSG_HDRLEN + CN_MSG_HDRLEN + data.len();
    let mut m = Vec::with_capacity(len);
    m.extend_from_slice(&(len as u32).to_ne_bytes());
    m.extend_from_slice(&NLMSG_DONE.to_ne_bytes());
    m.extend_from_slice(&[0; 10]); // flags, seq, pid
    m.extend_from_slice(&CN_IDX_PROC.to_ne_bytes());
    m.extend_from_slice(&CN_VAL_PROC.to_ne_bytes());
    m.extend_from_slice(&[0; 8]); // seq, ack
    m.extend_from_slice(&(data.len() as u16).to_ne_bytes());
    m.extend_from_slice(&[0; 2]); // flags
    m.extend_from_slice(data);
    m
}

fn send(fd: &OwnedFd, msg: &[u8]) -> io::Result<()> {
    // SAFETY: `msg` is a valid buffer of `msg.len()` bytes.
    let n = unsafe { libc::send(fd.as_raw_fd(), msg.as_ptr().cast(), msg.len(), 0) };
    if n < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn run(fd: &OwnedFd, watched: &watch::Receiver<HashSet<u32>>, sink: &Sink) {
    let mut buf = [0u8; 4096];
    loop {
        // SAFETY: all-zero is a valid sockaddr_nl.
        let mut from: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        let mut from_len = std::mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t;
        // SAFETY: `buf` and `from` are valid for the sizes passed.
        let n = unsafe {
            libc::recvfrom(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0, (&raw mut from).cast::<libc::sockaddr>(), &mut from_len)
        };
        if n < 0 {
            let e = io::Error::last_os_error();
            match e.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::ENOBUFS) => {
                    if !watched.borrow().is_empty() && !sink.overrun() {
                        return;
                    }
                    continue;
                }
                _ => {
                    tracing::warn!("Process start events stopped ({e}); blocked apps are closed at the next scan");
                    return;
                }
            }
        }
        // only the kernel (port 0) sends proc events
        if from.nl_pid != 0 {
            continue;
        }
        for tgid in parse_execs(&buf[..n as usize]) {
            if watched.borrow().is_empty() {
                break;
            }
            let Some(uid) = real_uid(tgid) else { continue };
            if watched.borrow().contains(&uid) && !sink.wake(Wake::Exec(tgid)) {
                return;
            }
        }
    }
}

fn real_uid(pid: u32) -> Option<u32> {
    crate::app_scan::parse_real_uid(&std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?)
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_ne_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// Thread group ids of the exec events in one datagram (one or more netlink
/// messages, each padded to 4 bytes). Anything short or malformed ends the walk.
fn parse_execs(mut buf: &[u8]) -> impl Iterator<Item = u32> + '_ {
    std::iter::from_fn(move || {
        loop {
            let len = u32_at(buf, 0)? as usize;
            if len < NLMSG_HDRLEN || len > buf.len() {
                return None;
            }
            let msg = &buf[..len];
            buf = buf.get(len.next_multiple_of(4)..).unwrap_or(&[]);
            if u16_at(msg, 4) != Some(NLMSG_DONE) {
                continue;
            }
            if let Some(tgid) = exec_tgid(&msg[NLMSG_HDRLEN..]) {
                return Some(tgid);
            }
        }
    })
}

/// `cn_msg { id {idx, val}, seq, ack, len: u16, flags: u16, data }` holding a
/// `proc_event`; for exec the union is `{ process_pid, process_tgid }`.
fn exec_tgid(cn: &[u8]) -> Option<u32> {
    if u32_at(cn, 0)? != CN_IDX_PROC || u32_at(cn, 4)? != CN_VAL_PROC {
        return None;
    }
    let data_len = u16_at(cn, 16)? as usize;
    let ev = cn.get(CN_MSG_HDRLEN..CN_MSG_HDRLEN + data_len)?;
    if u32_at(ev, 0)? != PROC_EVENT_EXEC {
        return None;
    }
    u32_at(ev, PROC_EVENT_HDRLEN + 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROC_EVENT_FORK: u32 = 1;

    /// One netlink message as the kernel sends it: nlmsghdr + cn_msg + proc_event.
    fn event(idx: u32, what: u32, pid: u32, tgid: u32) -> Vec<u8> {
        let mut ev = Vec::new();
        ev.extend_from_slice(&what.to_ne_bytes());
        ev.extend_from_slice(&3u32.to_ne_bytes()); // cpu
        ev.extend_from_slice(&123_456_789u64.to_ne_bytes()); // timestamp_ns
        ev.extend_from_slice(&pid.to_ne_bytes());
        ev.extend_from_slice(&tgid.to_ne_bytes());
        ev.extend_from_slice(&[0; 16]); // rest of the union
        let mut m = subscribe(&ev);
        m[16..20].copy_from_slice(&idx.to_ne_bytes());
        m
    }

    fn execs(buf: &[u8]) -> Vec<u32> {
        parse_execs(buf).collect()
    }

    #[test]
    fn exec_events_yield_the_thread_group_id() {
        assert_eq!(execs(&event(CN_IDX_PROC, PROC_EVENT_EXEC, 4321, 4300)), vec![4300]);
    }

    #[test]
    fn other_events_and_other_connectors_are_ignored() {
        assert!(execs(&event(CN_IDX_PROC, PROC_EVENT_FORK, 10, 10)).is_empty());
        assert!(execs(&event(CN_IDX_PROC, 0, 10, 10)).is_empty()); // ack
        assert!(execs(&event(7, PROC_EVENT_EXEC, 10, 10)).is_empty()); // another connector
        let mut not_done = event(CN_IDX_PROC, PROC_EVENT_EXEC, 10, 10);
        not_done[4..6].copy_from_slice(&2u16.to_ne_bytes()); // NLMSG_ERROR
        assert!(execs(&not_done).is_empty());
    }

    #[test]
    fn several_messages_in_one_datagram() {
        let mut buf = event(CN_IDX_PROC, PROC_EVENT_EXEC, 1, 1);
        buf.extend(event(CN_IDX_PROC, PROC_EVENT_FORK, 2, 2));
        buf.extend(event(CN_IDX_PROC, PROC_EVENT_EXEC, 3, 3));
        assert_eq!(execs(&buf), vec![1, 3]);
    }

    #[test]
    fn short_and_garbage_buffers_yield_nothing() {
        let full = event(CN_IDX_PROC, PROC_EVENT_EXEC, 5, 5);
        // tgid ends at 16 + 20 + 24 bytes
        for cut in 0..NLMSG_HDRLEN + CN_MSG_HDRLEN + PROC_EVENT_HDRLEN + 8 {
            assert!(execs(&full[..cut]).is_empty(), "cut at {cut}");
        }
        // cn_msg.len shorter than the event
        let mut short_cn = full.clone();
        short_cn[NLMSG_HDRLEN + 16..NLMSG_HDRLEN + 18].copy_from_slice(&20u16.to_ne_bytes());
        assert!(execs(&short_cn).is_empty());
        // nlmsg_len of 0 or past the end ends the walk instead of looping
        for len in [0u32, 4, 10_000] {
            let mut bad = full.clone();
            bad[..4].copy_from_slice(&len.to_ne_bytes());
            assert!(execs(&bad).is_empty());
        }
        assert!(execs(&[0xff; 64]).is_empty());
    }

    #[test]
    fn a_burst_becomes_one_pass_after_the_delay() {
        let t0 = Instant::now();
        let mut b = ExecBatch::default();
        assert_eq!(b.due(), None);
        b.add(t0, Wake::Exec(10));
        b.add(t0 + Duration::from_millis(100), Wake::Exec(11));
        b.add(t0 + Duration::from_millis(140), Wake::Overrun);
        // later events don't push the pass back
        assert_eq!(b.due(), Some(t0 + BATCH_DELAY));
        assert_eq!(b.take(), HashSet::from([10, 11]));
        assert_eq!(b.due(), None);
        b.add(t0 + Duration::from_millis(400), Wake::Overrun);
        assert_eq!(b.due(), Some(t0 + Duration::from_millis(400) + BATCH_DELAY));
        assert!(b.take().is_empty());
    }

    /// Needs root on kernels before 6.6: `sudo <test-bin> --ignored live_`
    /// (`cargo test -p agent --no-run` prints the test binary's path).
    #[tokio::test]
    #[ignore]
    async fn live_exec_event_arrives() {
        // SAFETY: getuid has no memory effects.
        let uid = unsafe { libc::getuid() };
        let (_watch, watched) = watch::channel(HashSet::from([uid]));
        let mut events = listen(watched).expect("proc connector available");
        // not waited for until the end: the zombie keeps /proc/<pid>/status readable
        let mut child = std::process::Command::new("/bin/true").spawn().unwrap();
        let pid = child.id();
        let found = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(w) = events.rx.recv().await {
                if w == Wake::Exec(pid) {
                    return true;
                }
            }
            false
        })
        .await;
        let _ = child.wait();
        assert!(matches!(found, Ok(true)), "no exec event for pid {pid}: {found:?}");
    }
}

use anyhow::Result;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::RwLock;
use tokio::time::timeout;

const DNS_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a looked-up upstream resolver is reused before resolv.conf is read again.
/// A laptop that moves to another network then forwards to the new network's resolver
/// within this time, instead of to one that is no longer reachable.
const UPSTREAM_REFRESH: Duration = Duration::from_secs(30);

/// The upstream resolver, re-read from resolv.conf at most every `refresh`.
struct Upstream {
    refresh: Duration,
    read: fn() -> SocketAddr,
    cached: std::sync::Mutex<Option<(SocketAddr, std::time::Instant)>>,
}

impl Upstream {
    fn new(refresh: Duration, read: fn() -> SocketAddr) -> Self {
        Self { refresh, read, cached: std::sync::Mutex::new(None) }
    }

    fn get(&self) -> SocketAddr {
        let mut cached = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((addr, _)) = (*cached).filter(|(_, at)| at.elapsed() < self.refresh) {
            return addr;
        }
        // Two small file reads, at most once per `refresh`.
        let addr = (self.read)();
        match *cached {
            None => tracing::info!("DNS proxy upstream: {addr}"),
            Some((old, _)) if old != addr => tracing::info!("DNS proxy upstream changed: {old} -> {addr}"),
            _ => {}
        }
        *cached = Some((addr, std::time::Instant::now()));
        addr
    }
}

/// Handle to a running per-UID DNS proxy. Aborts listener tasks on drop.
pub struct ProxyHandle {
    port: u16,
    blocklist: Arc<RwLock<Vec<String>>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl ProxyHandle {
    /// The loopback port both the UDP and the TCP listener are bound to.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// True while both listeners are running. A listener only ends if its
    /// task panics or is aborted; transient socket errors are retried.
    pub fn is_alive(&self) -> bool {
        self.tasks.iter().all(|t| !t.is_finished())
    }

    /// Stop the listeners as if they had died, for tests of recovery.
    #[cfg(test)]
    pub fn kill(&self) {
        for task in &self.tasks {
            task.abort();
        }
    }

    /// Replace the blocklist without restarting the proxy.
    pub async fn update_blocklist(&self, domains: Vec<String>) {
        *self.blocklist.write().await = domains;
    }
}

impl Drop for ProxyHandle {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// How many kernel-chosen ports to try before giving up on finding one that is
/// free for both UDP and TCP.
const BIND_ATTEMPTS: usize = 16;

/// Pause after a socket error before the listener tries again, so an error that
/// repeats (out of file descriptors, say) doesn't spin the CPU or flood the log.
const SOCKET_ERROR_BACKOFF: Duration = Duration::from_secs(1);

/// Bind a UDP socket and a TCP listener on the same free loopback port.
///
/// The kernel picks the UDP port, so it never collides with another service
/// (systemd-resolved's LLMNR on 5355, say) or with another proxy. If the TCP
/// side of that port happens to be taken, another port is tried.
fn bind_pair() -> Result<(std::net::UdpSocket, std::net::TcpListener)> {
    bind_pair_with(|| std::net::UdpSocket::bind("127.0.0.1:0"))
}

/// `bind_pair` with the UDP bind supplied, so tests can make it fail.
fn bind_pair_with(
    mut bind_udp: impl FnMut() -> std::io::Result<std::net::UdpSocket>,
) -> Result<(std::net::UdpSocket, std::net::TcpListener)> {
    let mut last_err = None;
    for _ in 0..BIND_ATTEMPTS {
        let bound = bind_udp().and_then(|udp| {
            let port = udp.local_addr()?.port();
            let tcp = std::net::TcpListener::bind(("127.0.0.1", port))?;
            Ok((udp, tcp))
        });
        match bound {
            Ok(pair) => return Ok(pair),
            Err(e) => last_err = Some(e),
        }
    }
    Err(anyhow::anyhow!(
        "no loopback port free for both UDP and TCP after {BIND_ATTEMPTS} tries: {}",
        last_err.map(|e| e.to_string()).unwrap_or_default()
    ))
}

/// Spawn UDP + TCP DNS proxy listeners for a single managed UID.
///
/// Both sockets are bound before this returns, on a port the kernel picks:
/// an error here means no proxy is listening, so the caller must not redirect
/// the UID's DNS to it. The port is in the returned handle.
///
/// All DNS queries from that UID are redirected here by nftables. Blocked
/// domains get an NXDOMAIN response; everything else is forwarded to the
/// upstream resolver.
pub fn spawn(uid: u32, blocked_domains: Vec<String>) -> Result<ProxyHandle> {
    let (udp, tcp) = bind_pair()?;
    udp.set_nonblocking(true)?;
    tcp.set_nonblocking(true)?;
    let udp = Arc::new(UdpSocket::from_std(udp)?);
    let tcp = TcpListener::from_std(tcp)?;
    let port = udp.local_addr()?.port();
    tracing::info!("DNS proxy for UID {uid} listening on 127.0.0.1:{port} (UDP+TCP)");

    let upstream = Arc::new(Upstream::new(UPSTREAM_REFRESH, read_upstream_resolver));
    let blocklist = Arc::new(RwLock::new(blocked_domains));
    let mut tasks = Vec::new();

    let bl = blocklist.clone();
    let up = upstream.clone();
    tasks.push(tokio::spawn(run_udp(udp, bl, up)));

    let bl = blocklist.clone();
    tasks.push(tokio::spawn(run_tcp(tcp, bl, upstream)));

    Ok(ProxyHandle { port, blocklist, tasks })
}

async fn run_udp(
    socket: Arc<UdpSocket>,
    blocklist: Arc<RwLock<Vec<String>>>,
    upstream: Arc<Upstream>,
) {
    let mut buf = [0u8; 4096];
    loop {
        let (len, peer) = match socket.recv_from(&mut buf).await {
            Ok(received) => received,
            Err(e) => {
                tracing::warn!("DNS proxy UDP receive failed, retrying: {e}");
                tokio::time::sleep(SOCKET_ERROR_BACKOFF).await;
                continue;
            }
        };
        let query = buf[..len].to_vec();
        let blocked_snapshot = blocklist.read().await.clone();
        let sock = socket.clone();
        let upstream = upstream.clone();
        tokio::spawn(async move {
            if let Some(resp) = handle_query(&query, &blocked_snapshot, &upstream).await {
                let _ = sock.send_to(&resp, peer).await;
            }
        });
    }
}

async fn run_tcp(
    listener: TcpListener,
    blocklist: Arc<RwLock<Vec<String>>>,
    upstream: Arc<Upstream>,
) {
    loop {
        let (stream, _peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => {
                // EMFILE, ECONNABORTED and the like pass; stopping here would
                // leave the UID's DNS redirected to a dead port.
                tracing::warn!("DNS proxy TCP accept failed, retrying: {e}");
                tokio::time::sleep(SOCKET_ERROR_BACKOFF).await;
                continue;
            }
        };
        let bl = blocklist.clone();
        tokio::spawn(handle_tcp_connection(stream, bl, upstream.clone()));
    }
}

async fn handle_tcp_connection(
    mut stream: tokio::net::TcpStream,
    blocklist: Arc<RwLock<Vec<String>>>,
    upstream: Arc<Upstream>,
) {
    // DNS over TCP: each message is prefixed with a 2-byte big-endian length.
    loop {
        let mut len_buf = [0u8; 2];
        if stream.read_exact(&mut len_buf).await.is_err() {
            break;
        }
        let len = u16::from_be_bytes(len_buf) as usize;
        if len == 0 {
            break;
        }

        let mut query = vec![0u8; len];
        if stream.read_exact(&mut query).await.is_err() {
            break;
        }

        let blocked_snapshot = blocklist.read().await.clone();
        let resp = handle_query(&query, &blocked_snapshot, &upstream).await;

        match resp {
            Some(resp) => {
                let len_prefix = (resp.len() as u16).to_be_bytes();
                if stream.write_all(&len_prefix).await.is_err() {
                    break;
                }
                if stream.write_all(&resp).await.is_err() {
                    break;
                }
            }
            None => break,
        }
    }
}

async fn handle_query(
    query: &[u8],
    blocked: &[String],
    upstream: &Upstream,
) -> Option<Vec<u8>> {
    if query.len() < 12 {
        return None;
    }
    match parse_qname(query) {
        Some(ref qname) if is_blocked(qname, blocked) => {
            tracing::info!("DNS: blocked {qname}");
            Some(make_nxdomain(query))
        }
        _ => forward_udp(query, upstream.get()).await,
    }
}

async fn forward_udp(query: &[u8], upstream: SocketAddr) -> Option<Vec<u8>> {
    // Bind in the upstream's address family: an IPv4 socket can't reach an IPv6
    // resolver (resolved's uplink list often has one first).
    let local = if upstream.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
    let sock = UdpSocket::bind(local).await.ok()?;
    sock.connect(upstream).await.ok()?;

    timeout(DNS_TIMEOUT, sock.send(query)).await.ok()?.ok()?;

    let mut buf = vec![0u8; 4096];
    match timeout(DNS_TIMEOUT, sock.recv(&mut buf)).await {
        Ok(Ok(n)) => Some(buf[..n].to_vec()),
        _ => None,
    }
}

/// Extract the queried domain name from a DNS query packet, returned as a
/// lowercase dotted string (e.g. `"www.youtube.com"`).
pub fn parse_qname(query: &[u8]) -> Option<String> {
    if query.len() < 13 {
        return None;
    }
    let mut labels: Vec<String> = Vec::new();
    let mut pos = 12; // first byte after the 12-byte DNS header
    loop {
        let len = *query.get(pos)? as usize;
        if len == 0 {
            break;
        }
        // Compression pointers (0xC0 prefix) should not appear in client queries.
        if len & 0xC0 == 0xC0 {
            return None;
        }
        pos += 1;
        let label_bytes = query.get(pos..pos + len)?;
        labels.push(String::from_utf8_lossy(label_bytes).to_lowercase());
        pos += len;
    }
    if labels.is_empty() {
        None
    } else {
        Some(labels.join("."))
    }
}

/// UDP payload size advertised in the OPT record of our own NXDOMAIN replies
/// (the DNS flag day 2020 default).
const EDNS_UDP_SIZE: u16 = 1232;

/// Build an NXDOMAIN response to a DNS query.
///
/// The reply is the header plus the question, nothing else: records the query
/// carried after its question (an EDNS OPT record with a cookie, say) are not
/// copied, so the section counts match the bytes. If the query had an OPT
/// record, the reply gets a minimal one of its own (RFC 6891 §7), with the DO
/// bit copied (RFC 3225). RA is set: to the client this proxy is its
/// recursive resolver.
pub fn make_nxdomain(query: &[u8]) -> Vec<u8> {
    let Some(question_end) = question_end(query) else {
        // No readable question: answer with the header alone.
        let mut resp = query[..12.min(query.len())].to_vec();
        resp.resize(12, 0);
        set_nxdomain_header(&mut resp, query, 0, 0);
        return resp;
    };

    let opt = find_opt(query, question_end);
    let mut resp = query[..question_end].to_vec();
    set_nxdomain_header(&mut resp, query, 1, u16::from(opt.is_some()));
    if let Some(do_bit) = opt {
        resp.push(0); // root name
        resp.extend_from_slice(&41u16.to_be_bytes()); // TYPE = OPT
        resp.extend_from_slice(&EDNS_UDP_SIZE.to_be_bytes()); // CLASS = UDP size
        resp.extend_from_slice(&[0, 0]); // extended RCODE, version 0
        resp.extend_from_slice(&[if do_bit { 0x80 } else { 0 }, 0]); // DO + Z
        resp.extend_from_slice(&[0, 0]); // RDLENGTH = 0
    }
    resp
}

fn set_nxdomain_header(resp: &mut [u8], query: &[u8], qdcount: u16, arcount: u16) {
    let flags = query.get(2).copied().unwrap_or(0);
    // QR = 1; keep OPCODE and RD; clear AA and TC.
    resp[2] = 0x80 | (flags & 0x79);
    // RA = 1, Z/AD/CD = 0, RCODE = 3 (NXDOMAIN).
    resp[3] = 0x83;
    resp[4..6].copy_from_slice(&qdcount.to_be_bytes());
    resp[6..8].copy_from_slice(&[0, 0]); // ANCOUNT
    resp[8..10].copy_from_slice(&[0, 0]); // NSCOUNT
    resp[10..12].copy_from_slice(&arcount.to_be_bytes());
}

/// Offset just past the first question (QNAME, QTYPE, QCLASS), if the query
/// has one and it is complete.
fn question_end(query: &[u8]) -> Option<usize> {
    if query.len() < 12 || u16::from_be_bytes([query[4], query[5]]) == 0 {
        return None;
    }
    let end = skip_name(query, 12)? + 4;
    (end <= query.len()).then_some(end)
}

/// Offset just past the domain name starting at `pos`.
fn skip_name(msg: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        let len = *msg.get(pos)? as usize;
        match len {
            0 => return Some(pos + 1),
            l if l & 0xC0 == 0xC0 => return Some(pos + 2), // compression pointer
            l if l & 0xC0 != 0 => return None,             // reserved label type
            l => pos += 1 + l,
        }
    }
}

/// Look for an OPT record among the query's records after the question.
/// Returns its DO bit if there is one.
fn find_opt(query: &[u8], mut pos: usize) -> Option<bool> {
    let count = |i: usize| u16::from_be_bytes([query[i], query[i + 1]]) as usize;
    let records = count(6) + count(8) + count(10); // AN + NS + AR
    for _ in 0..records {
        pos = skip_name(query, pos)?;
        let fixed = query.get(pos..pos + 10)?;
        let rtype = u16::from_be_bytes([fixed[0], fixed[1]]);
        if rtype == 41 {
            return Some(fixed[6] & 0x80 != 0); // DO is the top bit of the TTL's flags
        }
        let rdlen = u16::from_be_bytes([fixed[8], fixed[9]]) as usize;
        pos += 10 + rdlen;
    }
    None
}

/// Return true if `qname` matches a blocked domain exactly or as a subdomain.
///
/// `youtube.com` in the blocklist blocks `youtube.com` and `www.youtube.com`
/// but not `fakeyoutube.com`.
pub fn is_blocked(qname: &str, blocked: &[String]) -> bool {
    let name = qname.trim_end_matches('.');
    blocked.iter().any(|b| {
        let b = b.trim_end_matches('.');
        name == b || name.ends_with(&format!(".{b}"))
    })
}

/// Where to look for the network's real nameservers, in order. With systemd-resolved
/// (Fedora, Ubuntu, ...) `/etc/resolv.conf` only lists the 127.0.0.53 stub, and the
/// upstream servers it uses (e.g. from DHCP) are in `/run/systemd/resolve/resolv.conf`.
const RESOLV_CONF_PATHS: &[&str] = &["/etc/resolv.conf", "/run/systemd/resolve/resolv.conf"];

/// First non-loopback `nameserver` in resolv.conf-formatted text.
///
/// Loopback addresses (e.g. 127.0.0.53 from systemd-resolved) are skipped:
/// forwarding through the local stub could interfere with nftables redirect
/// rules on some configurations.
fn first_upstream_nameserver(content: &str) -> Option<IpAddr> {
    content.lines().find_map(|line| {
        let addr = line.trim().strip_prefix("nameserver")?.split_whitespace().next()?;
        // Scoped IPv6 (fe80::1%eth0) can't be parsed into IpAddr; skip it.
        let addr: IpAddr = addr.parse().ok()?;
        (!addr.is_loopback()).then_some(addr)
    })
}

/// The network's nameserver (see `RESOLV_CONF_PATHS`), falling back to 8.8.8.8.
fn read_upstream_resolver() -> SocketAddr {
    for path in RESOLV_CONF_PATHS {
        let content = std::fs::read_to_string(path).unwrap_or_default();
        if let Some(addr) = first_upstream_nameserver(&content) {
            return SocketAddr::new(addr, 53);
        }
    }
    let fallback: SocketAddr = "8.8.8.8:53".parse().unwrap();
    // Logged at debug: this runs every UPSTREAM_REFRESH, and Upstream logs changes.
    tracing::debug!("No non-loopback nameserver in {RESOLV_CONF_PATHS:?}, using {fallback}");
    fallback
}

#[cfg(test)]
mod tests {
    use super::{
        bind_pair_with, first_upstream_nameserver, is_blocked, make_nxdomain, parse_qname, spawn,
        Upstream, BIND_ATTEMPTS,
    };
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicU16, Ordering};
    use std::time::Duration;

    /// The upstream is re-read once the refresh time has passed, and not before:
    /// after a network change the new resolver is picked up without a restart.
    #[test]
    fn upstream_is_cached_then_re_read() {
        static READS: AtomicU16 = AtomicU16::new(0);
        fn read() -> SocketAddr {
            let n = READS.fetch_add(1, Ordering::SeqCst);
            SocketAddr::from(([192, 168, 0, 1 + n as u8], 53))
        }
        let up = Upstream::new(Duration::from_millis(100), read);
        assert_eq!(up.get(), "192.168.0.1:53".parse().unwrap());
        assert_eq!(up.get(), "192.168.0.1:53".parse().unwrap(), "cached within refresh");
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(up.get(), "192.168.0.2:53".parse().unwrap(), "re-read after refresh");
        assert_eq!(READS.load(Ordering::SeqCst), 2);
    }

    /// The forwarder must reach an IPv6 upstream (resolved often lists one first).
    #[tokio::test]
    async fn forwards_to_an_ipv6_upstream() {
        let Ok(server) = tokio::net::UdpSocket::bind("[::1]:0").await else {
            return; // no IPv6 loopback on this machine
        };
        let upstream = server.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 512];
            let (n, from) = server.recv_from(&mut buf).await.unwrap();
            server.send_to(&buf[..n], from).await.unwrap();
        });
        let resp = super::forward_udp(b"ping", upstream).await;
        assert_eq!(resp.as_deref(), Some(&b"ping"[..]));
    }

    #[test]
    fn upstream_skips_the_resolved_stub() {
        let stub = "# managed by systemd-resolved\nnameserver 127.0.0.53\noptions edns0 trust-ad\nsearch home.arpa\n";
        assert_eq!(first_upstream_nameserver(stub), None);
        let uplink = "nameserver 192.168.50.15\nnameserver 192.168.50.15\nsearch home.arpa\n";
        assert_eq!(first_upstream_nameserver(uplink), Some("192.168.50.15".parse().unwrap()));
    }

    #[test]
    fn upstream_takes_the_first_usable_entry() {
        let conf = "nameserver ::1\nnameserver fe80::1%eth0\n  nameserver 2001:db8::53\nnameserver 10.0.0.1\n";
        assert_eq!(first_upstream_nameserver(conf), Some("2001:db8::53".parse().unwrap()));
        assert_eq!(first_upstream_nameserver(""), None);
    }

    /// Build a minimal DNS A-record query for the given dotted domain name.
    fn make_query(domain: &str) -> Vec<u8> {
        let mut pkt = vec![
            0xAB, 0xCD, // Transaction ID
            0x01, 0x00, // Flags: RD=1
            0x00, 0x01, // QDCOUNT = 1
            0x00, 0x00, // ANCOUNT = 0
            0x00, 0x00, // NSCOUNT = 0
            0x00, 0x00, // ARCOUNT = 0
        ];
        for label in domain.split('.') {
            pkt.push(label.len() as u8);
            pkt.extend_from_slice(label.as_bytes());
        }
        pkt.push(0x00); // end of QNAME
        pkt.extend_from_slice(&[0x00, 0x01]); // QTYPE = A
        pkt.extend_from_slice(&[0x00, 0x01]); // QCLASS = IN
        pkt
    }

    // --- parse_qname ---

    #[test]
    fn parse_qname_single_label() {
        let pkt = make_query("localhost");
        assert_eq!(parse_qname(&pkt), Some("localhost".to_string()));
    }

    #[test]
    fn parse_qname_two_labels() {
        let pkt = make_query("example.com");
        assert_eq!(parse_qname(&pkt), Some("example.com".to_string()));
    }

    #[test]
    fn parse_qname_subdomain() {
        let pkt = make_query("www.youtube.com");
        assert_eq!(parse_qname(&pkt), Some("www.youtube.com".to_string()));
    }

    #[test]
    fn parse_qname_uppercased_lowercased() {
        // make_query encodes label bytes as-is, so uppercase ASCII is preserved
        // in the wire format — parse_qname must lowercase them.
        let pkt = make_query("Example.COM");
        assert_eq!(parse_qname(&pkt), Some("example.com".to_string()));
    }

    #[test]
    fn parse_qname_too_short_returns_none() {
        assert_eq!(parse_qname(&[0u8; 5]), None);
    }

    #[test]
    fn parse_qname_truncated_label_returns_none() {
        let mut pkt = make_query("example.com");
        // Corrupt: set the first label length to 99 (longer than the packet)
        pkt[12] = 99;
        assert_eq!(parse_qname(&pkt), None);
    }

    // --- make_nxdomain ---

    #[test]
    fn make_nxdomain_preserves_transaction_id() {
        let query = make_query("example.com");
        let resp = make_nxdomain(&query);
        assert_eq!(&resp[0..2], &[0xAB, 0xCD]);
    }

    #[test]
    fn make_nxdomain_sets_qr_bit() {
        let query = make_query("example.com");
        let resp = make_nxdomain(&query);
        assert!(resp[2] & 0x80 != 0, "QR bit must be set");
    }

    #[test]
    fn make_nxdomain_sets_rcode_3() {
        let query = make_query("example.com");
        let resp = make_nxdomain(&query);
        assert_eq!(resp[3] & 0x0F, 3, "RCODE must be 3 (NXDOMAIN)");
    }

    #[test]
    fn make_nxdomain_zeroes_counts() {
        let query = make_query("example.com");
        let resp = make_nxdomain(&query);
        assert_eq!(&resp[6..12], &[0, 0, 0, 0, 0, 0], "answer/authority/additional must be zero");
    }

    #[test]
    fn make_nxdomain_preserves_question_section() {
        let query = make_query("example.com");
        let resp = make_nxdomain(&query);
        // Question section starts at byte 12; must be unchanged.
        assert_eq!(&resp[12..], &query[12..]);
    }

    // --- is_blocked ---

    #[test]
    fn is_blocked_exact_match() {
        assert!(is_blocked("youtube.com", &["youtube.com".to_string()]));
    }

    #[test]
    fn is_blocked_subdomain() {
        assert!(is_blocked("www.youtube.com", &["youtube.com".to_string()]));
        assert!(is_blocked("a.b.youtube.com", &["youtube.com".to_string()]));
    }

    #[test]
    fn is_blocked_sibling_domain_not_matched() {
        // "eviltube.com" must not match "youtube.com"
        assert!(!is_blocked("eviltube.com", &["youtube.com".to_string()]));
    }

    #[test]
    fn is_blocked_unrelated_domain() {
        assert!(!is_blocked("google.com", &["youtube.com".to_string()]));
    }

    #[test]
    fn is_blocked_trailing_dot_normalized() {
        assert!(is_blocked("youtube.com.", &["youtube.com".to_string()]));
        assert!(is_blocked("www.youtube.com.", &["youtube.com.".to_string()]));
    }

    #[test]
    fn is_blocked_empty_list() {
        assert!(!is_blocked("youtube.com", &[]));
    }

    #[test]
    fn is_blocked_multiple_domains_in_list() {
        let list = vec!["youtube.com".to_string(), "tiktok.com".to_string()];
        assert!(is_blocked("www.tiktok.com", &list));
        assert!(!is_blocked("google.com", &list));
    }

    // --- spawn ---

    /// `spawn` returns only once both listeners are bound, on one port, and the
    /// proxy answers there over UDP and TCP: nftables can redirect to it at once.
    #[tokio::test]
    async fn spawn_listens_on_udp_and_tcp_before_returning() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let handle = spawn(1000, vec!["tiktok.com".to_string()]).unwrap();
        let port = handle.port();
        assert_ne!(port, 0);

        // The port is held for both protocols.
        assert!(std::net::UdpSocket::bind(("127.0.0.1", port)).is_err());
        assert!(std::net::TcpListener::bind(("127.0.0.1", port)).is_err());

        let query = make_query("www.tiktok.com");

        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        udp.send_to(&query, ("127.0.0.1", port)).await.unwrap();
        let mut buf = [0u8; 512];
        let len = tokio::time::timeout(Duration::from_secs(2), udp.recv(&mut buf))
            .await
            .expect("UDP answer")
            .unwrap();
        assert_eq!(buf[3] & 0x0F, 3, "NXDOMAIN over UDP");
        assert_eq!(&buf[..2], &query[..2], "same transaction id");
        assert!(len >= 12);

        let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        tcp.write_all(&(query.len() as u16).to_be_bytes()).await.unwrap();
        tcp.write_all(&query).await.unwrap();
        let mut len_buf = [0u8; 2];
        tokio::time::timeout(Duration::from_secs(2), tcp.read_exact(&mut len_buf))
            .await
            .expect("TCP answer")
            .unwrap();
        let mut resp = vec![0u8; u16::from_be_bytes(len_buf) as usize];
        tcp.read_exact(&mut resp).await.unwrap();
        assert_eq!(resp[3] & 0x0F, 3, "NXDOMAIN over TCP");
    }

    /// Two proxies never share a port.
    #[tokio::test]
    async fn spawned_proxies_get_distinct_ports() {
        let a = spawn(1000, vec!["a.com".to_string()]).unwrap();
        let b = spawn(1001, vec!["b.com".to_string()]).unwrap();
        assert_ne!(a.port(), b.port());
    }

    // --- bind_pair (issue #46: TCP-only, UDP-only and total bind failure) ---

    fn udp_any() -> std::io::Result<std::net::UdpSocket> {
        std::net::UdpSocket::bind("127.0.0.1:0")
    }

    /// The TCP side of the first port is taken: another port is used.
    #[test]
    fn bind_pair_skips_a_port_whose_tcp_side_is_taken() {
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let taken_port = taken.local_addr().unwrap().port();
        let mut first = true;
        let (udp, tcp) = bind_pair_with(|| {
            if std::mem::take(&mut first) {
                std::net::UdpSocket::bind(("127.0.0.1", taken_port))
            } else {
                udp_any()
            }
        })
        .unwrap();
        let port = udp.local_addr().unwrap().port();
        assert_ne!(port, taken_port);
        assert_eq!(tcp.local_addr().unwrap().port(), port);
    }

    /// A UDP bind error is retried too.
    #[test]
    fn bind_pair_retries_a_failed_udp_bind() {
        let mut calls = 0;
        let (udp, tcp) = bind_pair_with(|| {
            calls += 1;
            if calls == 1 {
                Err(std::io::Error::from(std::io::ErrorKind::AddrInUse))
            } else {
                udp_any()
            }
        })
        .unwrap();
        assert_eq!(calls, 2);
        assert_eq!(udp.local_addr().unwrap().port(), tcp.local_addr().unwrap().port());
    }

    /// When no port works, the error reaches the caller after a bounded
    /// number of tries.
    #[test]
    fn bind_pair_gives_up_with_an_error() {
        let mut calls = 0;
        let err = bind_pair_with(|| {
            calls += 1;
            Err(std::io::Error::from(std::io::ErrorKind::AddrInUse))
        })
        .unwrap_err();
        assert_eq!(calls, BIND_ATTEMPTS);
        assert!(err.to_string().contains("no loopback port free"));
    }

    /// A proxy reports itself alive until its listeners stop.
    #[tokio::test]
    async fn proxy_is_alive_until_killed() {
        let handle = spawn(1000, vec!["a.com".to_string()]).unwrap();
        assert!(handle.is_alive());
        handle.kill();
        tokio::time::timeout(Duration::from_secs(2), async {
            while handle.is_alive() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("killed proxy stops");
    }

    // --- make_nxdomain with EDNS (issue #47) ---

    /// `make_query` plus an OPT record carrying an 8-byte client cookie, as
    /// dig sends by default; with `do_bit` the DO flag is set.
    fn make_edns_query(domain: &str, do_bit: bool) -> Vec<u8> {
        let mut q = make_query(domain);
        q[11] = 1; // ARCOUNT = 1
        q.push(0); // root name
        q.extend_from_slice(&[0x00, 0x29]); // TYPE = OPT
        q.extend_from_slice(&[0x04, 0xD0]); // UDP size 1232
        q.extend_from_slice(&[0, 0, if do_bit { 0x80 } else { 0 }, 0]); // TTL / flags
        q.extend_from_slice(&[0x00, 0x0C]); // RDLENGTH = 12
        q.extend_from_slice(&[0x00, 0x0A, 0x00, 0x08]); // COOKIE, length 8
        q.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        q
    }

    /// Length the header counts say the message has, walking every record.
    fn declared_len(msg: &[u8]) -> usize {
        let count = |i: usize| u16::from_be_bytes([msg[i], msg[i + 1]]) as usize;
        let mut pos = 12;
        for _ in 0..count(4) {
            pos = super::skip_name(msg, pos).unwrap() + 4;
        }
        for _ in 0..count(6) + count(8) + count(10) {
            pos = super::skip_name(msg, pos).unwrap();
            let rdlen = u16::from_be_bytes([msg[pos + 8], msg[pos + 9]]) as usize;
            pos += 10 + rdlen;
        }
        pos
    }

    #[test]
    fn nxdomain_to_edns_query_has_no_trailing_bytes() {
        let query = make_edns_query("tiktok.com", false);
        let resp = make_nxdomain(&query);
        assert_eq!(declared_len(&resp), resp.len(), "counts match the bytes");
        assert_eq!(resp[3] & 0x0F, 3, "NXDOMAIN");
        assert_eq!(&resp[4..6], &[0, 1], "one question");
        assert_eq!(&resp[10..12], &[0, 1], "one additional: our OPT");
        // Question copied, client cookie not.
        let qend = 12 + "\x06tiktok\x03com\x00".len() + 4;
        assert_eq!(&resp[12..qend], &query[12..qend]);
        assert_eq!(&resp[qend..], &[0, 0, 41, 0x04, 0xD0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn nxdomain_copies_the_do_bit() {
        let resp = make_nxdomain(&make_edns_query("tiktok.com", true));
        let opt = resp.len() - 11;
        assert_eq!(resp[opt + 7] & 0x80, 0x80);
    }

    #[test]
    fn nxdomain_to_plain_query_has_no_opt() {
        let query = make_query("tiktok.com");
        let resp = make_nxdomain(&query);
        assert_eq!(resp.len(), query.len());
        assert_eq!(declared_len(&resp), resp.len());
        assert_eq!(&resp[10..12], &[0, 0]);
    }

    #[test]
    fn nxdomain_sets_ra_and_keeps_rd() {
        let resp = make_nxdomain(&make_edns_query("tiktok.com", false));
        assert_eq!(resp[2] & 0x01, 0x01, "RD kept");
        assert_eq!(resp[2] & 0x06, 0, "AA and TC clear");
        assert_eq!(resp[3] & 0x80, 0x80, "RA set");
    }

    #[test]
    fn nxdomain_to_truncated_question_is_header_only() {
        let mut query = make_query("tiktok.com");
        query.truncate(query.len() - 2); // QCLASS cut off
        let resp = make_nxdomain(&query);
        assert_eq!(resp.len(), 12);
        assert_eq!(&resp[4..12], &[0; 8]);
        assert_eq!(resp[3] & 0x0F, 3);
    }

    /// End to end over UDP and TCP: an EDNS query for a blocked domain gets a
    /// well-formed NXDOMAIN.
    #[tokio::test]
    async fn proxy_answers_edns_query_with_well_formed_nxdomain() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let handle = spawn(1000, vec!["tiktok.com".to_string()]).unwrap();
        let port = handle.port();
        let query = make_edns_query("www.tiktok.com", false);

        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        udp.send_to(&query, ("127.0.0.1", port)).await.unwrap();
        let mut buf = [0u8; 512];
        let len = tokio::time::timeout(Duration::from_secs(2), udp.recv(&mut buf))
            .await
            .expect("UDP answer")
            .unwrap();
        assert_eq!(declared_len(&buf[..len]), len, "UDP reply well formed");
        assert_eq!(buf[3] & 0x0F, 3);

        let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        tcp.write_all(&(query.len() as u16).to_be_bytes()).await.unwrap();
        tcp.write_all(&query).await.unwrap();
        let mut len_buf = [0u8; 2];
        tcp.read_exact(&mut len_buf).await.unwrap();
        let mut resp = vec![0u8; u16::from_be_bytes(len_buf) as usize];
        tcp.read_exact(&mut resp).await.unwrap();
        assert_eq!(declared_len(&resp), resp.len(), "TCP reply well formed");
        assert_eq!(resp[3] & 0x0F, 3);
    }
}

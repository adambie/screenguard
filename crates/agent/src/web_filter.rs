use anyhow::Result;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::{dns_proxy, nftables};

/// How often `heal` may retry a UID whose proxy could not be started.
/// Dead proxies are replaced on the next `heal` regardless.
const RETRY_FAILED_EVERY: Duration = Duration::from_secs(60);

type Spawner = fn(u32, Vec<String>) -> Result<dns_proxy::ProxyHandle>;

/// Owns the per-UID DNS proxy tasks and the nftables ruleset.
///
/// Cleans up both on drop so the system returns to an unfiltered state
/// if the agent process exits. Systemd ExecStopPost provides a crash
/// fallback for nftables (proxy tasks die with the process automatically).
pub struct WebFilter {
    available: bool,
    /// uid → running proxy (which knows its own port)
    proxies: HashMap<u32, dns_proxy::ProxyHandle>,
    /// The last config given to `apply`, filtered UIDs only, for `heal`.
    wanted: Vec<(u32, Vec<String>)>,
    /// When `apply` last left a UID without a proxy, if it did.
    failed_at: Option<Instant>,
    spawn: Spawner,
}

impl WebFilter {
    pub fn new(available: bool) -> Self {
        Self {
            available,
            proxies: HashMap::new(),
            wanted: Vec::new(),
            failed_at: None,
            spawn: dns_proxy::spawn,
        }
    }

    /// Synchronise nftables rules and DNS proxy tasks with the given
    /// UID → blocklist mapping.
    ///
    /// Safe to call repeatedly; nftables is always rebuilt from scratch
    /// and proxy blocklists are hot-swapped without restarting.
    /// UIDs with an empty blocklist are treated as unfiltered and get no rules.
    ///
    /// A UID keeps its proxy, and so its port, for as long as it stays
    /// filtered and the proxy is alive; adding or removing other UIDs never
    /// moves it. New proxies are listening before nftables redirects to them,
    /// and proxies that are no longer needed stop only after the rules that
    /// pointed at them are gone.
    ///
    /// Failure policy: a UID whose proxy cannot be started gets no redirect
    /// rule, so it stays unfiltered with working DNS, never with DNS sent to
    /// a dead port. The other UIDs are filtered as usual, and an error naming
    /// the unfiltered UIDs is returned. `heal` retries them.
    pub async fn apply(&mut self, uid_configs: &[(u32, Vec<String>)]) -> Result<()> {
        if !self.available {
            return Ok(());
        }

        let synced = self.sync_proxies(uid_configs).await;

        // Rebuild nftables table (teardown_silent + load fresh config).
        let result = nftables::setup(&synced.uid_port_pairs);

        // Swap in the new set; proxies of UIDs no longer filtered, and dead
        // ones that were replaced, are dropped here, after the redirect to
        // them is gone.
        let removed = std::mem::replace(&mut self.proxies, synced.proxies);
        drop(removed);
        self.wanted = synced.wanted;
        self.failed_at = (!synced.failed.is_empty()).then(Instant::now);
        result?;

        if synced.uid_port_pairs.is_empty() {
            tracing::info!("Web filter: no active UIDs, nftables table cleared");
        } else {
            tracing::info!(
                "Web filter applied for {} UID(s): {:?}",
                synced.uid_port_pairs.len(),
                synced.uid_port_pairs
            );
        }

        if !synced.failed.is_empty() {
            anyhow::bail!(
                "DNS proxy could not start for UID(s) {:?}; they are unfiltered until it can",
                synced.failed
            );
        }
        Ok(())
    }

    /// Replace dead proxies and retry UIDs left unfiltered, by re-applying the
    /// last config. Cheap when nothing is wrong; meant for a periodic timer.
    pub async fn heal(&mut self) -> Result<()> {
        if !self.available || !self.needs_heal() {
            return Ok(());
        }
        tracing::warn!("Web filter: a DNS proxy is down or missing, re-applying");
        let wanted = self.wanted.clone();
        self.apply(&wanted).await
    }

    /// True when a proxy has died, or when a UID was left without a proxy
    /// and the retry interval has passed.
    fn needs_heal(&self) -> bool {
        if self.proxies.values().any(|p| !p.is_alive()) {
            return true;
        }
        self.failed_at
            .is_some_and(|at| at.elapsed() >= RETRY_FAILED_EVERY)
    }

    /// Bring the proxies in line with `uid_configs` without touching nftables.
    ///
    /// Live proxies are kept and get the new blocklist; new UIDs, and UIDs
    /// whose proxy died, get a fresh one. A UID whose proxy cannot be started
    /// is left out of the pairs and listed in `failed`. Proxies of UIDs no
    /// longer filtered, and dead ones, stay in `self.proxies` for the caller
    /// to drop.
    async fn sync_proxies(&mut self, uid_configs: &[(u32, Vec<String>)]) -> Synced {
        // Only manage UIDs that have at least one domain to block.
        let mut wanted: Vec<(u32, Vec<String>)> = uid_configs
            .iter()
            .filter(|(_, domains)| !domains.is_empty())
            .cloned()
            .collect();
        wanted.sort_by_key(|(uid, _)| *uid);
        wanted.dedup_by_key(|(uid, _)| *uid);

        let mut proxies = HashMap::new();
        let mut uid_port_pairs = Vec::new();
        let mut failed = Vec::new();
        for (uid, domains) in &wanted {
            let live = self.proxies.get(uid).is_some_and(|p| p.is_alive());
            let handle = if live {
                let handle = self.proxies.remove(uid).expect("checked above");
                handle.update_blocklist(domains.clone()).await;
                handle
            } else {
                if self.proxies.contains_key(uid) {
                    tracing::warn!("DNS proxy for UID {uid} died, starting a new one");
                }
                match (self.spawn)(*uid, domains.clone()) {
                    Ok(handle) => handle,
                    Err(e) => {
                        tracing::error!("DNS proxy for UID {uid} could not start: {e}");
                        failed.push(*uid);
                        continue;
                    }
                }
            };
            uid_port_pairs.push((*uid, handle.port()));
            proxies.insert(*uid, handle);
        }

        Synced {
            proxies,
            uid_port_pairs,
            failed,
            wanted,
        }
    }
}

/// The outcome of `WebFilter::sync_proxies`.
struct Synced {
    /// A live proxy for every UID in `uid_port_pairs`.
    proxies: HashMap<u32, dns_proxy::ProxyHandle>,
    /// (uid, port) for the UIDs to redirect, sorted by UID.
    uid_port_pairs: Vec<(u32, u16)>,
    /// UIDs that should be filtered but have no proxy.
    failed: Vec<u32>,
    /// The filtered part of the config, for `heal`.
    wanted: Vec<(u32, Vec<String>)>,
}

impl Drop for WebFilter {
    fn drop(&mut self) {
        if !self.available {
            return;
        }
        // Abort proxy tasks before clearing nftables so in-flight DNS queries
        // are not redirected to dead ports.
        self.proxies.clear();
        if let Err(e) = nftables::teardown() {
            tracing::warn!("Web filter teardown on drop: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn noop_when_unavailable() {
        let mut filter = WebFilter::new(false);
        // Must succeed without touching nft or binding any ports.
        filter
            .apply(&[(1000, vec!["youtube.com".to_string()])])
            .await
            .unwrap();
        assert!(filter.proxies.is_empty());
    }

    fn domains(d: &str) -> Vec<String> {
        vec![d.to_string()]
    }

    /// Run one sync and commit it, as `apply` does minus nftables.
    async fn sync(filter: &mut WebFilter, configs: &[(u32, Vec<String>)]) -> Vec<(u32, u16)> {
        let synced = filter.sync_proxies(configs).await;
        assert!(synced.failed.is_empty(), "failed: {:?}", synced.failed);
        filter.proxies = synced.proxies;
        synced.uid_port_pairs
    }

    fn port_of(pairs: &[(u32, u16)], uid: u32) -> u16 {
        pairs.iter().find(|(u, _)| *u == uid).unwrap().1
    }

    #[tokio::test]
    async fn empty_blocklist_skips_uid() {
        let mut filter = WebFilter::new(true);
        let pairs = sync(
            &mut filter,
            &[(1000, vec![]), (1001, domains("tiktok.com"))],
        )
        .await;
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].0, 1001);
        assert!(!filter.proxies.contains_key(&1000));
    }

    /// Issue #45: adding a lower UID used to shift every higher UID to the next
    /// port, racing the old proxy for the socket. Ports now stay put.
    #[tokio::test]
    async fn adding_a_lower_uid_keeps_existing_ports() {
        let mut filter = WebFilter::new(true);
        let before = sync(&mut filter, &[(1002, domains("tiktok.com"))]).await;
        let p1002 = port_of(&before, 1002);

        let after = sync(
            &mut filter,
            &[
                (1001, domains("youtube.com")),
                (1002, domains("tiktok.com")),
            ],
        )
        .await;
        assert_eq!(
            after.iter().map(|(u, _)| *u).collect::<Vec<_>>(),
            [1001, 1002]
        );
        assert_eq!(port_of(&after, 1002), p1002);
        assert_ne!(port_of(&after, 1001), p1002);

        // Removing the lower UID again leaves the other one where it was.
        let last = sync(
            &mut filter,
            &[(1001, vec![]), (1002, domains("tiktok.com"))],
        )
        .await;
        assert_eq!(last, [(1002, p1002)]);
        assert_eq!(filter.proxies.len(), 1);
    }

    /// Every reported port has a live listener on both protocols.
    #[tokio::test]
    async fn every_reported_port_is_listening() {
        let mut filter = WebFilter::new(true);
        let pairs = sync(
            &mut filter,
            &[
                (1000, domains("a.com")),
                (1001, domains("b.com")),
                (1002, domains("c.com")),
            ],
        )
        .await;
        for (_, port) in pairs {
            tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            assert!(std::net::UdpSocket::bind(("127.0.0.1", port)).is_err());
        }
    }

    /// Repeated identical configs reuse the same proxies.
    #[tokio::test]
    async fn repeated_apply_is_stable() {
        let mut filter = WebFilter::new(true);
        let cfg = [(1000, domains("a.com")), (1001, domains("b.com"))];
        let first = sync(&mut filter, &cfg).await;
        for _ in 0..3 {
            assert_eq!(sync(&mut filter, &cfg).await, first);
        }
    }

    /// Ports held by other services (LLMNR on 5355, say) are never handed out.
    #[tokio::test]
    async fn occupied_ports_are_not_used() {
        let held: Vec<std::net::UdpSocket> = (0..8)
            .filter_map(|_| std::net::UdpSocket::bind("127.0.0.1:0").ok())
            .collect();
        let held_ports: Vec<u16> = held
            .iter()
            .map(|s| s.local_addr().unwrap().port())
            .collect();

        let mut filter = WebFilter::new(true);
        let pairs = sync(
            &mut filter,
            &[(1000, domains("a.com")), (1001, domains("b.com"))],
        )
        .await;
        for (_, port) in pairs {
            assert!(!held_ports.contains(&port));
        }
    }

    /// Spawner that fails for UID 1001 only.
    fn spawn_fails_for_1001(uid: u32, d: Vec<String>) -> Result<dns_proxy::ProxyHandle> {
        if uid == 1001 {
            anyhow::bail!("injected bind failure");
        }
        dns_proxy::spawn(uid, d)
    }

    /// Issue #46: a UID whose proxy can't start gets no redirect, and the
    /// others are filtered as usual.
    #[tokio::test]
    async fn failed_proxy_skips_only_that_uid() {
        let mut filter = WebFilter::new(true);
        filter.spawn = spawn_fails_for_1001;
        let synced = filter
            .sync_proxies(&[
                (1000, domains("a.com")),
                (1001, domains("b.com")),
                (1002, domains("c.com")),
            ])
            .await;
        assert_eq!(synced.failed, [1001]);
        let uids: Vec<u32> = synced.uid_port_pairs.iter().map(|(u, _)| *u).collect();
        assert_eq!(uids, [1000, 1002]);
        assert!(!synced.proxies.contains_key(&1001));
        // The failed UID is still wanted, so heal can retry it.
        assert!(synced.wanted.iter().any(|(u, _)| *u == 1001));
    }

    /// A proxy that died is replaced on the next sync, on a working port.
    #[tokio::test]
    async fn dead_proxy_is_replaced() {
        let mut filter = WebFilter::new(true);
        let cfg = [(1000, domains("a.com")), (1001, domains("b.com"))];
        let before = sync(&mut filter, &cfg).await;

        filter.proxies[&1000].kill();
        tokio::time::timeout(Duration::from_secs(2), async {
            while filter.proxies[&1000].is_alive() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("killed proxy stops");
        assert!(filter.needs_heal());

        let after = sync(&mut filter, &cfg).await;
        assert_eq!(
            port_of(&after, 1001),
            port_of(&before, 1001),
            "live proxy kept"
        );
        let port = port_of(&after, 1000);
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();

        // The replacement still blocks the UID's domains: a.com → NXDOMAIN.
        let query = [
            &[0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0][..],
            b"\x01a\x03com\x00",
            &[0, 1, 0, 1],
        ]
        .concat();
        let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        udp.send_to(&query, ("127.0.0.1", port)).await.unwrap();
        let mut buf = [0u8; 512];
        tokio::time::timeout(Duration::from_secs(2), udp.recv(&mut buf))
            .await
            .expect("answer from replacement proxy")
            .unwrap();
        assert_eq!(buf[3] & 0x0F, 3, "NXDOMAIN");
        assert!(filter.proxies.values().all(|p| p.is_alive()));
        assert!(!filter.needs_heal());
    }

    /// A UID left unfiltered is retried only after the retry interval.
    #[tokio::test]
    async fn failed_uid_is_retried_after_interval() {
        let mut filter = WebFilter::new(true);
        assert!(!filter.needs_heal());
        filter.failed_at = Some(Instant::now());
        assert!(!filter.needs_heal());
        filter.failed_at = Some(Instant::now() - RETRY_FAILED_EVERY);
        assert!(filter.needs_heal());
    }
}

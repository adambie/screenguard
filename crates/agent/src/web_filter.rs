use anyhow::Result;
use std::collections::HashMap;

use crate::{dns_proxy, nftables};

/// Owns the per-UID DNS proxy tasks and the nftables ruleset.
///
/// Cleans up both on drop so the system returns to an unfiltered state
/// if the agent process exits. Systemd ExecStopPost provides a crash
/// fallback for nftables (proxy tasks die with the process automatically).
pub struct WebFilter {
    available: bool,
    /// uid → running proxy (which knows its own port)
    proxies: HashMap<u32, dns_proxy::ProxyHandle>,
}

impl WebFilter {
    pub fn new(available: bool) -> Self {
        Self {
            available,
            proxies: HashMap::new(),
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
    /// filtered; adding or removing other UIDs never moves it. New proxies
    /// are listening before nftables redirects to them, and proxies that are
    /// no longer needed stop only after the rules that pointed at them are gone.
    pub async fn apply(&mut self, uid_configs: &[(u32, Vec<String>)]) -> Result<()> {
        if !self.available {
            return Ok(());
        }

        let (next, uid_port_pairs) = self.sync_proxies(uid_configs).await?;

        // Rebuild nftables table (teardown_silent + load fresh config).
        let result = nftables::setup(&uid_port_pairs);

        // Swap in the new set; proxies of UIDs no longer filtered are dropped
        // (their tasks aborted) here, after the redirect to them is gone.
        let removed = std::mem::replace(&mut self.proxies, next);
        drop(removed);
        result?;

        if uid_port_pairs.is_empty() {
            tracing::info!("Web filter: no active UIDs, nftables table cleared");
        } else {
            tracing::info!(
                "Web filter applied for {} UID(s): {:?}",
                uid_port_pairs.len(),
                uid_port_pairs
            );
        }

        Ok(())
    }

    /// Bring the proxies in line with `uid_configs` without touching nftables.
    ///
    /// Returns the proxies for every filtered UID, plus their (uid, port)
    /// pairs sorted by UID. Proxies of UIDs no longer filtered are left in
    /// `self.proxies` for the caller to drop. If a new proxy cannot be
    /// started, nothing changes: the existing proxies stay where they were
    /// and keep serving the rules that point at them.
    async fn sync_proxies(
        &mut self,
        uid_configs: &[(u32, Vec<String>)],
    ) -> Result<(HashMap<u32, dns_proxy::ProxyHandle>, Vec<(u32, u16)>)> {
        // Only manage UIDs that have at least one domain to block.
        let mut active: Vec<(u32, &Vec<String>)> = uid_configs
            .iter()
            .filter(|(_, domains)| !domains.is_empty())
            .map(|(uid, domains)| (*uid, domains))
            .collect();
        active.sort_by_key(|(uid, _)| *uid);
        active.dedup_by_key(|(uid, _)| *uid);

        // Start proxies for new UIDs first, so a failure leaves everything as it was.
        let mut spawned: HashMap<u32, dns_proxy::ProxyHandle> = HashMap::new();
        for (uid, domains) in &active {
            if !self.proxies.contains_key(uid) {
                spawned.insert(*uid, dns_proxy::spawn(*uid, (*domains).clone())?);
            }
        }

        // Existing UIDs keep their proxy and port; only the blocklist changes.
        let mut next = spawned;
        for (uid, domains) in &active {
            if let Some(handle) = self.proxies.remove(uid) {
                handle.update_blocklist((*domains).clone()).await;
                next.insert(*uid, handle);
            }
        }

        let uid_port_pairs = active
            .iter()
            .map(|(uid, _)| (*uid, next[uid].port()))
            .collect();
        Ok((next, uid_port_pairs))
    }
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
        let (next, pairs) = filter.sync_proxies(configs).await.unwrap();
        filter.proxies = next;
        pairs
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
}

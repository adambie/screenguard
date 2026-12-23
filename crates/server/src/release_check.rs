use std::sync::Arc;
use tokio::sync::RwLock;
use tokio::time::{interval, Duration};

pub type LatestRelease = Arc<RwLock<Option<String>>>;

/// The version this server was built as. Releases give the server, the agent and
/// the web UI one number (the git tag).
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Whether a release newer than `server` exists. An unknown or unreadable
/// version counts as no: a server that can't reach GitHub stays quiet.
pub fn server_outdated(server: &str, latest: Option<&str>) -> bool {
    matches!((parse_semver(server), latest.and_then(parse_semver)), (Some(s), Some(l)) if s < l)
}

pub fn parse_semver(v: &str) -> Option<(u32, u32, u32)> {
    let mut p = v.split('.');
    Some((p.next()?.parse().ok()?, p.next()?.parse().ok()?, p.next()?.parse().ok()?))
}

pub fn is_older(agent: &str, latest: &str) -> bool {
    match (parse_semver(agent), parse_semver(latest)) {
        (Some(a), Some(l)) => a < l,
        _ => agent != latest,
    }
}

/// Fetch the highest `v<major>.<minor>.<patch>` release from GitHub, ignoring
/// mobile/other tags so that `mobile0.0.x` releases don't appear as "latest".
async fn fetch_latest(repo: &str) -> Option<String> {
    let url = format!("https://api.github.com/repos/{repo}/releases?per_page=50");
    let client = reqwest::Client::builder()
        .user_agent("screenguard-server/release-check")
        .timeout(Duration::from_secs(10))
        .build()
        .ok()?;
    let releases: Vec<serde_json::Value> = client
        .get(&url)
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()?;
    releases
        .iter()
        .filter_map(|r| r["tag_name"].as_str())
        .filter(|t| t.starts_with('v'))
        .filter_map(|t| {
            let v = t.trim_start_matches('v');
            let parsed = parse_semver(v)?;
            Some((parsed, v.to_string()))
        })
        .max_by_key(|(v, _)| *v)
        .map(|(_, v)| v)
}

/// Spawn a background task that refreshes the cached latest release every hour.
/// The first fetch happens immediately.
pub fn spawn_updater(repo: &'static str, cache: LatestRelease) {
    tokio::spawn(async move {
        let mut ticker = interval(Duration::from_secs(3600));
        loop {
            ticker.tick().await;
            match fetch_latest(repo).await {
                Some(v) => {
                    tracing::info!("Latest release on GitHub: v{v}");
                    if server_outdated(SERVER_VERSION, Some(&v)) {
                        tracing::warn!(
                            "This server (v{SERVER_VERSION}) is older than v{v}: update it. \
                             Automatic agent updates on other computers wait until then"
                        );
                    }
                    *cache.write().await = Some(v);
                }
                None => tracing::warn!("Could not fetch latest release from GitHub"),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outdated_only_when_a_newer_release_is_known() {
        assert!(server_outdated("0.10.35", Some("0.10.36")));
        assert!(server_outdated("0.10.35", Some("0.11.0")));
        assert!(server_outdated("0.9.9", Some("0.10.0")), "compared as numbers, not text");
        assert!(!server_outdated("0.10.35", Some("0.10.35")));
        assert!(!server_outdated("0.10.36", Some("0.10.35")), "a build ahead of the release");
        assert!(!server_outdated("0.10.35", None));
        assert!(!server_outdated("0.10.35", Some("nightly")));
    }
}

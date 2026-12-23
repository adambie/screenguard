//! Optional agent auto-update (#60). With the `auto_update_agents` setting on, an
//! agent older than the latest release is sent the same `update_agent` message the
//! web UI's Update button sends: when it connects, and in a pass over the connected
//! agents every few minutes (which also picks up a release found by the hourly
//! GitHub check, see `release_check`).
//!
//! An agent is asked once per release *and version it runs*, and asked the same
//! again only after `RETRY_AFTER`. One that comes back still reporting the same
//! old version (the update failed or was rolled back, or a release was tagged
//! without bumping the agent's version) would otherwise be told to update, and
//! restart, on every reconnect; agents older than 0.8.0, which don't know the
//! message, would get it on every reconnect for nothing. An agent that comes back
//! on a different version (updated by hand, say) is asked again at once.
//!
//! The attempts are kept in the database (`agent_update_attempts`): on a machine
//! running both server and agent, the agent's update restarts the server too, and
//! a record kept in memory would be forgotten each round.
//!
//! While the server itself is older than the latest release, agents are not
//! asked (the installer only installs the latest one, which would put them ahead
//! of their server); they are once it is updated. The exception is the agent on
//! the server's own computer, whose update is what updates the server.
//!
//! Old agents are unaffected: the message has existed since 0.8.0, and older
//! agents log it as unknown and carry on.

use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

use crate::db::{self, UpdateAttempt};
use crate::release_check::{is_older, server_outdated, SERVER_VERSION};
use crate::state::{AppState, DEFAULT_TENANT};

/// How often the connected agents are checked.
const SWEEP_INTERVAL: Duration = Duration::from_secs(300);

/// After this long the same release is offered to the same version again (a
/// download that failed for a moment gets another chance; a broken release is
/// retried at most once a day).
pub const RETRY_AFTER_SECS: i64 = 24 * 3600;

/// Whether an agent reporting `agent_version` should be sent the update to
/// `latest` at `now` (unix seconds), given auto-update's last attempt on it.
pub fn should_update(
    enabled: bool,
    agent_version: Option<&str>,
    latest: Option<&str>,
    last_attempt: Option<&UpdateAttempt>,
    now: i64,
) -> bool {
    let (true, Some(agent), Some(latest)) = (enabled, agent_version, latest) else {
        return false;
    };
    if agent.is_empty() || !is_older(agent, latest) {
        return false;
    }
    let asked_recently = last_attempt.is_some_and(|a| {
        a.release == latest && a.agent_version == agent && now - a.attempted_at < RETRY_AFTER_SECS
    });
    !asked_recently
}

async fn on_server_machine(state: &AppState, agent_id: Uuid) -> bool {
    matches!(db::get_agent_by_id(&state.db, agent_id).await,
        Ok(Some(agent)) if state.updates_server(&agent.machine_id))
}

/// Sends the update to one connected agent if `should_update` says so. Returns
/// whether it was sent.
pub async fn maybe_update_agent(
    state: &AppState,
    tenant_id: &str,
    agent_id: Uuid,
    agent_version: Option<&str>,
) -> bool {
    let enabled = match db::get_auto_update_agents(&state.db).await {
        Ok(on) => on,
        Err(e) => {
            tracing::warn!("Auto-update: cannot read the setting: {e:#}");
            return false;
        }
    };
    if !enabled {
        return false;
    }
    let Some(latest) = state.latest_agent_release.read().await.clone() else {
        return false;
    };
    // Nothing is recorded while held back: the agent is asked as soon as the
    // server is current.
    if server_outdated(SERVER_VERSION, Some(&latest)) && !on_server_machine(state, agent_id).await {
        return false;
    }
    let last = match db::get_update_attempt(&state.db, agent_id).await {
        Ok(a) => a,
        Err(e) => {
            tracing::warn!("Auto-update: cannot read the last attempt for agent {agent_id}: {e:#}");
            return false;
        }
    };
    let now = chrono::Utc::now().timestamp();
    if !should_update(enabled, agent_version, Some(&latest), last.as_ref(), now) {
        return false;
    }
    use common::messages::{UpdateAgent, MSG_UPDATE_AGENT};
    use common::protocol::WssMessage;
    let msg = match WssMessage::new(MSG_UPDATE_AGENT, &UpdateAgent {}) {
        Ok(m) => m,
        Err(e) => {
            tracing::error!("Auto-update: cannot build the message: {e}");
            return false;
        }
    };
    // Recorded first: if it can't be recorded, don't ask (asking unrecorded could
    // repeat on every reconnect).
    let attempt = UpdateAttempt {
        release: latest.clone(),
        agent_version: agent_version.unwrap_or_default().to_string(),
        attempted_at: now,
    };
    if let Err(e) = db::record_update_attempt(&state.db, agent_id, &attempt).await {
        tracing::warn!("Auto-update: cannot record the attempt for agent {agent_id}: {e:#}");
        return false;
    }
    state.send_to_agent_id(tenant_id, agent_id, msg).await;
    tracing::info!(
        "Auto-update: asked agent {agent_id} to update from {} to {latest}",
        agent_version.unwrap_or("?")
    );
    true
}

/// One pass over the connected agents.
pub async fn sweep(state: &AppState) {
    let agent_ids: Vec<Uuid> = {
        let online = state.online.read().await;
        online
            .iter()
            .filter(|((tenant, _), _)| tenant == DEFAULT_TENANT)
            .map(|(_, h)| h.agent_id)
            .collect()
    };
    for agent_id in agent_ids {
        let version = match db::get_agent_by_id(&state.db, agent_id).await {
            Ok(Some(agent)) => agent.agent_version,
            _ => continue,
        };
        maybe_update_agent(state, DEFAULT_TENANT, agent_id, version.as_deref()).await;
    }
}

/// Runs `sweep` every `SWEEP_INTERVAL`.
pub fn spawn(state: Arc<AppState>) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(SWEEP_INTERVAL);
        ticker.tick().await; // the first tick is immediate: connects are handled on their own
        loop {
            ticker.tick().await;
            sweep(&state).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AgentHandle;
    use common::messages::MSG_UPDATE_AGENT;
    use tokio::sync::mpsc;

    const NOW: i64 = 1_800_000_000;

    fn attempt(rel: &str, ver: &str, at: i64) -> UpdateAttempt {
        UpdateAttempt { release: rel.into(), agent_version: ver.into(), attempted_at: at }
    }

    #[test]
    fn updates_only_older_agents_when_enabled() {
        assert!(should_update(true, Some("0.10.30"), Some("0.10.31"), None, NOW));
        assert!(!should_update(false, Some("0.10.30"), Some("0.10.31"), None, NOW));
        assert!(!should_update(true, Some("0.10.31"), Some("0.10.31"), None, NOW));
        assert!(!should_update(true, Some("0.10.32"), Some("0.10.31"), None, NOW));
    }

    #[test]
    fn needs_both_versions() {
        assert!(!should_update(true, None, Some("0.10.31"), None, NOW));
        assert!(!should_update(true, Some(""), Some("0.10.31"), None, NOW));
        assert!(!should_update(true, Some("0.10.30"), None, None, NOW));
    }

    #[test]
    fn the_same_release_and_version_waits_a_day() {
        let last = attempt("0.10.31", "0.10.30", NOW - 60);
        assert!(!should_update(true, Some("0.10.30"), Some("0.10.31"), Some(&last), NOW));
        let last = attempt("0.10.31", "0.10.30", NOW - RETRY_AFTER_SECS + 1);
        assert!(!should_update(true, Some("0.10.30"), Some("0.10.31"), Some(&last), NOW));
        let last = attempt("0.10.31", "0.10.30", NOW - RETRY_AFTER_SECS);
        assert!(should_update(true, Some("0.10.30"), Some("0.10.31"), Some(&last), NOW));
    }

    #[test]
    fn a_new_release_or_another_version_is_asked_at_once() {
        let last = attempt("0.10.31", "0.10.30", NOW - 60);
        assert!(should_update(true, Some("0.10.30"), Some("0.10.32"), Some(&last), NOW));
        // came back on another version, still older (updated by hand)
        assert!(should_update(true, Some("0.10.29"), Some("0.10.31"), Some(&last), NOW));
    }

    async fn connected_agent(state: &AppState) -> (Uuid, mpsc::Receiver<common::protocol::WssMessage>) {
        let agent_id = db::upsert_agent_pending(&state.db, "m1", "host", "UTC", "0.10.30")
            .await
            .unwrap()
            .id;
        let (tx, rx) = mpsc::channel(8);
        state
            .add_online(DEFAULT_TENANT, "m1".into(), AgentHandle { agent_id, outbound_tx: tx, conn_id: Uuid::new_v4() })
            .await;
        (agent_id, rx)
    }

    #[tokio::test]
    async fn sends_the_update_once_while_enabled() {
        let state = AppState::new(db::open_in_memory().await, "secret".into(), 1);
        *state.latest_agent_release.write().await = Some("0.10.31".into());
        let (agent_id, mut rx) = connected_agent(&state).await;

        // off: nothing
        assert!(!maybe_update_agent(&state, DEFAULT_TENANT, agent_id, Some("0.10.30")).await);
        assert!(rx.try_recv().is_err());

        db::set_auto_update_agents(&state.db, true).await.unwrap();
        assert!(maybe_update_agent(&state, DEFAULT_TENANT, agent_id, Some("0.10.30")).await);
        assert_eq!(rx.try_recv().unwrap().msg_type, MSG_UPDATE_AGENT);
        let recorded = db::get_update_attempt(&state.db, agent_id).await.unwrap().unwrap();
        assert_eq!((recorded.release.as_str(), recorded.agent_version.as_str()), ("0.10.31", "0.10.30"));

        // the same agent, same release: not again (e.g. it came back still old)
        assert!(!maybe_update_agent(&state, DEFAULT_TENANT, agent_id, Some("0.10.30")).await);
        assert!(rx.try_recv().is_err());
        // back on another old version: one more attempt
        assert!(maybe_update_agent(&state, DEFAULT_TENANT, agent_id, Some("0.10.29")).await);
        assert_eq!(rx.try_recv().unwrap().msg_type, MSG_UPDATE_AGENT);
    }

    /// A server restart (new state, same database) must not ask again: on a
    /// machine running both, the agent's update restarts the server.
    #[tokio::test]
    async fn a_server_restart_remembers_the_attempt() {
        let pool = db::open_in_memory().await;
        db::set_auto_update_agents(&pool, true).await.unwrap();
        let state = AppState::new(pool.clone(), "secret".into(), 1);
        *state.latest_agent_release.write().await = Some("0.10.31".into());
        let (agent_id, mut rx) = connected_agent(&state).await;
        assert!(maybe_update_agent(&state, DEFAULT_TENANT, agent_id, Some("0.10.30")).await);
        assert!(rx.try_recv().is_ok());

        let restarted = AppState::new(pool, "secret".into(), 1);
        *restarted.latest_agent_release.write().await = Some("0.10.31".into());
        let (tx, mut rx) = mpsc::channel(8);
        restarted
            .add_online(DEFAULT_TENANT, "m1".into(), AgentHandle { agent_id, outbound_tx: tx, conn_id: Uuid::new_v4() })
            .await;
        assert!(!maybe_update_agent(&restarted, DEFAULT_TENANT, agent_id, Some("0.10.30")).await);
        sweep(&restarted).await;
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn sweep_uses_the_version_the_agent_reported() {
        let state = AppState::new(db::open_in_memory().await, "secret".into(), 1);
        db::set_auto_update_agents(&state.db, true).await.unwrap();
        let (_agent_id, mut rx) = connected_agent(&state).await;

        // no release known yet: nothing to compare with
        sweep(&state).await;
        assert!(rx.try_recv().is_err());

        // the hourly check finds a release: the next pass updates the agent
        *state.latest_agent_release.write().await = Some("0.10.31".into());
        sweep(&state).await;
        assert_eq!(rx.try_recv().unwrap().msg_type, MSG_UPDATE_AGENT);
    }

    /// The latest release is newer than this server, or is this server's own.
    async fn latest(state: &AppState, release: &str) {
        *state.latest_agent_release.write().await = Some(release.into());
    }

    #[tokio::test]
    async fn an_outdated_server_holds_agents_back_until_it_is_updated() {
        let state = AppState::new(db::open_in_memory().await, "secret".into(), 1);
        db::set_auto_update_agents(&state.db, true).await.unwrap();
        let (agent_id, mut rx) = connected_agent(&state).await;

        latest(&state, "999.0.0").await;
        assert!(!maybe_update_agent(&state, DEFAULT_TENANT, agent_id, Some("0.10.30")).await);
        sweep(&state).await;
        assert!(rx.try_recv().is_err());
        assert!(db::get_update_attempt(&state.db, agent_id).await.unwrap().is_none());

        // the server has been updated: the next pass asks the agent
        latest(&state, SERVER_VERSION).await;
        sweep(&state).await;
        assert_eq!(rx.try_recv().unwrap().msg_type, MSG_UPDATE_AGENT);
    }

    #[tokio::test]
    async fn the_agent_on_the_servers_computer_is_not_held_back() {
        let state = AppState::new(db::open_in_memory().await, "secret".into(), 1);
        db::set_auto_update_agents(&state.db, true).await.unwrap();
        latest(&state, "999.0.0").await;
        let (agent_id, mut rx) = connected_agent(&state).await;

        // this agent's computer is the server's
        state.server_machine_id.set("m1".into()).unwrap();
        assert!(maybe_update_agent(&state, DEFAULT_TENANT, agent_id, Some("0.10.30")).await);
        assert_eq!(rx.try_recv().unwrap().msg_type, MSG_UPDATE_AGENT);

        // the same agent with the server elsewhere: held back
        let elsewhere = AppState::new(state.db.clone(), "secret".into(), 1);
        elsewhere.server_machine_id.set("another".into()).unwrap();
        latest(&elsewhere, "999.0.0").await;
        assert!(!maybe_update_agent(&elsewhere, DEFAULT_TENANT, agent_id, Some("0.10.29")).await);
    }

    #[tokio::test]
    async fn deleting_an_agent_deletes_its_attempt() {
        let state = AppState::new(db::open_in_memory().await, "secret".into(), 1);
        let (agent_id, _rx) = connected_agent(&state).await;
        db::record_update_attempt(&state.db, agent_id, &attempt("0.10.31", "0.10.30", NOW)).await.unwrap();
        db::delete_agent(&state.db, agent_id).await.unwrap();
        assert!(db::get_update_attempt(&state.db, agent_id).await.unwrap().is_none());
    }
}

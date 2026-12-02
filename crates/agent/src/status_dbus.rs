use anyhow::Result;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;
use zbus::{interface, Connection};

struct PerUid {
    remaining_seconds: i64,
    enforce: String,
    updated_at: u64,
    language: String,
    /// False only when today has neither a daily limit nor a schedule window
    /// capping the session, i.e. `remaining_seconds` is a placeholder, not a countdown.
    limited: bool,
}

/// (display name, not allowed today, remaining_seconds) of one limited app group.
type AppGroup = (String, bool, u64);

struct Shared {
    per_uid: HashMap<u32, PerUid>,
    app_groups: HashMap<u32, Vec<AppGroup>>,
    /// Unix seconds of the last `set_app_groups`; 0 = never.
    app_groups_at: u64,
    server_url: String,
}

struct AgentIface {
    shared: Arc<Mutex<Shared>>,
}

#[interface(name = "org.screenguard.Agent1")]
impl AgentIface {
    /// Returns (remaining_seconds, enforce, updated_at, server_url, language) for the given UID.
    async fn status(&self, uid: u32) -> (i64, String, u64, String, String) {
        let s = self.shared.lock().await;
        let server_url = s.server_url.clone();
        match s.per_uid.get(&uid) {
            Some(u) => (u.remaining_seconds, u.enforce.clone(), u.updated_at, server_url, u.language.clone()),
            None => (0i64, "allow".into(), 0u64, server_url, "en".into()),
        }
    }

    /// Like `status`, plus whether a limit applies today. Separate method so trays
    /// built against the old `Status` signature keep working across upgrades.
    async fn status2(&self, uid: u32) -> (i64, String, u64, String, String, bool) {
        let s = self.shared.lock().await;
        let server_url = s.server_url.clone();
        match s.per_uid.get(&uid) {
            Some(u) => (
                u.remaining_seconds,
                u.enforce.clone(),
                u.updated_at,
                server_url,
                u.language.clone(),
                u.limited,
            ),
            None => (0i64, "allow".into(), 0u64, server_url, "en".into(), true),
        }
    }

    /// Returns (updated_at, groups) with one (name, blocked, remaining_seconds)
    /// per app group that has a limit today: name in the child's language,
    /// blocked = not allowed at all today. Empty for unknown UIDs; updated_at
    /// stays 0 while app tracking is off.
    async fn app_groups(&self, uid: u32) -> (u64, Vec<AppGroup>) {
        let s = self.shared.lock().await;
        (s.app_groups_at, s.app_groups.get(&uid).cloned().unwrap_or_default())
    }
}

pub struct Handle {
    shared: Arc<Mutex<Shared>>,
    _conn: Connection,
}

impl Handle {
    pub async fn update_uid(
        &self,
        uid: u32,
        remaining_seconds: i64,
        enforce: &str,
        language: &str,
        limited: bool,
    ) {
        let now = unix_now();
        let mut s = self.shared.lock().await;
        s.per_uid.insert(uid, PerUid {
            remaining_seconds,
            enforce: enforce.to_string(),
            updated_at: now,
            language: language.to_string(),
            limited,
        });
    }

    /// Replaces the published app group status of every user.
    pub async fn set_app_groups(&self, status: &HashMap<u32, Vec<crate::app_limits::GroupStatus>>) {
        let groups = status
            .iter()
            .map(|(uid, groups)| {
                let list = groups
                    .iter()
                    .map(|g| (g.name.clone(), g.blocked(), g.remaining_seconds.max(0) as u64))
                    .collect();
                (*uid, list)
            })
            .collect();
        let mut s = self.shared.lock().await;
        s.app_groups = groups;
        s.app_groups_at = unix_now();
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub async fn start(server_url: String) -> Result<Handle> {
    let shared = Arc::new(Mutex::new(Shared {
        per_uid: HashMap::new(),
        app_groups: HashMap::new(),
        app_groups_at: 0,
        server_url,
    }));

    let conn = Connection::system().await?;
    conn.request_name("org.screenguard.Agent").await?;
    conn.object_server()
        .at("/org/screenguard/Agent", AgentIface { shared: shared.clone() })
        .await?;

    Ok(Handle { shared, _conn: conn })
}

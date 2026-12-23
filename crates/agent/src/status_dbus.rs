use anyhow::Result;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;
use common::child_usage::{AppUsageView, ChildUsage, GroupUsageView, TotalUsage};
use zbus::{interface, Connection};

struct PerUid {
    remaining_seconds: i64,
    enforce: String,
    updated_at: u64,
    language: String,
    /// False only when today has neither a daily limit nor a schedule window
    /// capping the session, i.e. `remaining_seconds` is a placeholder, not a countdown.
    limited: bool,
    /// Today's total for the dashboard (#48).
    total: Option<TotalUsage>,
    groups: Vec<GroupUsageView>,
    apps: Vec<AppUsageView>,
}

/// Today's total as the server last reported it.
pub struct TotalUpdate {
    pub used_seconds: u64,
    pub limit_seconds: Option<u64>,
    pub window_ends_at: Option<String>,
}

/// The dashboard's view of one child; `None` until the server has reported.
fn child_usage(u: Option<&PerUid>) -> ChildUsage {
    let Some(u) = u else {
        return ChildUsage { enforce: "allow".into(), language: "en".into(), ..Default::default() };
    };
    let total = u.total.clone().unwrap_or_default();
    ChildUsage {
        enforce: u.enforce.clone(),
        updated_at: u.updated_at,
        language: u.language.clone(),
        total: TotalUsage { remaining_seconds: u.remaining_seconds, limited: u.limited, ..total },
        groups: u.groups.clone(),
        apps: u.apps.clone(),
    }
}

struct Shared {
    per_uid: HashMap<u32, PerUid>,
    server_url: String,
}

struct AgentIface {
    shared: Arc<Mutex<Shared>>,
    db: Arc<Mutex<crate::db::Db>>,
}

/// The calling connection's uid, from the bus: never taken from an argument,
/// so one child can't read another's data.
async fn caller_uid(hdr: &zbus::message::Header<'_>, conn: &Connection) -> zbus::fdo::Result<u32> {
    let sender = hdr.sender().ok_or_else(|| zbus::fdo::Error::Failed("no sender".into()))?;
    zbus::fdo::DBusProxy::new(conn)
        .await?
        .get_connection_unix_user(zbus::names::BusName::Unique(sender.to_owned()))
        .await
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

    /// The calling user's day as JSON (`common::child_usage::ChildUsage`) for the
    /// child's dashboard (#48). The user comes from the caller's bus credentials,
    /// never from an argument, so one child can't read another's day.
    async fn usage(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> zbus::fdo::Result<String> {
        let uid = caller_uid(&hdr, conn).await?;
        let s = self.shared.lock().await;
        serde_json::to_string(&child_usage(s.per_uid.get(&uid))).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    /// The calling user's last 7 days on this computer as JSON
    /// (`common::usage_history::UsageHistory`), for the window's week graph.
    async fn history(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> zbus::fdo::Result<String> {
        let uid = caller_uid(&hdr, conn).await?;
        let now = child_usage(self.shared.lock().await.per_uid.get(&uid));
        let today = chrono::Local::now().date_naive();
        let h = crate::usage_history::read(&*self.db.lock().await, uid, today, &now);
        serde_json::to_string(&h).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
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
        total: TotalUpdate,
    ) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let mut s = self.shared.lock().await;
        let u = s.per_uid.entry(uid).or_insert_with(|| PerUid {
            remaining_seconds: 0,
            enforce: String::new(),
            updated_at: 0,
            language: String::new(),
            limited: true,
            total: None,
            groups: Vec::new(),
            apps: Vec::new(),
        });
        u.remaining_seconds = remaining_seconds;
        u.enforce = enforce.to_string();
        u.updated_at = now;
        u.language = language.to_string();
        u.limited = limited;
        u.total = Some(TotalUsage {
            used_seconds: total.used_seconds,
            limit_seconds: total.limit_seconds,
            window_ends_at: total.window_ends_at,
            ..Default::default()
        });
    }

    /// Groups and today's apps for the dashboard; kept until the next call.
    pub async fn update_breakdown(&self, uid: u32, groups: Vec<GroupUsageView>, apps: Vec<AppUsageView>) {
        let mut s = self.shared.lock().await;
        // only children the server has reported on: an entry here makes `Status` answer
        if let Some(u) = s.per_uid.get_mut(&uid) {
            u.groups = groups;
            u.apps = apps;
        }
    }
}

pub async fn start(server_url: String, db: Arc<Mutex<crate::db::Db>>) -> Result<Handle> {
    let shared = Arc::new(Mutex::new(Shared {
        per_uid: HashMap::new(),
        server_url,
    }));

    let conn = Connection::system().await?;
    conn.request_name("org.screenguard.Agent").await?;
    conn.object_server()
        .at("/org/screenguard/Agent", AgentIface { shared: shared.clone(), db })
        .await?;

    Ok(Handle { shared, _conn: conn })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_child_gets_an_empty_day() {
        let u = child_usage(None);
        assert_eq!((u.updated_at, u.enforce.as_str()), (0, "allow"));
    }

    #[test]
    fn known_child_combines_status_total_and_breakdown() {
        let p = PerUid {
            remaining_seconds: 1500,
            enforce: "warn".into(),
            updated_at: 42,
            language: "pl".into(),
            limited: true,
            total: Some(TotalUsage { used_seconds: 2100, limit_seconds: Some(3600), window_ends_at: Some("20:00".into()), ..Default::default() }),
            groups: vec![GroupUsageView { id: "g".into(), name: "Gry".into(), builtin: None, limit_seconds: None, used_seconds: 5 }],
            apps: vec![],
        };
        let u = child_usage(Some(&p));
        assert_eq!(u.total.remaining_seconds, 1500);
        assert!(u.total.limited);
        assert_eq!(u.total.limit_seconds, Some(3600));
        assert_eq!(u.total.window_ends_at.as_deref(), Some("20:00"));
        assert_eq!(u.groups.len(), 1);
        assert_eq!((u.enforce.as_str(), u.language.as_str(), u.updated_at), ("warn", "pl", 42));
    }
}

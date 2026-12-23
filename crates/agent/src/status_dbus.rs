use anyhow::Result;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;
use common::child_usage::{AppUsageView, ChildExtra, ChildUsage, GroupUsageView, TotalUsage};
use common::messages::TimeRequest;
use tokio::sync::mpsc;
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
    /// Requests for more time on their way to the server.
    requests: mpsc::Sender<TimeRequest>,
    last_request: Mutex<HashMap<u32, std::time::Instant>>,
}

/// A child can't flood the parent: one request in this long.
const REQUEST_PAUSE: std::time::Duration = std::time::Duration::from_secs(30);

/// Why a request for more time can't be sent; `None` if it can.
fn refuse_request(db: &crate::db::Db, uid: u32, minutes: u32, group_id: Option<&str>, today: &str) -> Option<&'static str> {
    if !(1..=240).contains(&minutes) {
        return Some("minutes must be between 1 and 240");
    }
    if !db.get_managed_uids().is_ok_and(|u| u.contains(&uid)) {
        return Some("this account has no limits");
    }
    if db.get_agent_mode().ok() != Some(crate::db::AgentMode::Online) {
        return Some("offline: the request can't reach a parent");
    }
    if let Some(group) = group_id {
        let groups = db.get_cached_app_groups(uid, today).unwrap_or_default();
        if !groups.iter().any(|g| g.id == group) {
            return Some("unknown app group");
        }
    }
    if db.get_time_request(uid, today).ok().flatten().is_some_and(|r| r.status == "pending") {
        return Some("a request is already waiting for an answer");
    }
    None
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

    /// Asks a parent for `minutes` more, on the computer (`group_id` empty) or
    /// for one app group. The answer shows up in `Extra` and as a notification.
    async fn request_time(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &Connection,
        minutes: u32,
        group_id: &str,
    ) -> zbus::fdo::Result<()> {
        let uid = caller_uid(&hdr, conn).await?;
        let group = (!group_id.is_empty()).then(|| group_id.to_string());
        let today = chrono::Local::now().date_naive().to_string();
        let refusal = refuse_request(&*self.db.lock().await, uid, minutes, group.as_deref(), &today);
        if let Some(why) = refusal {
            return Err(zbus::fdo::Error::Failed(why.into()));
        }
        let mut last = self.last_request.lock().await;
        if last.get(&uid).is_some_and(|t| t.elapsed() < REQUEST_PAUSE) {
            return Err(zbus::fdo::Error::Failed("please wait a moment before asking again".into()));
        }
        self.requests
            .try_send(TimeRequest { local_uid: uid, minutes, group_id: group })
            .map_err(|_| zbus::fdo::Error::Failed("could not send the request".into()))?;
        last.insert(uid, std::time::Instant::now());
        Ok(())
    }

    /// The calling user's parent pass and request for more time, as JSON
    /// (`common::child_usage::ChildExtra`).
    async fn extra(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &Connection,
    ) -> zbus::fdo::Result<String> {
        let uid = caller_uid(&hdr, conn).await?;
        let today = chrono::Local::now().date_naive().to_string();
        let db = self.db.lock().await;
        let extra = ChildExtra {
            pass_remaining_seconds: db.pass_remaining(uid, &today).ok().filter(|&s| s > 0),
            request: db.get_time_request(uid, &today).ok().flatten(),
        };
        serde_json::to_string(&extra).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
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
    requests: std::sync::Mutex<Option<mpsc::Receiver<TimeRequest>>>,
}

impl Handle {
    /// The children's requests for more time, for the one loop that sends them.
    pub fn take_requests(&self) -> Option<mpsc::Receiver<TimeRequest>> {
        self.requests.lock().expect("not poisoned").take()
    }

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
    let (requests, receiver) = mpsc::channel(16);
    let iface = AgentIface { shared: shared.clone(), db, requests, last_request: Default::default() };
    conn.object_server().at("/org/screenguard/Agent", iface).await?;

    Ok(Handle { shared, _conn: conn, requests: std::sync::Mutex::new(Some(receiver)) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_needs_a_managed_child_online_and_nothing_waiting() {
        let db = crate::db::Db::open(Some(":memory:")).unwrap();
        let day = "2026-12-23";
        let refused = |uid, minutes, group: Option<&str>| refuse_request(&db, uid, minutes, group, day);
        assert!(refused(1001, 30, None).is_some()); // nobody is managed yet
        db.apply_config_push(&[crate::enforcement::test_config(1001)]).unwrap();
        db.set_agent_mode(crate::db::AgentMode::Offline).unwrap();
        assert!(refused(1001, 30, None).unwrap().starts_with("offline"));
        db.set_agent_mode(crate::db::AgentMode::Online).unwrap();
        assert_eq!(refused(1001, 30, None), None);
        assert!(refused(1001, 0, None).is_some());
        assert!(refused(1001, 241, None).is_some());
        assert!(refused(1001, 30, Some("nope")).is_some());
        let mut r = common::models::TimeRequestState { id: "r".into(), minutes: 30, group_id: None, status: "pending".into(), answer: None, granted_minutes: None };
        db.set_time_request(1001, day, Some(&r)).unwrap();
        assert!(refused(1001, 30, None).is_some());
        // yesterday's unanswered request doesn't block today's
        assert_eq!(refuse_request(&db, 1001, 30, None, "2026-12-24"), None);
        r.status = "declined".into();
        db.set_time_request(1001, day, Some(&r)).unwrap();
        assert_eq!(refused(1001, 30, None), None);
    }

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

use anyhow::Result;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;
use common::child_usage::{refusal, AppUsageView, ChildExtra, ChildUsage, GroupUsageView, TotalUsage};
use common::messages::{AppRequest, TimeRequest};
use common::models::EnforceAction;
use tokio::sync::{mpsc, oneshot};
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

/// A child's request on its way to the server.
#[derive(Debug, Clone, PartialEq)]
pub enum ChildRequest {
    Time(TimeRequest),
    /// Allow an app closed today (new, or in the parents' Blocked group).
    App(AppRequest),
}

/// A login or unlock is being tried (#40): the loop asks the server and answers
/// here, or drops the sender when it can't.
pub struct LoginCheck {
    pub uid: u32,
    pub reply: oneshot::Sender<EnforceAction>,
}

/// How long the login screen waits for the server before the local rules decide.
const LOGIN_ANSWER_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// What to tell someone who may not get in now; empty if they may.
fn login_refusal(db: &crate::db::Db, uid: u32, action: &EnforceAction) -> String {
    if *action != EnforceAction::Lock {
        return String::new();
    }
    let enforcement = db.get_cached_enforcement(uid).ok();
    let language = enforcement.as_ref().map_or("en", |e| e.language.as_str());
    if enforcement.as_ref().is_some_and(|e| e.parent_locked_now()) {
        crate::i18n::login_refused_parent_lock(language).to_string()
    } else {
        crate::i18n::login_refused_no_time(language).to_string()
    }
}

struct Shared {
    per_uid: HashMap<u32, PerUid>,
    server_url: String,
}

struct AgentIface {
    shared: Arc<Mutex<Shared>>,
    db: Arc<Mutex<crate::db::Db>>,
    /// The children's requests on their way to the server.
    requests: mpsc::Sender<ChildRequest>,
    login_checks: mpsc::Sender<LoginCheck>,
    last_request: Mutex<HashMap<u32, std::time::Instant>>,
    last_app_request: Mutex<HashMap<u32, std::time::Instant>>,
}

/// A child can't flood the parent: one request in this long.
const REQUEST_PAUSE: std::time::Duration = std::time::Duration::from_secs(30);

/// Between two asks for apps: enough to stop a stuck key, not a child going
/// down a list.
const APP_REQUEST_PAUSE: std::time::Duration = std::time::Duration::from_secs(3);

/// Why a request for more time can't be sent (a `refusal` code); `None` if it can.
fn refuse_request(db: &crate::db::Db, uid: u32, minutes: u32, group_id: Option<&str>, today: &str) -> Option<&'static str> {
    if !(1..=240).contains(&minutes) {
        return Some(refusal::BAD_MINUTES);
    }
    if !db.get_managed_uids().is_ok_and(|u| u.contains(&uid)) {
        return Some(refusal::NOT_MANAGED);
    }
    if db.get_agent_mode().ok() != Some(crate::db::AgentMode::Online) {
        return Some(refusal::OFFLINE);
    }
    if let Some(group) = group_id {
        let groups = db.get_cached_app_groups(uid, today).unwrap_or_default();
        if !groups.iter().any(|g| g.id == group) {
            return Some(refusal::UNKNOWN_GROUP);
        }
    }
    if db.get_time_request(uid, today).ok().flatten().is_some_and(|r| r.status == "pending") {
        return Some(refusal::WAITING);
    }
    None
}

/// The apps closed today that still can't open, as the window shows them.
fn closed_views(db: &crate::db::Db, uid: u32, today: &str, groups: &[GroupUsageView]) -> Vec<common::child_usage::ClosedApp> {
    let rows = db.closed_apps(uid, today).unwrap_or_default();
    if rows.is_empty() {
        return Vec::new();
    }
    let config = db.get_cached_app_groups(uid, today).unwrap_or_default();
    let approval = db.get_cached_app_approval(uid).ok().flatten();
    let pass = db.pass_remaining(uid, today).is_ok_and(|s| s > 0);
    crate::closed_apps::views(&rows, &config, approval.as_ref(), groups, pass)
}

/// Why asking for `app_id` can't go out (a `refusal` code); else the request.
fn refuse_app_request(db: &crate::db::Db, uid: u32, app_id: &str, today: &str, groups: &[GroupUsageView]) -> Result<AppRequest, &'static str> {
    if !db.get_managed_uids().is_ok_and(|u| u.contains(&uid)) {
        return Err(refusal::NOT_MANAGED);
    }
    if db.get_agent_mode().ok() != Some(crate::db::AgentMode::Online) {
        return Err(refusal::OFFLINE);
    }
    let closed = closed_views(db, uid, today, groups);
    let Some(app) = closed.iter().find(|c| c.id == app_id && c.reason != "limit") else {
        return Err(refusal::NOT_CLOSED);
    };
    if app.asked_at.is_some() {
        return Err(refusal::ALREADY_ASKED);
    }
    let row = db.closed_apps(uid, today).unwrap_or_default().into_iter().find(|r| r.app_id == app_id).ok_or(refusal::NOT_CLOSED)?;
    Ok(AppRequest { local_uid: uid, app_id: row.app_id, display_name: row.name, icon: row.icon, categories: row.categories })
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

    /// For the login screen and screen lock (#40): empty if `uid` may get in,
    /// else why not, in their language. Only root and the user may ask. Whoever
    /// can't get an answer must let the user in.
    async fn may_login(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &Connection,
        uid: u32,
    ) -> zbus::fdo::Result<String> {
        let caller = caller_uid(&hdr, conn).await?;
        if caller != 0 && caller != uid {
            return Err(zbus::fdo::Error::AccessDenied("only root or the user".into()));
        }
        let managed = self.db.lock().await.get_managed_uids().is_ok_and(|uids| uids.contains(&uid));
        if !managed {
            return Ok(String::new());
        }
        let (reply, answer) = oneshot::channel();
        let fresh = match self.login_checks.try_send(LoginCheck { uid, reply }) {
            Ok(()) => tokio::time::timeout(LOGIN_ANSWER_WAIT, answer).await.ok().and_then(Result::ok),
            Err(_) => None,
        };
        let action = match fresh {
            Some(action) => action,
            None => crate::enforcement::evaluate_enforcement(uid, &self.db, false)
                .await
                .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?,
        };
        let message = login_refusal(&*self.db.lock().await, uid, &action);
        if !message.is_empty() {
            tracing::info!("uid={uid}: login or unlock refused (#40)");
        }
        Ok(message)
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
            return Err(zbus::fdo::Error::Failed(refusal::TOO_SOON.into()));
        }
        self.requests
            .try_send(ChildRequest::Time(TimeRequest { local_uid: uid, minutes, group_id: group }))
            .map_err(|_| zbus::fdo::Error::Failed(refusal::SEND_FAILED.into()))?;
        last.insert(uid, std::time::Instant::now());
        Ok(())
    }

    /// Asks a parent to allow an app closed today: a new one, or one in the
    /// parents' Blocked group. Opening such an app sends nothing by itself;
    /// only this does. Refusals carry a `refusal` code.
    async fn request_app(
        &self,
        #[zbus(header)] hdr: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &Connection,
        app_id: &str,
    ) -> zbus::fdo::Result<()> {
        let uid = caller_uid(&hdr, conn).await?;
        let today = chrono::Local::now().date_naive().to_string();
        let groups = self.shared.lock().await.per_uid.get(&uid).map(|u| u.groups.clone()).unwrap_or_default();
        let db = self.db.lock().await;
        let req = refuse_app_request(&db, uid, app_id, &today, &groups).map_err(|why| zbus::fdo::Error::Failed(why.into()))?;
        let mut last = self.last_app_request.lock().await;
        if last.get(&uid).is_some_and(|t| t.elapsed() < APP_REQUEST_PAUSE) {
            return Err(zbus::fdo::Error::Failed(refusal::TOO_SOON.into()));
        }
        self.requests.try_send(ChildRequest::App(req)).map_err(|_| zbus::fdo::Error::Failed(refusal::SEND_FAILED.into()))?;
        last.insert(uid, std::time::Instant::now());
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
        if let Err(e) = db.set_app_asked(uid, &today, app_id, now) {
            tracing::warn!("Noting the request for {app_id} failed: {e}");
        }
        tracing::info!("uid={uid}: asks the parents to allow {app_id}");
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
        let groups = self.shared.lock().await.per_uid.get(&uid).map(|u| u.groups.clone()).unwrap_or_default();
        let db = self.db.lock().await;
        let extra = ChildExtra {
            pass_remaining_seconds: db.pass_remaining(uid, &today).ok().filter(|&s| s > 0),
            request: db.get_time_request(uid, &today).ok().flatten(),
            online: db.get_agent_mode().ok() == Some(crate::db::AgentMode::Online),
            closed_apps: closed_views(&db, uid, &today, &groups),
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
    requests: std::sync::Mutex<Option<mpsc::Receiver<ChildRequest>>>,
    login_checks: std::sync::Mutex<Option<mpsc::Receiver<LoginCheck>>>,
}

impl Handle {
    /// Login checks, for the loop that talks to the server.
    pub fn take_login_checks(&self) -> Option<mpsc::Receiver<LoginCheck>> {
        self.login_checks.lock().expect("not poisoned").take()
    }

    /// The children's requests, for the one loop that sends them.
    pub fn take_requests(&self) -> Option<mpsc::Receiver<ChildRequest>> {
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
    let (login_checks, check_receiver) = mpsc::channel(16);
    let iface = AgentIface { shared: shared.clone(), db, requests, login_checks, last_request: Default::default(), last_app_request: Default::default() };
    conn.object_server().at("/org/screenguard/Agent", iface).await?;

    Ok(Handle {
        shared,
        _conn: conn,
        requests: std::sync::Mutex::new(Some(receiver)),
        login_checks: std::sync::Mutex::new(Some(check_receiver)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_login_says_why_and_an_allowed_one_says_nothing() {
        let db = crate::db::Db::open(Some(":memory:")).unwrap();
        let mut cfg = crate::enforcement::test_config(1001);
        cfg.language = "pl".into();
        db.apply_config_push(&[cfg.clone()]).unwrap();
        assert_eq!(login_refusal(&db, 1001, &EnforceAction::Allow), "");
        assert_eq!(login_refusal(&db, 1001, &EnforceAction::Warn), "");
        assert_eq!(login_refusal(&db, 1001, &EnforceAction::Lock), crate::i18n::login_refused_no_time("pl"));
        cfg.parent_lock = Some(common::models::ParentLock { until: None });
        db.apply_config_push(&[cfg]).unwrap();
        assert_eq!(login_refusal(&db, 1001, &EnforceAction::Lock), crate::i18n::login_refused_parent_lock("pl"));
    }

    #[test]
    fn a_request_needs_a_managed_child_online_and_nothing_waiting() {
        let db = crate::db::Db::open(Some(":memory:")).unwrap();
        let day = "2026-12-23";
        let refused = |uid, minutes, group: Option<&str>| refuse_request(&db, uid, minutes, group, day);
        assert!(refused(1001, 30, None).is_some()); // nobody is managed yet
        db.apply_config_push(&[crate::enforcement::test_config(1001)]).unwrap();
        db.set_agent_mode(crate::db::AgentMode::Offline).unwrap();
        assert_eq!(refused(1001, 30, None), Some(refusal::OFFLINE));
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
    fn an_app_can_be_asked_for_once_a_day_when_it_was_closed() {
        let db = crate::db::Db::open(Some(":memory:")).unwrap();
        let day = "2026-12-23";
        let mut cfg = crate::enforcement::test_config(1001);
        cfg.app_approval = Some(common::models::AppApprovalConfig { pending: Some(vec![]), ..Default::default() });
        db.apply_config_push(&[cfg]).unwrap();
        db.set_agent_mode(crate::db::AgentMode::Online).unwrap();
        assert_eq!(refuse_app_request(&db, 1001, "desktop:steam", day, &[]).unwrap_err(), refusal::NOT_CLOSED);
        let row = crate::db::ClosedAppRow {
            app_id: "desktop:steam".into(), name: "Steam".into(), icon: Some("steam".into()), categories: vec!["Game".into()],
            reason: "new".into(), group_id: None, group_name: None, closed_at: 10, asked_at: None, answer: None,
        };
        db.note_closed_app(1001, day, &row).unwrap();
        let req = refuse_app_request(&db, 1001, "desktop:steam", day, &[]).unwrap();
        assert_eq!((req.display_name.as_str(), req.categories.len()), ("Steam", 1));
        db.set_app_asked(1001, day, "desktop:steam", 20).unwrap();
        assert_eq!(refuse_app_request(&db, 1001, "desktop:steam", day, &[]).unwrap_err(), refusal::ALREADY_ASKED);
        // a later close keeps the request
        db.note_closed_app(1001, day, &crate::db::ClosedAppRow { closed_at: 30, ..row }).unwrap();
        assert_eq!(db.closed_apps(1001, day).unwrap()[0].asked_at, Some(20));
        db.set_agent_mode(crate::db::AgentMode::Offline).unwrap();
        assert_eq!(refuse_app_request(&db, 1001, "desktop:steam", day, &[]).unwrap_err(), refusal::OFFLINE);
        // the next day starts empty
        db.note_closed_app(1001, "2026-12-24", &crate::db::ClosedAppRow { app_id: "desktop:x".into(), name: "X".into(), icon: None, categories: vec![], reason: "blocked".into(), group_id: None, group_name: None, closed_at: 40, asked_at: None, answer: None }).unwrap();
        assert!(db.closed_apps(1001, day).unwrap().is_empty());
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

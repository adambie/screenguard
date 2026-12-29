use anyhow::Result;
use chrono::{Datelike, Local, NaiveDate};
use common::messages::{
    AgentHello, AppUsageEntry, AppUsageSync, GroupUsageEntry, Heartbeat, HeartbeatUser, ServerMessage, UsageSync,
    UserListUpdate, MSG_AGENT_HELLO, MSG_APP_USAGE_SYNC, MSG_HEARTBEAT, MSG_USAGE_SYNC,
    MSG_USER_LIST_UPDATE,
};
use common::models::{EnforceAction, LocalUser, UsageEntry};
use common::protocol::WssMessage;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Mutex};

use crate::db::{AgentMode, Db};
use crate::dbus::{SessionEvent, SessionUsageState, uid_counts_usage};
use crate::enforcement::{evaluate_enforcement, execute_lock, forget_sign_out, handle_midnight, relock};

/// The installer run by a remote update (`update_agent`, from the Update button or
/// auto-update). It replaces the agent and tray, and puts the previous agent back
/// if the new one doesn't stay up.
const UPDATE_SCRIPT_URL: &str = "https://github.com/adambie/screenguard/releases/latest/download/install.sh";
use crate::app_usage::{AppTracker, TrackedUser, SCAN_INTERVAL as APP_SCAN_INTERVAL};
use crate::users::{diff_users, home_dirs, scan_local_users, users_to_map};
use crate::web_filter::WebFilter;
use crate::ws_client::{self, ConnectionEvent};

type SessionStates = HashMap<u32, HashMap<String, SessionUsageState>>;

/// Per-app usage rows older than this are pruned at midnight.
const APP_USAGE_KEEP_DAYS: i64 = 35;
/// Send per-app totals every 12 scan ticks (60 s) while online.
const APP_SYNC_EVERY_TICKS: u64 = 12;
/// App requests kept for re-sending until a parent decides.
const MAX_OUTSTANDING_REQUESTS: usize = 50;
/// After a program start: lets a burst of starts (wrappers, helpers) settle into
/// one pass, and gives the launcher time to label the process with its app.
const QUICK_PASS_DELAY: Duration = Duration::from_millis(300);
/// While a background service of an app that may not run has no window yet:
/// look again this often, this many times (then the regular scan carries on).
const WINDOW_CHECK_EVERY: Duration = Duration::from_millis(250);
const WINDOW_CHECKS: u32 = 20;
/// How long a window is up before the app is closed.
const WINDOW_SETTLE: Duration = Duration::from_millis(700);

/// One app notice: (uid, title, body, style).
type AppNotice = (u32, String, String, crate::dbus::NoticeStyle);

/// Shows app notices (group warnings and extra time, closed apps, parents'
/// decisions) in order, each taking the place of the child's previous one:
/// GNOME shows one banner at a time and holds it while the user is idle (a
/// critical one until dismissed), so separate notices queue up and keep
/// popping up long after the child stopped, or are never seen.
async fn app_notices(mut rx: tokio::sync::mpsc::UnboundedReceiver<AppNotice>) {
    while let Some((uid, title, body, style)) = rx.recv().await {
        crate::dbus::send_time_notice(uid, crate::dbus::TIME_CHANNEL, &title, &body, style).await;
    }
}

/// Whether a total-time warning is due at `remaining` minutes; marks what it
/// covers in `notified`. Only one notice however many thresholds were crossed
/// (a parent taking 20 minutes away mustn't fire 15 and 5 together); a
/// threshold re-arms once the remaining time is back above it (extra time).
fn due_total_warning(thresholds: &[u32], remaining: i32, notified: &mut HashSet<i32>) -> bool {
    notified.retain(|&t| remaining <= t);
    let crossed: Vec<i32> = thresholds.iter().map(|&t| t as i32).filter(|&t| remaining <= t && !notified.contains(&t)).collect();
    notified.extend(&crossed);
    !crossed.is_empty()
}

/// The next program start, or never when start events are unavailable.
async fn next_exec(rx: &mut Option<tokio::sync::mpsc::Receiver<u32>>) -> Option<u32> {
    match rx {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

async fn next_login_check(rx: &mut Option<tokio::sync::mpsc::Receiver<crate::status_dbus::LoginCheck>>) -> Option<crate::status_dbus::LoginCheck> {
    match rx {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

async fn next_request(rx: &mut Option<tokio::sync::mpsc::Receiver<crate::status_dbus::ChildRequest>>) -> Option<crate::status_dbus::ChildRequest> {
    match rx {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

/// Entries per `app_usage_sync` message (a long offline period can pile up days).
const APP_SYNC_CHUNK: usize = 500;

fn uid_is_counting(session_states: &SessionStates, uid: u32) -> bool {
    session_states.get(&uid)
        .map(|states| uid_counts_usage(states.values()))
        .unwrap_or(false)
}

fn update_usage_timer(
    uid: u32,
    was_counting: bool,
    is_counting: bool,
    active_since: &mut HashMap<u32, Option<Instant>>,
) {
    match (was_counting, is_counting) {
        (false, true) => {
            active_since.insert(uid, Some(Instant::now()));
        }
        (true, false) => {
            active_since.insert(uid, None);
        }
        (false, false) => {
            active_since.entry(uid).or_insert(None);
        }
        (true, true) => {}
    }
}

/// Moves a counting timer forward by the whole seconds just counted, so the
/// fraction carries into the next heartbeat. Resetting it to "now" instead lost
/// the sub-second remainder of every beat — elapsed is measured a hair under the
/// interval, rounded down to 9 s of every 10 s: ~10 % less screen time. A gap of
/// more than two intervals (stalled loop, clock jump) is dropped, not caught up.
fn advance_usage_timer(since: Instant, counted_secs: u32, interval: Duration) -> Instant {
    let now = Instant::now();
    if now.saturating_duration_since(since) > interval * 2 {
        now
    } else {
        since + Duration::from_secs(counted_secs as u64)
    }
}

pub struct HeartbeatLoop {
    db: Arc<Mutex<Db>>,
    outbound_tx: mpsc::Sender<common::protocol::WssMessage>,
    inbound_rx: mpsc::Receiver<ServerMessage>,
    connection_rx: mpsc::Receiver<ConnectionEvent>,
    session_rx: mpsc::Receiver<SessionEvent>,
    heartbeat_interval: Duration,
    user_scan_interval: Duration,
    min_uid: u32,
    agent_version: String,
    cache_ttl_hours: u64,
    notified_thresholds: HashMap<u32, HashSet<i32>>,
    locked_uids: Arc<tokio::sync::Mutex<HashSet<u32>>>,
    /// Users whose lock flow must start over if they are still to be locked.
    restart_lock: std::sync::Mutex<HashSet<u32>>,
    status_handle: Option<Arc<crate::status_dbus::Handle>>,
    web_filter: WebFilter,
    /// Experimental cloud mode: present ⇒ sent on every `agent_hello` so the
    /// cloud server can resolve this agent's tenant on each reconnect.
    cloud_account: Option<String>,
    /// Per-app usage (#27); `None` without cgroup v2.
    app_tracker: Option<AppTracker>,
    /// Remaining time per limited app group, per uid, as of the last app tick.
    group_status: HashMap<u32, Vec<crate::app_limits::GroupStatus>>,
    /// App-group warning thresholds already shown today: uid → group → thresholds.
    group_warned: HashMap<u32, HashMap<String, HashSet<u32>>>,
    /// Closes apps of groups that are out of time or blocked, and unapproved apps.
    closer: crate::app_enforce::Closer,
    /// Apps already requested from the parents on this connection.
    requested: HashSet<(u32, String)>,
    /// Requests without a parent's decision yet: re-sent on every reconnect (a
    /// request can be lost with a dropped connection; the server ignores repeats)
    /// until the decision arrives in a config push.
    outstanding_requests: HashMap<(u32, String), common::messages::AppRequest>,
    /// Last seen app names, for decision notifications.
    app_names: HashMap<(u32, String), String>,
    /// Apps the child asked the parents about, with their categories (to find
    /// their group): the child is told once a parent lets them run. Kept across
    /// reconnects, unlike `requested`.
    awaiting: HashMap<(u32, String), Vec<String>>,
    /// Of `awaiting`, apps the server already knew (asked for from the Blocked
    /// group): not decided on until the server has shown them as pending, or
    /// the old "keep blocked" state would read as the parents' no.
    unarmed: HashSet<(u32, String)>,
    /// Managed uids as of the last app tick: program starts of others are ignored.
    tracked_uids: HashSet<u32>,
    /// pid → when it was first seen with a window (`WINDOW_SETTLE`).
    window_seen: HashMap<u32, Instant>,
    /// App-closed notices, shown one at a time per child (see `app_notices`).
    app_notice_tx: tokio::sync::mpsc::UnboundedSender<AppNotice>,
    app_notice_rx: Option<tokio::sync::mpsc::UnboundedReceiver<AppNotice>>,
    /// Login checks (#40) waiting for the server's answer about that user.
    pending_logins: HashMap<u32, Vec<tokio::sync::oneshot::Sender<EnforceAction>>>,
}

impl HeartbeatLoop {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: Arc<Mutex<Db>>,
        outbound_tx: mpsc::Sender<common::protocol::WssMessage>,
        inbound_rx: mpsc::Receiver<ServerMessage>,
        connection_rx: mpsc::Receiver<ConnectionEvent>,
        session_rx: mpsc::Receiver<SessionEvent>,
        heartbeat_interval_secs: u64,
        user_scan_interval_secs: u64,
        min_uid: u32,
        cache_ttl_hours: u64,
        status_handle: Option<Arc<crate::status_dbus::Handle>>,
        web_filter_available: bool,
        cloud_account: Option<String>,
        app_tracking: bool,
    ) -> Self {
        let (app_notice_tx, app_notice_rx) = tokio::sync::mpsc::unbounded_channel();
        Self {
            db,
            outbound_tx,
            inbound_rx,
            connection_rx,
            session_rx,
            heartbeat_interval: Duration::from_secs(heartbeat_interval_secs),
            user_scan_interval: Duration::from_secs(user_scan_interval_secs),
            min_uid,
            agent_version: env!("CARGO_PKG_VERSION").to_string(),
            cache_ttl_hours,
            notified_thresholds: HashMap::new(),
            locked_uids: Arc::new(tokio::sync::Mutex::new(HashSet::new())),
            restart_lock: Default::default(),
            status_handle,
            web_filter: WebFilter::new(web_filter_available),
            cloud_account,
            app_tracker: (app_tracking && crate::app_scan::supported()).then(AppTracker::new),
            group_status: HashMap::new(),
            group_warned: HashMap::new(),
            closer: crate::app_enforce::Closer::new(),
            requested: HashSet::new(),
            outstanding_requests: HashMap::new(),
            app_names: HashMap::new(),
            awaiting: HashMap::new(),
            unarmed: HashSet::new(),
            tracked_uids: HashSet::new(),
            window_seen: HashMap::new(),
            app_notice_tx,
            app_notice_rx: Some(app_notice_rx),
            pending_logins: HashMap::new(),
        }
    }

    pub async fn run(mut self) -> Result<()> {
        // Apply cached blocked domains immediately so filtering is active even
        // before the first config_push (offline resilience).
        {
            let cached: Vec<(u32, Vec<String>)> = {
                let db = self.db.lock().await;
                let uids = db.get_managed_uids().unwrap_or_default();
                uids.into_iter()
                    .map(|uid| {
                        let domains = db.get_cached_blocked_domains(uid).unwrap_or_default();
                        (uid, domains)
                    })
                    .collect()
            };
            if let Err(e) = self.web_filter.apply(&cached).await {
                tracing::warn!("Web filter startup apply failed: {e}");
            }
        }

        let mut heartbeat_ticker = tokio::time::interval(self.heartbeat_interval);
        let mut user_scan_ticker = tokio::time::interval(self.user_scan_interval);
        let mut app_scan_ticker = tokio::time::interval(APP_SCAN_INTERVAL);
        app_scan_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut app_ticks: u64 = 0;
        // a managed child started a program: one quick pass shortly after
        let mut exec_rx = if self.app_tracker.is_some() { crate::exec_watch::start() } else { None };
        let mut request_rx = self.status_handle.as_ref().and_then(|h| h.take_requests());
        let mut login_rx = self.status_handle.as_ref().and_then(|h| h.take_login_checks());
        if let Some(rx) = self.app_notice_rx.take() {
            tokio::spawn(app_notices(rx));
        }
        let mut quick_at: Option<tokio::time::Instant> = None;
        // a launch of a D-Bus app gets its window a moment after the start
        let mut window_checks_left = 0u32;
        let mut last_date: NaiveDate = Local::now().date_naive();

        let mut active_since: HashMap<u32, Option<Instant>> = HashMap::new();
        let mut session_states: SessionStates = HashMap::new();
        let mut known_users: HashMap<u32, LocalUser> = {
            let users = scan_local_users(self.min_uid).unwrap_or_default();
            users_to_map(&users)
        };

        loop {
            tokio::select! {
                Some(event) = self.connection_rx.recv() => {
                    self.handle_connection_event(event).await?;
                }

                Some(event) = self.session_rx.recv() => {
                    self.handle_session_event(event, &mut session_states, &mut active_since).await;
                }

                Some(msg) = self.inbound_rx.recv() => {
                    self.handle_server_message(msg).await?;
                }

                _ = heartbeat_ticker.tick() => {
                    let now = Local::now();
                    let today = now.date_naive();

                    if today != last_date {
                        handle_midnight(&self.db, &self.locked_uids).await?;
                        let cutoff = (today - chrono::Duration::days(APP_USAGE_KEEP_DAYS)).to_string();
                        if let Err(e) = self.db.lock().await.prune_app_usage(&cutoff) {
                            tracing::warn!("Pruning app usage failed: {e}");
                        }
                        let _ = self.db.lock().await.prune_group_usage(&cutoff);
                        last_date = today;
                        self.notified_thresholds.clear();
                        self.group_warned.clear();
                    }

                    let online = {
                        let db = self.db.lock().await;
                        db.get_agent_mode()? == AgentMode::Online
                    };

                    self.check_cache_ttl_warning().await;
                    // Replace a DNS proxy that died, or retry one that could not
                    // start, so no UID stays redirected to a dead port.
                    if let Err(e) = self.web_filter.heal().await {
                        tracing::warn!("Web filter heal failed: {e}");
                    }
                    self.send_heartbeat(
                        &session_states,
                        &mut active_since,
                        online,
                        &today.to_string(),
                    ).await?;
                }

                _ = user_scan_ticker.tick() => {
                    self.maybe_rescan_users(&mut known_users).await?;
                }

                uid = next_exec(&mut exec_rx) => match uid {
                    Some(uid) if self.tracked_uids.contains(&uid) => {
                        window_checks_left = WINDOW_CHECKS;
                        if quick_at.is_none() {
                            quick_at = Some(tokio::time::Instant::now() + QUICK_PASS_DELAY);
                        }
                    }
                    Some(_) => {}
                    None => exec_rx = None,
                },

                _ = tokio::time::sleep_until(quick_at.unwrap_or_else(tokio::time::Instant::now)), if quick_at.is_some() => {
                    quick_at = None;
                    let waiting = self.quick_enforce(&session_states).await;
                    if waiting > 0 && window_checks_left > 0 {
                        window_checks_left -= 1;
                        quick_at = Some(tokio::time::Instant::now() + WINDOW_CHECK_EVERY);
                    }
                }

                check = next_login_check(&mut login_rx) => match check {
                    Some(check) => {
                        if let Err(e) = self.ask_about_login(check).await {
                            tracing::warn!("Login check: asking the server failed: {e}");
                        }
                    }
                    None => login_rx = None,
                },

                request = next_request(&mut request_rx) => match request {
                    Some(crate::status_dbus::ChildRequest::Time(request)) => {
                        if let Err(e) = ws_client::send(&self.outbound_tx, common::messages::MSG_TIME_REQUEST, &request).await {
                            tracing::warn!("Sending the request for more time failed: {e}");
                        }
                    }
                    Some(crate::status_dbus::ChildRequest::App(request)) => self.ask_for_app(request).await,
                    None => request_rx = None,
                },

                _ = app_scan_ticker.tick(), if self.app_tracker.is_some() => {
                    self.track_app_usage(&session_states).await;
                    app_ticks += 1;
                    if app_ticks.is_multiple_of(APP_SYNC_EVERY_TICKS) {
                        let online = self.db.lock().await.get_agent_mode().ok() == Some(AgentMode::Online);
                        if online && let Err(e) = self.send_app_usage_sync(None).await {
                            tracing::warn!("App usage sync failed: {e}");
                        }
                    }
                }
            }
        }
    }

    /// One per-app usage tick: scan, identify, add seconds to today's rows.
    /// Errors are logged and never stop the heartbeat loop.
    /// The managed users as the app tracker needs them.
    async fn tracked_users(&self, session_states: &SessionStates) -> Vec<TrackedUser> {
        // Users this agent has locked (time is up) never count — see `send_heartbeat` (#30).
        let locked = self.locked_uids.lock().await.clone();
        let today = Local::now().date_naive().to_string();
        let users: Vec<TrackedUser> = {
            let db = self.db.lock().await;
            let homes = home_dirs();
            db.get_managed_uids()
                .unwrap_or_default()
                .into_iter()
                .filter_map(|uid| {
                    Some(TrackedUser {
                        uid,
                        home: homes.get(&uid)?.clone(),
                        language: db.get_cached_enforcement(uid).map(|e| e.language).unwrap_or_else(|_| "en".into()),
                        counting: uid_is_counting(session_states, uid) && !locked.contains(&uid),
                        groups: db.get_cached_app_groups(uid, &today).unwrap_or_default(),
                        approval: db.get_cached_app_approval(uid).unwrap_or_default(),
                        pass: db.pass_remaining(uid, &today).unwrap_or(0) > 0,
                    })
                })
                .collect()
        };
        users
    }

    /// Right after a managed child started a program: close it at once if it
    /// may not run, instead of at the next scan. Counts no time.
    async fn quick_enforce(&mut self, session_states: &SessionStates) -> usize {
        let users = self.tracked_users(session_states).await;
        let Some(tracker) = self.app_tracker.as_mut() else { return 0 };
        let result = tracker.observe(&users);
        for ((uid, app), shown) in &result.names {
            self.app_names.insert((*uid, app.to_string()), shown.name.clone());
        }
        self.close_apps_over_limit(&users, &result).await
    }

    async fn track_app_usage(&mut self, session_states: &SessionStates) {
        if self.app_tracker.is_none() {
            return;
        }
        let users = self.tracked_users(session_states).await;
        self.tracked_uids = users.iter().map(|u| u.uid).collect();
        let Some(tracker) = self.app_tracker.as_mut() else { return };
        // ~2-6 ms of /proc reads (Phase 0, step 0.6): fine inline every 5 s.
        let mut result = tracker.tick(Instant::now(), &users);
        result.add_groups.retain(|(uid, _, _)| !users.iter().any(|u| u.uid == *uid && u.pass));
        let today = Local::now().date_naive().to_string();
        self.store_app_usage(&result, &today).await;
        let in_use: HashMap<u32, HashSet<String>> = result.add_groups.iter().fold(HashMap::new(), |mut m, (uid, g, _)| {
            m.entry(*uid).or_default().insert(g.clone());
            m
        });
        self.update_group_status(&users, &today, &in_use).await;
        for ((uid, app), shown) in &result.names {
            self.app_names.insert((*uid, app.to_string()), shown.name.clone());
        }
        self.announce_decisions(&users).await;
        // enforcement runs even when nothing was counted (screen locked, idle)
        self.close_apps_over_limit(&users, &result).await;
    }

    /// Closes apps whose group has no time left today (or is blocked). Returns
    /// how many background services of such apps wait for a window.
    async fn close_apps_over_limit(&mut self, users: &[TrackedUser], result: &crate::app_usage::TickResult) -> usize {
        use crate::app_enforce::Reason;
        let managed: HashSet<u32> = users.iter().map(|u| u.uid).collect();
        // during a parent pass only the apps the parents blocked stay closed
        let groups: HashMap<u32, Vec<common::models::AppGroupConfig>> = users
            .iter()
            .map(|u| {
                let groups = if u.pass { crate::app_enforce::blocked_during_pass(&u.groups, u.approval.as_ref()) } else { u.groups.clone() };
                (u.uid, groups)
            })
            .collect();
        let approval: HashMap<u32, common::models::AppApprovalConfig> =
            users.iter().filter(|u| !u.pass).filter_map(|u| Some((u.uid, u.approval.clone()?))).collect();
        // a window counts once it has been there a moment: GNOME has it on
        // screen by then (closed earlier, GNOME keeps waiting for it)
        let now = Instant::now();
        let alive: HashSet<u32> = result.procs.iter().map(|p| p.pid).collect();
        self.window_seen.retain(|pid, _| alive.contains(pid));
        let seen = std::cell::RefCell::new(&mut self.window_seen);
        let settled = |pid: u32| {
            if !crate::app_enforce::shows_window(pid) {
                return false;
            }
            let mut seen = seen.borrow_mut();
            let since = *seen.entry(pid).or_insert(now);
            now.duration_since(since) >= WINDOW_SETTLE
        };
        let selection = crate::app_enforce::select(&result.procs, &self.group_status, &groups, &approval, &result.names, &managed, &settled);
        let targets = selection.targets;

        // nothing goes to the parents here: a start by mistake must not ask them.
        // The close is noted, and the child asks from the window (`ask_for_app`).
        let notices = self.closer.enforce(Instant::now(), &targets, &crate::app_enforce::ProcSignals);
        self.note_closed(&notices, &targets, result).await;
        for n in notices {
            let lang = users.iter().find(|u| u.uid == n.uid).map_or("en", |u| u.language.as_str());
            let (title, body) = match n.reason {
                Reason::NeedsApproval => (
                    crate::i18n::notif_app_needs_approval_title(lang).to_string(),
                    crate::i18n::notif_app_needs_approval_body(lang, &n.app_name),
                ),
                Reason::Denied => (crate::i18n::notif_app_denied_title(lang).to_string(), crate::i18n::notif_app_closed_body(lang, &n.app_name)),
                Reason::Waiting => (
                    crate::i18n::notif_app_needs_approval_title(lang).to_string(),
                    crate::i18n::notif_app_waiting_body(lang, &n.app_name),
                ),
                Reason::BlockList => {
                    (crate::i18n::notif_app_block_list_title(lang, &n.app_name), crate::i18n::notif_app_block_list_body(lang).to_string())
                }
                Reason::Blocked => {
                    (crate::i18n::notif_group_blocked_title(lang, &n.group_name), crate::i18n::notif_app_closed_body(lang, &n.app_name))
                }
                Reason::Limit if n.closes_in > 0 => (
                    crate::i18n::notif_group_time_up_title(lang, &n.group_name),
                    crate::i18n::notif_app_closing_body(lang, &n.app_name, n.closes_in),
                ),
                Reason::Limit => {
                    (crate::i18n::notif_group_time_up_title(lang, &n.group_name), crate::i18n::notif_app_closed_body(lang, &n.app_name))
                }
            };
            tracing::info!("uid={}: app limit — {title}: {body}", n.uid);
            // "closes in N seconds": critical, so it shows over a full-screen game
            let style = if matches!(n.reason, Reason::Limit) && n.closes_in > 0 {
                crate::dbus::warning_style(0)
            } else {
                crate::dbus::NoticeStyle::PLAIN
            };
            let _ = self.app_notice_tx.send((n.uid, title, body, style));
        }
        selection.waiting_for_window
    }

    /// Keeps today's closes for the window, where the child can ask about them.
    async fn note_closed(&self, notices: &[crate::app_enforce::Notice], targets: &[crate::app_enforce::Target], result: &crate::app_usage::TickResult) {
        if notices.is_empty() {
            return;
        }
        let today = Local::now().date_naive().to_string();
        let now = chrono::Utc::now().timestamp();
        let db = self.db.lock().await;
        for n in notices {
            let Some(reason) = crate::closed_apps::reason_kept(n.reason) else { continue };
            let shown = result.names.get(&(n.uid, n.app_id.clone()));
            let group_id = (reason == "limit").then(|| targets.iter().find(|t| t.uid == n.uid && t.app_id == n.app_id).map(|t| t.key.clone())).flatten();
            let row = crate::db::ClosedAppRow {
                app_id: n.app_id.to_string(),
                name: n.app_name.clone(),
                icon: shown.and_then(|s| s.icon.clone()),
                categories: shown.map(|s| s.categories.clone()).unwrap_or_default(),
                reason: reason.into(),
                group_id,
                group_name: (reason == "limit").then(|| n.group_name.clone()),
                closed_at: now,
                asked_at: None,
                answer: None,
            };
            if let Err(e) = db.note_closed_app(n.uid, &today, &row) {
                tracing::warn!("Noting a closed app failed: {e}");
            }
        }
    }

    /// The child pressed "Ask" for an app in the window: send it, and keep it
    /// for re-sending until the parents decide.
    async fn ask_for_app(&mut self, req: common::messages::AppRequest) {
        let key = (req.local_uid, req.app_id.clone());
        let approval = self.db.lock().await.get_cached_app_approval(req.local_uid).ok().flatten();
        let known = approval.as_ref().is_some_and(|a| a.approved.contains(&req.app_id) && a.pending.is_some());
        if self.outstanding_requests.len() < MAX_OUTSTANDING_REQUESTS {
            self.outstanding_requests.insert(key.clone(), req.clone());
        }
        if self.awaiting.len() < MAX_OUTSTANDING_REQUESTS {
            self.awaiting.insert(key.clone(), req.categories.clone());
            if known {
                self.unarmed.insert(key.clone());
            }
        }
        self.requested.insert(key);
        if let Err(e) = ws_client::send(&self.outbound_tx, common::messages::MSG_APP_REQUEST, &req).await {
            tracing::warn!("Sending app request failed: {e}");
        }
    }

    /// Tells the child about a parent's decision on an app it asked for — only
    /// once the app may really run (see `app_enforce::decided`).
    async fn announce_decisions(&mut self, users: &[TrackedUser]) {
        use crate::app_enforce::Decision;
        if self.awaiting.is_empty() {
            return;
        }
        let approval: HashMap<u32, Option<common::models::AppApprovalConfig>> = users.iter().map(|u| (u.uid, u.approval.clone())).collect();
        let groups: HashMap<u32, Vec<common::models::AppGroupConfig>> = users.iter().map(|u| (u.uid, u.groups.clone())).collect();
        // a known app counts once the server shows it waiting (or can't say)
        self.unarmed.retain(|(uid, app)| match approval.get(uid) {
            Some(Some(a)) => a.pending.as_ref().is_some_and(|p| !p.contains(app)),
            Some(None) => false,
            None => true,
        });
        let armed: HashMap<(u32, String), Vec<String>> =
            self.awaiting.iter().filter(|(k, _)| !self.unarmed.contains(*k)).map(|(k, v)| (k.clone(), v.clone())).collect();
        for ((uid, app), decision) in crate::app_enforce::decided(&armed, &approval, &groups, &self.group_status) {
            self.awaiting.remove(&(uid, app.clone()));
            let lang = users.iter().find(|u| u.uid == uid).map_or("en", |u| u.language.as_str());
            let name = self.app_names.get(&(uid, app.clone())).cloned().unwrap_or_else(|| app.split_once(':').map_or(app.as_str(), |(_, n)| n).to_string());
            let (title, body) = match decision {
                Decision::Allowed => (crate::i18n::notif_app_approved_title(lang).to_string(), crate::i18n::notif_app_approved_body(lang, &name)),
                Decision::Denied => {
                    // the window says so instead of "waiting"
                    let today = Local::now().date_naive().to_string();
                    if let Err(e) = self.db.lock().await.set_app_answer(uid, &today, &app, "no") {
                        tracing::warn!("Noting the parents' answer failed: {e}");
                    }
                    (crate::i18n::notif_app_denied_title(lang).to_string(), crate::i18n::notif_app_denied_body(lang, &name))
                }
                Decision::Dropped => continue,
            };
            tracing::info!("uid={uid}: parent decided on {app}: {decision:?}");
            let _ = self.app_notice_tx.send((uid, title, body, crate::dbus::NoticeStyle::PLAIN));
        }
    }

    async fn store_app_usage(&self, result: &crate::app_usage::TickResult, today: &str) {
        if result.add.is_empty() {
            return;
        }
        let db = self.db.lock().await;
        for (uid, app, secs) in &result.add {
            let shown = result.names.get(&(*uid, app.clone()));
            let name = shown.map_or(app.name.as_str(), |s| s.name.as_str());
            let icon = shown.and_then(|s| s.icon.as_deref());
            let categories = shown.map(|s| s.categories.join(";")).unwrap_or_default();
            if let Err(e) = db.add_app_usage(*uid, today, &app.to_string(), name, icon, &categories, *secs) {
                tracing::warn!("Storing app usage failed: {e}");
                return;
            }
        }
        for (uid, group, secs) in &result.add_groups {
            if let Err(e) = db.add_group_usage(*uid, today, group, *secs) {
                tracing::warn!("Storing group usage failed: {e}");
                return;
            }
        }
    }

    /// Recomputes remaining time per limited group from this machine's group
    /// time, the last known time on other computers and the cached limits.
    async fn update_group_status(&mut self, users: &[TrackedUser], today: &str, in_use: &HashMap<u32, HashSet<String>>) {
        let weekday = Local::now().weekday().num_days_from_monday() as u8;
        let db = self.db.lock().await;
        let mut status = HashMap::new();
        let no_groups = HashSet::new();
        for u in users {
            let local = db.get_group_usage(u.uid, today).unwrap_or_default();
            let elsewhere = db.get_group_elsewhere(u.uid, today).unwrap_or_default();
            let adjustments: HashMap<String, i32> = u.groups.iter().map(|g| (g.id.clone(), g.adjustment_today)).collect();
            let s = crate::app_limits::group_status(&u.groups, weekday, &local, &elsewhere, &adjustments, &u.language);
            let before = self.group_status.get(&u.uid);
            for g in s.iter().filter(|g| g.exhausted()) {
                let was = before.and_then(|b| b.iter().find(|o| o.group_id == g.group_id)).is_some_and(|o| o.exhausted());
                if !was {
                    tracing::info!("uid={}: app group '{}' has no time left today", u.uid, g.name);
                }
            }
            let thresholds = db.get_cached_enforcement(u.uid).map(|e| e.warning_thresholds).unwrap_or_default();
            let warned = self.group_warned.entry(u.uid).or_default();
            for (group_id, left) in crate::app_limits::due_warnings(&s, in_use.get(&u.uid).unwrap_or(&no_groups), &thresholds, warned) {
                let Some(g) = s.iter().find(|g| g.group_id == group_id) else { continue };
                tracing::info!("uid={}: app group '{}' — {left}m left", u.uid, g.name);
                // the group's apps close when its time is up: the last warnings say to save
                let body = if left <= crate::dbus::CRITICAL_WARNING_MINUTES {
                    crate::i18n::notif_group_warning_save_body(&u.language, left)
                } else {
                    crate::i18n::notif_group_warning_body(&u.language, left)
                };
                let _ = self.app_notice_tx.send((u.uid, g.name.clone(), body, crate::dbus::warning_style(left)));
            }
            if let Some(handle) = &self.status_handle {
                let views = crate::app_limits::group_views(&u.groups, weekday, &local, &elsewhere, &u.language);
                let apps = crate::app_limits::app_views(&u.groups, &db.get_app_usage_day(u.uid, today).unwrap_or_default());
                handle.update_breakdown(u.uid, views, apps).await;
            }
            status.insert(u.uid, s);
        }
        self.group_status = status;
    }

    async fn handle_connection_event(&mut self, event: ConnectionEvent) -> Result<()> {
        match event {
            ConnectionEvent::Connected => {
                tracing::info!("Connection established — running reconnect sequence");
                {
                    let db = self.db.lock().await;
                    db.set_agent_mode(AgentMode::Online)?;
                }
                // The hello must be the first message on a connection: the server
                // drops one that starts with anything else, and ws_client discards
                // whatever is sent before it.
                self.send_agent_hello().await?;
                // requests sent while disconnected may be lost: ask again when the app runs
                self.requested.clear();
                for (key, req) in &self.outstanding_requests {
                    self.requested.insert(key.clone());
                    if let Err(e) = ws_client::send(&self.outbound_tx, common::messages::MSG_APP_REQUEST, req).await {
                        tracing::warn!("Re-sending app request failed: {e}");
                    }
                }
                self.send_usage_sync().await?;
                self.send_user_list_update().await?;
                if self.app_tracker.is_some() {
                    let yesterday = (Local::now().date_naive() - chrono::Duration::days(1)).to_string();
                    if let Err(e) = self.send_app_usage_sync(Some(&yesterday)).await {
                        tracing::warn!("App usage sync failed: {e}");
                    }
                }
            }
            ConnectionEvent::Disconnected => {
                tracing::warn!("Connection lost — switching to offline mode");
                let db = self.db.lock().await;
                db.set_agent_mode(AgentMode::Offline)?;
            }
        }
        Ok(())
    }

    async fn handle_session_event(
        &self,
        event: SessionEvent,
        session_states: &mut SessionStates,
        active_since: &mut HashMap<u32, Option<Instant>>,
    ) {
        match event {
            SessionEvent::StartupSnapshot { sessions } => {
                let db = self.db.lock().await;
                if let Err(e) = db.reconcile_sessions(&sessions) {
                    tracing::warn!("Session reconciliation failed: {e}");
                }
            }
            SessionEvent::SessionStarted { uid, session_id } => {
                let was_counting = uid_is_counting(session_states, uid);
                let db = self.db.lock().await;
                let _ = db.upsert_session(uid, &session_id, true);
                drop(db);
                session_states.entry(uid).or_default()
                    .insert(session_id, SessionUsageState::default());
                let is_counting = uid_is_counting(session_states, uid);
                update_usage_timer(uid, was_counting, is_counting, active_since);
            }
            SessionEvent::SessionEnded { uid, session_id } => {
                let was_counting = uid_is_counting(session_states, uid);
                let db = self.db.lock().await;
                let _ = db.remove_session(uid, &session_id);
                drop(db);
                if let Some(states) = session_states.get_mut(&uid) {
                    states.remove(&session_id);
                    if states.is_empty() {
                        session_states.remove(&uid);
                    }
                }
                if !session_states.contains_key(&uid) {
                    active_since.remove(&uid);
                } else {
                    let is_counting = uid_is_counting(session_states, uid);
                    update_usage_timer(uid, was_counting, is_counting, active_since);
                }
            }
            SessionEvent::StateChanged { uid, session_id, state } => {
                let known = session_states.get(&uid)
                    .map(|states| states.contains_key(&session_id))
                    .unwrap_or(false);
                if !known {
                    tracing::debug!("Ignoring state update for ended session uid={uid} session={session_id}");
                    return;
                }
                let was_counting = uid_is_counting(session_states, uid);
                let db = self.db.lock().await;
                let _ = db.upsert_session(uid, &session_id, state.idle != Some(false));
                drop(db);
                session_states.entry(uid).or_default().insert(session_id, state);
                let is_counting = uid_is_counting(session_states, uid);
                update_usage_timer(uid, was_counting, is_counting, active_since);
            }
            SessionEvent::PrepareForSleep { suspend: true } => {
                for val in active_since.values_mut() {
                    *val = None;
                }
            }
            SessionEvent::PrepareForSleep { suspend: false } => {
                active_since.clear();
                for (&uid, states) in session_states.iter() {
                    let since = uid_counts_usage(states.values()).then(Instant::now);
                    active_since.insert(uid, since);
                }
            }
        }
    }

    async fn handle_server_message(&mut self, msg: ServerMessage) -> Result<()> {
        match msg {
            ServerMessage::NotifyUser(n) => {
                tracing::info!("Received notify_user for uid={}: {}", n.local_uid, n.summary);
                let uid = n.local_uid;
                let summary = n.summary.clone();
                let body = n.body.clone();
                tokio::spawn(async move {
                    if let Err(e) = crate::dbus::send_desktop_notification(uid, &summary, &body).await {
                        tracing::warn!("Desktop notification failed for uid={uid}: {e}");
                    }
                });
            }
            ServerMessage::ConfigPush(push) => {
                tracing::info!("Received config_push v{}", push.config_version);
                let today = chrono::Local::now().date_naive().to_string();

                // Snapshot state before applying so we can detect what changed.
                let snapshots: Vec<(u32, Vec<_>, i32)> = {
                    let db = self.db.lock().await;
                    push.users.iter().map(|u| {
                        let schedules = db.get_cached_schedules(u.local_uid).unwrap_or_default();
                        let adj = db.get_cached_adjustment(u.local_uid, &today).unwrap_or(0);
                        (u.local_uid, schedules, adj)
                    }).collect()
                };

                let old_groups: HashMap<u32, Vec<common::models::AppGroupConfig>> = {
                    let db = self.db.lock().await;
                    push.users.iter().map(|u| (u.local_uid, db.get_cached_app_groups(u.local_uid, &today).unwrap_or_default())).collect()
                };

                // Users whose session a lock may not end ("keep apps running", or a
                // parent's lock) and for whom this push takes that away.
                let released: Vec<u32> = {
                    let db = self.db.lock().await;
                    push.users.iter()
                        .filter(|u| !u.preserve_tasks_on_lock && u.parent_lock.is_none())
                        .filter(|u| db.get_cached_enforcement(u.local_uid)
                            .is_ok_and(|e| e.preserve_tasks_on_lock || e.parent_lock.is_some()))
                        .map(|u| u.local_uid)
                        .collect()
                };

                {
                    let db = self.db.lock().await;
                    db.apply_config_push(&push.users)?;
                    db.save_config_version(push.config_version)?;
                }

                // Decided requests are no longer outstanding.
                for u in &push.users {
                    if let Some(a) = &u.app_approval {
                        self.outstanding_requests
                            .retain(|(uid, app), _| *uid != u.local_uid || !(a.approved.contains(app) || a.denied.contains(app)));
                    } else {
                        self.outstanding_requests.retain(|(uid, _), _| *uid != u.local_uid); // mode turned off
                    }
                }

                // Tell the child about extra (or less) time for an app group.
                for u in &push.users {
                    let lang = u.language.clone();
                    for g in &u.app_groups {
                        let before = old_groups
                            .get(&u.local_uid)
                            .and_then(|o| o.iter().find(|o| o.id == g.id))
                            .map_or(0, |o| o.adjustment_today);
                        let delta = g.adjustment_today - before;
                        if delta == 0 || g.daily_limits.is_empty() {
                            continue;
                        }
                        let (uid, title, body) = (
                            u.local_uid,
                            crate::i18n::group_name(g.builtin.as_deref(), &g.name, &lang),
                            crate::i18n::notif_group_extra_body(&lang, delta),
                        );
                        tracing::info!("uid={uid}: app group '{title}' adjusted by {delta} min");
                        // takes the place of the group's last warning
                        let _ = self.app_notice_tx.send((uid, title, body, crate::dbus::NoticeStyle::PLAIN));
                    }
                }

                // A lock already armed for them has to end the session after all, if they
                // are still locked at the next update. The lock is not forgotten here:
                // if they are allowed again (extra time, unlock), the screen has to open.
                self.restart_lock.get_mut().expect("not poisoned").extend(released);

                // Refresh web filter rules with the new blocklists.
                {
                    let uid_configs: Vec<(u32, Vec<String>)> = push.users.iter()
                        .map(|u| (u.local_uid, u.blocked_domains.clone()))
                        .collect();
                    if let Err(e) = self.web_filter.apply(&uid_configs).await {
                        tracing::warn!("Web filter config_push apply failed: {e}");
                    }
                }

                // Notify users about what changed.
                for (u, (uid, old_schedules, old_adj)) in push.users.iter().zip(snapshots) {
                    let new_adj = u.adjustments_today;

                    // Normalise schedules to a comparable form.
                    let mut old_sig: Vec<_> = old_schedules.iter()
                        .map(|s| (s.day_of_week, s.start_time.clone(), s.end_time.clone()))
                        .collect();
                    let mut new_sig: Vec<_> = u.schedules.iter()
                        .map(|s| (s.day_of_week,
                                  s.start_time.format("%H:%M").to_string(),
                                  s.end_time.format("%H:%M").to_string()))
                        .collect();
                    old_sig.sort_unstable();
                    new_sig.sort_unstable();

                    let schedule_changed = old_sig != new_sig;
                    let adj_delta = new_adj - old_adj;

                    let lang = u.language.clone();

                    if schedule_changed {
                        let lang2 = lang.clone();
                        tokio::spawn(async move {
                            let _ = crate::dbus::send_desktop_notification(
                                uid,
                                crate::i18n::notif_schedule_title(&lang2),
                                crate::i18n::notif_schedule_updated(&lang2),
                            ).await;
                        });
                    }

                    if adj_delta != 0 {
                        // Calculate remaining after adjustment.
                        let dow = chrono::Local::now().date_naive()
                            .weekday()
                            .num_days_from_monday() as u8;
                        let limit = u.daily_limits.iter()
                            .find(|l| l.day_of_week == dow)
                            .map(|l| l.allowed_minutes as i32)
                            .unwrap_or(1440);
                        let used_min = {
                            let db = self.db.lock().await;
                            (db.counted_usage_seconds(uid, &today).unwrap_or(0) / 60) as i32
                        };
                        let remaining = (limit + new_adj - used_min).max(0);
                        let reason = u.adjustment_message.clone();

                        if adj_delta > 0 {
                            let body = crate::i18n::notif_added_body(
                                &lang, adj_delta, remaining, reason.as_deref(),
                            );
                            let title = crate::i18n::notif_schedule_title(&lang).to_string();
                            tokio::spawn(async move {
                                crate::dbus::send_time_notice(uid, crate::dbus::TIME_CHANNEL, &title, &body, crate::dbus::NoticeStyle::PLAIN).await;
                            });
                        } else {
                            let removed = -adj_delta;
                            let body = crate::i18n::notif_reduced_body(
                                &lang, removed, remaining, reason.as_deref(),
                            );
                            let title = crate::i18n::notif_schedule_title(&lang).to_string();
                            tokio::spawn(async move {
                                crate::dbus::send_time_notice(uid, crate::dbus::TIME_CHANNEL, &title, &body, crate::dbus::NoticeStyle::PLAIN).await;
                            });
                        }
                    }
                }
            }
            ServerMessage::RemainingUpdate(update) => {
                for entry in &update.users {
                    for reply in self.pending_logins.remove(&entry.local_uid).unwrap_or_default() {
                        let _ = reply.send(entry.enforce.clone());
                    }
                }
                {
                    let db = self.db.lock().await;
                    let today = Local::now().date_naive().to_string();
                    for entry in &update.users {
                        db.upsert_server_remaining(
                            entry.local_uid,
                            entry.remaining_minutes,
                            enforce_str(entry.enforce.clone()),
                        )?;
                        db.set_pass(entry.local_uid, &today, entry.pass_remaining_seconds)?;
                        db.set_time_request(entry.local_uid, &today, entry.time_request.as_ref())?;
                        // group time on the child's other computers (app limits)
                        if let Err(e) = db.save_group_elsewhere(entry.local_uid, &today, &entry.group_usage_elsewhere) {
                            tracing::warn!("Caching group usage failed: {e}");
                        }
                    }
                }
                if let Some(ref handle) = self.status_handle {
                    let db = self.db.lock().await;
                    for entry in &update.users {
                        let lang = db.get_cached_enforcement(entry.local_uid)
                            .map(|e| e.language)
                            .unwrap_or_else(|_| "en".to_string());
                        handle.update_uid(
                            entry.local_uid,
                            entry.remaining_minutes as i64 * 60,
                            enforce_str(entry.enforce.clone()),
                            &lang,
                            entry.limit_today_minutes.is_some()
                                || entry.current_window_ends_at.is_some(),
                            crate::status_dbus::TotalUpdate {
                                used_seconds: entry.used_today_minutes as u64 * 60,
                                limit_seconds: entry.limit_today_minutes.map(|l| {
                                    (l as i64 + entry.adjustments_today_minutes as i64).max(0) as u64 * 60
                                }),
                                window_ends_at: entry.current_window_ends_at.map(|t| t.format("%H:%M").to_string()),
                            },
                        ).await;
                    }
                }

                for entry in &update.users {
                    if entry.enforce == EnforceAction::Lock {
                        let is_new = self.arm_lock(entry.local_uid).await;
                        if is_new {
                            // Log the reason so it shows up in journalctl.
                            let uid = entry.local_uid;
                            let parent_locked = self.db.lock().await
                                .get_cached_enforcement(uid)
                                .map(|e| e.parent_locked_now())
                                .unwrap_or(false);
                            if parent_locked {
                                tracing::info!("Locking uid={uid}: locked by a parent (#28)");
                            } else if entry.current_window_ends_at.is_none() {
                                let next = entry.next_window_starts_at
                                    .map(|t| format!("{}", t.format("%H:%M")))
                                    .unwrap_or_else(|| "none today".to_string());
                                tracing::info!(
                                    "Locking uid={uid}: outside allowed schedule window \
                                     (next window starts: {next}, \
                                     daily time remaining: {} min)",
                                    entry.remaining_minutes
                                );
                            } else {
                                tracing::info!(
                                    "Locking uid={uid}: daily time limit reached \
                                     (used: {} min, limit: {} min, adjustments: {} min)",
                                    entry.used_today_minutes,
                                    entry.limit_today_minutes.unwrap_or(1440),
                                    entry.adjustments_today_minutes,
                                );
                            }

                            // First lock: notify and lock, then follow the configured session behavior.
                            // Terminating mode rearms after the grace period; preserving mode stays armed.
                            let locked_uids = self.locked_uids.clone();
                            let db = self.db.clone();
                            tokio::spawn(async move {
                                let rearm = match execute_lock(uid, &db, &locked_uids).await {
                                    Ok(rearm) => rearm,
                                    Err(e) => {
                                        tracing::error!("Lock failed for uid={uid}: {e}");
                                        true
                                    }
                                };
                                if rearm {
                                    locked_uids.lock().await.remove(&uid);
                                }
                            });
                        } else {
                            // Lock flow already armed — silently re-lock in case the user bypassed
                            // the lock screen, without resetting a grace timer that may be running.
                            let uid = entry.local_uid;
                            tracing::info!("Re-locking uid={uid}: session remains active while blocked");
                            let db = self.db.clone();
                            tokio::spawn(async move {
                                if let Err(e) = relock(uid, &db).await {
                                    tracing::warn!("Re-lock failed for uid={uid}: {e}");
                                }
                            });
                        }
                    } else {
                        // Warn or Allow: if we locked this uid earlier, unlock the screen now.
                        forget_sign_out(entry.local_uid);
                        self.restart_lock.get_mut().expect("not poisoned").remove(&entry.local_uid);
                        if self.locked_uids.lock().await.remove(&entry.local_uid) {
                            let uid = entry.local_uid;
                            let db = self.db.clone();
                            tokio::spawn(async move {
                                let session_ids = db.lock().await
                                    .get_all_session_ids(uid)
                                    .unwrap_or_default();
                                if !session_ids.is_empty() {
                                    if let Err(e) = crate::dbus::unlock_sessions(&session_ids).await {
                                        tracing::warn!("Unlock failed for uid={uid}: {e}");
                                    } else {
                                        tracing::info!("Unlocked sessions for uid={uid} (time granted)");
                                    }
                                }
                            });
                        }
                        if entry.enforce == EnforceAction::Warn {
                            let uid = entry.local_uid;
                            let remaining = entry.remaining_minutes;
                            tracing::warn!("uid={uid} has {remaining} minutes remaining");
                            // nobody to tell before they are logged in (a login
                            // check, #40); telling no one would use the warning up
                            let logged_in = self.db.lock().await.get_all_session_ids(uid).is_ok_and(|s| !s.is_empty());
                            if logged_in {
                                self.fire_threshold_notifications(uid, remaining).await;
                            }
                        } else {
                            // Allow — clear notified set so thresholds re-arm if time is added later.
                            self.notified_thresholds.remove(&entry.local_uid);
                        }
                    }
                }
            }
            ServerMessage::LockNow(lock) => {
                let uid = lock.local_uid;
                let is_new = self.arm_lock(uid).await;
                if is_new {
                    tracing::info!("Locking uid={uid}: manual lock requested by administrator");
                    let db = self.db.clone();
                    let locked_uids = self.locked_uids.clone();
                    tokio::spawn(async move {
                        let rearm = match execute_lock(uid, &db, &locked_uids).await {
                            Ok(rearm) => rearm,
                            Err(e) => {
                                tracing::error!("lock_now failed for uid={uid}: {e}");
                                true
                            }
                        };
                        if rearm {
                            locked_uids.lock().await.remove(&uid);
                        }
                    });
                } else {
                    tracing::info!("Re-locking uid={uid}: lock_now while grace/preserve already armed");
                    let db = self.db.clone();
                    tokio::spawn(async move {
                        if let Err(e) = relock(uid, &db).await {
                            tracing::warn!("Re-lock for lock_now failed for uid={uid}: {e}");
                        }
                    });
                }
            }
            ServerMessage::ConfigReload => {
                tracing::info!("Received config_reload — re-sending agent_hello");
                self.send_agent_hello().await?;
            }
            ServerMessage::Unpair => {
                tracing::info!("Received unpair from server — resetting pairing state and restarting");
                let db = self.db.lock().await;
                db.reset_pairing()?;
                drop(db);
                std::process::exit(0);
            }
            ServerMessage::Unknown(t) => {
                tracing::debug!("Unknown message type from server: {t}");
            }
            ServerMessage::PairingAccepted(_) => {}
            ServerMessage::FetchLogs => {
                let lines = collect_recent_logs();
                let msg = WssMessage::new(
                    common::messages::MSG_LOG_RESPONSE,
                    &common::messages::LogResponse { lines },
                )?;
                self.outbound_tx.send(msg).await?;
            }
            ServerMessage::UpdateAgent => {
                tracing::warn!("╔══════════════════════════════════════════════════════╗");
                tracing::warn!("║  REMOTE UPDATE: server requested automatic update    ║");
                tracing::warn!("║  Downloading latest release from GitHub and          ║");
                tracing::warn!("║  installing as root via install.sh --update          ║");
                tracing::warn!("╚══════════════════════════════════════════════════════╝");
                // A failed earlier run must not block this one: drop its unit if
                // it is still loaded, and let this one be collected even if it fails.
                let _ = tokio::process::Command::new("systemctl")
                    .args(["reset-failed", "screenguard-update.service"])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .await;
                match tokio::process::Command::new("systemd-run")
                    .args([
                        "--no-block",
                        "--collect",
                        "--unit=screenguard-update",
                        "/bin/bash", "-c",
                        &format!("curl -fsSL {UPDATE_SCRIPT_URL} | bash -s -- --update"),
                    ])
                    .spawn()
                {
                    Ok(_) => tracing::warn!("Remote update script launched — agent will restart when complete"),
                    Err(e) => tracing::error!("Failed to launch remote update script: {e}"),
                }
            }
        }
        Ok(())
    }

    /// Someone is at the login screen or lock screen (#40). Online, the server is
    /// asked how things stand now: what it last sent may be from before the user
    /// logged out. Dropping the reply lets the caller fall back to local rules.
    async fn ask_about_login(&mut self, check: crate::status_dbus::LoginCheck) -> Result<()> {
        if self.db.lock().await.get_agent_mode()? != AgentMode::Online {
            return Ok(());
        }
        let user = HeartbeatUser { local_uid: check.uid, active_seconds_since_last: 0, idle: true, session_count: 0 };
        self.pending_logins.entry(check.uid).or_default().push(check.reply);
        ws_client::send(&self.outbound_tx, MSG_HEARTBEAT, &Heartbeat { users: vec![user] }).await
    }

    /// Marks `uid` as locked by the agent. True if the lock flow has to be started:
    /// it isn't armed yet, or it must start over (see `restart_lock`).
    async fn arm_lock(&self, uid: u32) -> bool {
        let restart = self.restart_lock.lock().expect("not poisoned").remove(&uid);
        self.locked_uids.lock().await.insert(uid) || restart
    }

    async fn fire_threshold_notifications(&mut self, uid: u32, remaining: i32) {
        let (thresholds, language, preserve_tasks) = {
            let db = self.db.lock().await;
            db.get_cached_enforcement(uid)
                .map(|e| (e.warning_thresholds, e.language, e.preserve_tasks_on_lock))
                .unwrap_or_default()
        };
        let notified = self.notified_thresholds.entry(uid).or_default();
        if !due_total_warning(&thresholds, remaining, notified) {
            return;
        }
        tracing::info!("uid={uid}: warning threshold reached — {remaining}m remaining");
        let title = crate::i18n::notif_warning_title(&language).to_string();
        // the last warnings say to save when time's up will end the session
        let body = if remaining <= crate::dbus::CRITICAL_WARNING_MINUTES && !preserve_tasks {
            crate::i18n::notif_warning_save_body(&language, remaining)
        } else {
            crate::i18n::notif_warning_body(&language, remaining)
        };
        let style = crate::dbus::warning_style(remaining);
        tokio::spawn(async move {
            crate::dbus::send_time_notice(uid, crate::dbus::TIME_CHANNEL, &title, &body, style).await;
        });
    }

    async fn send_heartbeat(
        &self,
        session_states: &SessionStates,
        active_since: &mut HashMap<u32, Option<Instant>>,
        online: bool,
        today: &str,
    ) -> Result<()> {
        let managed_uids = {
            let db = self.db.lock().await;
            db.get_managed_uids()?
        };

        let interval_secs = self.heartbeat_interval.as_secs();
        let mut hb_users = Vec::new();
        // Users this agent has locked itself because their time is up. They must not
        // count, whatever logind says: the counting rule trusts LockedHint, but only
        // some screen lockers set it (GNOME and KDE do; hyprlock, swaylock,
        // light-locker or Cinnamon on X11 typically don't). With "keep apps and tasks
        // running" the locked session stays alive, so used time kept climbing (#30).
        let locked = self.locked_uids.lock().await.clone();

        for uid in &managed_uids {
            let uid = *uid;
            let session_count = session_states.get(&uid)
                .map(|states| states.len() as u32)
                .unwrap_or(0);

            if session_count == 0 {
                continue;
            }

            let locked_by_agent = locked.contains(&uid);
            let (active_secs, idle) = match active_since.get(&uid) {
                Some(Some(_)) if locked_by_agent => (0, true),
                Some(Some(since)) => (since.elapsed().as_secs().min(interval_secs) as u32, false),
                Some(None) | None => (0, true),
            };

            if active_secs > 0 {
                let db = self.db.lock().await;
                db.add_usage_seconds(uid, today, active_secs as u64)?;
                db.use_pass(uid, today, active_secs as u64)?;
            }

            if let Some(Some(since)) = active_since.get_mut(&uid) {
                // while locked, keep the timer at "now" so the locked minutes are never
                // counted later, once more time is granted and the lock lifts
                *since = if locked_by_agent {
                    Instant::now()
                } else {
                    advance_usage_timer(*since, active_secs, self.heartbeat_interval)
                };
            }

            hb_users.push(HeartbeatUser {
                local_uid: uid,
                active_seconds_since_last: active_secs,
                idle,
                session_count,
            });
        }

        if hb_users.is_empty() {
            // No managed uid has an active session — nothing to report, but the
            // connection must not go fully silent: the server force-closes it after
            // WS_IDLE_TIMEOUT of no inbound messages at all, and every reconnect
            // re-syncs today's cumulative usage total (see #13). An empty heartbeat
            // is a normal no-op server-side and just keeps the connection alive.
            if online {
                ws_client::send(&self.outbound_tx, MSG_HEARTBEAT, &Heartbeat { users: Vec::new() })
                    .await?;
            }
            return Ok(());
        }

        if online {
            ws_client::send(&self.outbound_tx, MSG_HEARTBEAT, &Heartbeat { users: hb_users })
                .await?;
        } else {
            for hb_user in &hb_users {
                let uid = hb_user.local_uid;
                let action = evaluate_enforcement(uid, &self.db, false).await?;
                match action {
                    EnforceAction::Lock => {
                        let is_new = self.arm_lock(uid).await;
                        if is_new {
                            tracing::info!("Locking uid={uid}: offline enforcement triggered (server unreachable)");
                            let db = self.db.clone();
                            let locked_uids = self.locked_uids.clone();
                            tokio::spawn(async move {
                                let rearm = match execute_lock(uid, &db, &locked_uids).await {
                                    Ok(rearm) => rearm,
                                    Err(e) => {
                                        tracing::error!("Offline lock failed for uid={uid}: {e}");
                                        true
                                    }
                                };
                                if rearm {
                                    locked_uids.lock().await.remove(&uid);
                                }
                            });
                        } else {
                            let db = self.db.clone();
                            tokio::spawn(async move {
                                if let Err(e) = relock(uid, &db).await {
                                    tracing::warn!("Offline re-lock failed for uid={uid}: {e}");
                                }
                            });
                        }
                    }
                    EnforceAction::Warn => {
                        tracing::warn!("uid={uid} is approaching their limit (offline mode)");
                    }
                    EnforceAction::Allow => {
                        forget_sign_out(uid);
                        self.restart_lock.lock().expect("not poisoned").remove(&uid);
                        if self.locked_uids.lock().await.remove(&uid) {
                            let db = self.db.clone();
                            tokio::spawn(async move {
                                let session_ids = db.lock().await
                                    .get_all_session_ids(uid)
                                    .unwrap_or_default();
                                if !session_ids.is_empty() {
                                    if let Err(e) = crate::dbus::unlock_sessions(&session_ids).await {
                                        tracing::warn!("Offline unlock failed for uid={uid}: {e}");
                                    }
                                }
                            });
                        }
                    }
                }
            }
        }

        Ok(())
    }

    async fn send_agent_hello(&self) -> Result<()> {
        let config_version = {
            let db = self.db.lock().await;
            db.get_config_version()?
        };

        ws_client::send(
            &self.outbound_tx,
            MSG_AGENT_HELLO,
            &AgentHello {
                machine_id: read_machine_id(),
                hostname: gethostname(),
                timezone: local_timezone(),
                agent_version: self.agent_version.clone(),
                last_config_version: config_version,
                capabilities: {
                    let db = self.db.lock().await;
                    let mut caps = Vec::new();
                    if db.get_capability("web_filter").unwrap_or(None).unwrap_or(false) {
                        caps.push("web_filter".to_string());
                    }
                    if self.app_tracker.is_some() {
                        caps.push("app_usage".to_string());
                    }
                    caps.push("pass".to_string());
                    caps.push("time_request".to_string());
                    caps
                },
                cloud_account: self.cloud_account.clone(),
            },
        )
        .await
    }

    async fn send_user_list_update(&self) -> Result<()> {
        let users = scan_local_users(self.min_uid).unwrap_or_default();
        ws_client::send(
            &self.outbound_tx,
            MSG_USER_LIST_UPDATE,
            &UserListUpdate { users, removed_uids: vec![] },
        )
        .await
    }

    /// Sends per-app day totals (unsynced rows, plus all rows since
    /// `resend_since` after a reconnect). Old servers ignore the message type.
    async fn send_app_usage_sync(&self, resend_since: Option<&str>) -> Result<()> {
        let (rows, group_rows) = {
            let db = self.db.lock().await;
            (db.get_unsynced_app_usage(resend_since)?, db.get_unsynced_group_usage(resend_since)?)
        };
        // group totals go with the first message (they're few)
        let mut groups: Vec<_> = group_rows
            .iter()
            .filter_map(|r| {
                Some(GroupUsageEntry { local_uid: r.local_uid, date: r.date.parse().ok()?, group_id: r.group_id.clone(), seconds_total: r.seconds })
            })
            .collect();
        if rows.is_empty() && !groups.is_empty() {
            ws_client::send(&self.outbound_tx, MSG_APP_USAGE_SYNC, &AppUsageSync { entries: Vec::new(), groups }).await?;
            groups = Vec::new();
        }
        for chunk in rows.chunks(APP_SYNC_CHUNK) {
            let entries = chunk
                .iter()
                .filter_map(|r| {
                    Some(AppUsageEntry {
                        local_uid: r.local_uid,
                        date: r.date.parse().ok()?,
                        app_id: r.app_id.clone(),
                        display_name: r.display_name.clone(),
                        icon: r.icon.clone(),
                        categories: r.categories.split(';').filter(|c| !c.is_empty()).map(str::to_string).collect(),
                        seconds_total: r.seconds,
                    })
                })
                .collect();
            let groups = std::mem::take(&mut groups);
            ws_client::send(&self.outbound_tx, MSG_APP_USAGE_SYNC, &AppUsageSync { entries, groups }).await?;
            let db = self.db.lock().await;
            for r in chunk {
                db.mark_app_usage_synced(r)?;
            }
        }
        let db = self.db.lock().await;
        for r in &group_rows {
            db.mark_group_usage_synced(r)?;
        }
        Ok(())
    }

    pub async fn send_usage_sync(&self) -> Result<()> {
        let unsynced = {
            let db = self.db.lock().await;
            db.get_unsynced_usage()?
        };

        if unsynced.is_empty() {
            return Ok(());
        }

        let usage: Vec<UsageEntry> = {
            let db = self.db.lock().await;
            unsynced
                .iter()
                .filter_map(|(uid, date, secs)| {
                    date.parse::<NaiveDate>().ok().map(|d| UsageEntry {
                        local_uid: *uid,
                        date: d,
                        used_seconds: *secs,
                        pass_seconds: db.pass_used(*uid, date).unwrap_or(0),
                    })
                })
                .collect()
        };

        ws_client::send(&self.outbound_tx, MSG_USAGE_SYNC, &UsageSync { usage }).await?;

        let db = self.db.lock().await;
        for (uid, date, _) in &unsynced {
            db.mark_usage_synced(*uid, date)?;
        }
        db.update_last_sync()?;
        Ok(())
    }

    async fn maybe_rescan_users(&self, known_users: &mut HashMap<u32, LocalUser>) -> Result<()> {
        let current = scan_local_users(self.min_uid).unwrap_or_default();
        let (_added, removed_uids) = diff_users(known_users, &current);

        if _added.is_empty() && removed_uids.is_empty() {
            return Ok(());
        }

        ws_client::send(
            &self.outbound_tx,
            MSG_USER_LIST_UPDATE,
            &UserListUpdate { users: current.clone(), removed_uids },
        )
        .await?;
        *known_users = users_to_map(&current);
        Ok(())
    }

    async fn check_cache_ttl_warning(&self) {
        let offline_since = {
            let db = self.db.lock().await;
            db.get_offline_since().unwrap_or(None)
        };
        if let Some(since_ts) = offline_since {
            let offline_hours =
                (chrono::Utc::now().timestamp() - since_ts) as u64 / 3600;
            if offline_hours >= self.cache_ttl_hours {
                tracing::warn!(
                    "Agent has been offline for {offline_hours}h (TTL is {}h). \
                     Continuing to enforce cached rules.",
                    self.cache_ttl_hours
                );
            }
        }
    }
}

fn enforce_str(action: EnforceAction) -> &'static str {
    match action {
        EnforceAction::Allow => "allow",
        EnforceAction::Warn => "warn",
        EnforceAction::Lock => "lock",
    }
}

fn gethostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "unknown".to_string())
}

fn read_machine_id() -> String {
    std::fs::read_to_string("/etc/machine-id")
        .or_else(|_| std::fs::read_to_string("/var/lib/dbus/machine-id"))
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| uuid::Uuid::new_v4().to_string())
}

/// Best-effort detection of the host's IANA timezone name (e.g. `Europe/Warsaw`).
///
/// The server evaluates schedule windows, the daily-limit weekday, and the
/// usage-counter rollover in whatever zone the agent reports here, so a wrong
/// answer silently shifts enforcement away from the user's wall clock.
fn local_timezone() -> String {
    // Debian/Ubuntu style: plain text file.
    if let Ok(s) = std::fs::read_to_string("/etc/timezone") {
        let s = s.trim().to_string();
        if !s.is_empty() {
            tracing::info!("Detected system timezone {s} (from /etc/timezone)");
            return s;
        }
    }
    // systemd/Fedora/RHEL/Arch style: /etc/localtime is a symlink into a
    // zoneinfo tree. `timedatectl set-timezone` writes a *relative* link
    // (`../usr/share/zoneinfo/Europe/Warsaw`), and the path may be
    // `/usr/lib/zoneinfo/` on some distros, so match on the last `zoneinfo/`
    // segment rather than a fixed absolute prefix. Also handles multi-segment
    // zones such as `America/Argentina/Buenos_Aires`.
    if let Ok(path) = std::fs::read_link("/etc/localtime") {
        let s = path.to_string_lossy();
        if let Some(idx) = s.rfind("zoneinfo/") {
            let tz = s[idx + "zoneinfo/".len()..].trim_matches('/').to_string();
            if !tz.is_empty() {
                tracing::info!("Detected system timezone {tz} (from /etc/localtime)");
                return tz;
            }
        }
    }
    // Older Fedora/RHEL ship /etc/localtime as a plain copy, not a symlink, so
    // the read_link above fails outright — ask systemd directly.
    if let Ok(out) = std::process::Command::new("timedatectl")
        .args(["show", "-p", "Timezone", "--value"])
        .output()
    {
        if out.status.success() {
            let tz = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !tz.is_empty() && tz != "n/a" {
                tracing::info!("Detected system timezone {tz} (from timedatectl)");
                return tz;
            }
        }
    }
    tracing::warn!(
        "Could not detect system timezone from /etc/timezone, /etc/localtime, or \
         timedatectl — falling back to UTC. Schedule windows, the daily-limit \
         weekday, and usage rollover will all be evaluated in UTC. \
         Fix with: timedatectl set-timezone <your-timezone>"
    );
    "UTC".to_string()
}

fn collect_recent_logs() -> Vec<String> {
    let output = std::process::Command::new("journalctl")
        .args(["-u", "screenguard-agent", "-n", "50", "--no-pager", "--output=short-iso"])
        .output();
    match output {
        Ok(out) => String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| l.to_string())
            .collect(),
        Err(e) => vec![format!("Failed to read journal: {e}")],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::models::{UserConfig, UserStatus};
    use uuid::Uuid;

    fn user_config(uid: u32) -> UserConfig {
        UserConfig {
            local_uid: uid,
            profile_id: Uuid::new_v4(),
            status: UserStatus::Managed,
            schedules: Vec::new(),
            daily_limits: Vec::new(),
            adjustments_today: 0,
            adjustment_message: None,
            lockout_grace_minutes: 5,
            preserve_tasks_on_lock: false,
            warning_thresholds_minutes: vec![15, 5, 1],
            language: "en".to_string(),
            blocked_domains: Vec::new(),
            app_groups: Vec::new(),
            app_approval: None,
            parent_lock: None,
            extra_windows: Vec::new(),
        }
    }

    fn test_loop() -> (HeartbeatLoop, mpsc::Receiver<WssMessage>) {
        let db = Db::open(Some(":memory:")).unwrap();
        db.apply_config_push(&[user_config(1000)]).unwrap();

        let (outbound_tx, outbound_rx) = mpsc::channel(8);
        let (_inbound_tx, inbound_rx) = mpsc::channel(8);
        let (_connection_tx, connection_rx) = mpsc::channel(8);
        let (_session_tx, session_rx) = mpsc::channel(8);

        let hb = HeartbeatLoop::new(
            Arc::new(Mutex::new(db)),
            outbound_tx,
            inbound_rx,
            connection_rx,
            session_rx,
            10,
            300,
            1000,
            48,
            None,
            false,
            None,
            true,
        );
        (hb, outbound_rx)
    }

    #[tokio::test]
    async fn app_usage_sync_sends_growing_totals_and_resends_after_reconnect() {
        let (hb, mut rx) = test_loop();
        let recv = |rx: &mut mpsc::Receiver<WssMessage>| -> Vec<(String, u64)> {
            let msg = rx.try_recv().expect("app_usage_sync sent");
            assert_eq!(msg.msg_type, MSG_APP_USAGE_SYNC);
            let p: AppUsageSync = serde_json::from_value(msg.payload).unwrap();
            p.entries.into_iter().map(|e| (e.app_id, e.seconds_total)).collect()
        };
        {
            let db = hb.db.lock().await;
            db.add_app_usage(1000, "2026-10-20", "desktop:firefox", "Firefox", Some("firefox"), "Network;WebBrowser", 5).unwrap();
            db.add_app_usage(1000, "2026-10-20", "steam:570", "Dota 2", None, "Game", 5).unwrap();
        }
        hb.send_app_usage_sync(None).await.unwrap();
        assert_eq!(recv(&mut rx), vec![("desktop:firefox".into(), 5), ("steam:570".into(), 5)]);

        // nothing new: nothing sent
        hb.send_app_usage_sync(None).await.unwrap();
        assert!(rx.try_recv().is_err());

        // only the app that grew, with its whole total (not a delta)
        hb.db.lock().await.add_app_usage(1000, "2026-10-20", "desktop:firefox", "Firefox", Some("firefox"), "Network;WebBrowser", 5).unwrap();
        hb.send_app_usage_sync(None).await.unwrap();
        assert_eq!(recv(&mut rx), vec![("desktop:firefox".into(), 10)]);

        // after a reconnect, recent rows go again even though they're synced
        hb.send_app_usage_sync(Some("2026-10-19")).await.unwrap();
        assert_eq!(recv(&mut rx), vec![("desktop:firefox".into(), 10), ("steam:570".into(), 5)]);

        // group totals: alone when no app row changed, then synced
        hb.db.lock().await.add_group_usage(1000, "2026-10-20", "games", 5).unwrap();
        hb.send_app_usage_sync(None).await.unwrap();
        let msg = rx.try_recv().unwrap();
        let p: AppUsageSync = serde_json::from_value(msg.payload).unwrap();
        assert_eq!((p.entries.len(), p.groups.len(), p.groups[0].seconds_total), (0, 1, 5));
        hb.send_app_usage_sync(None).await.unwrap();
        assert!(rx.try_recv().is_err());
    }

    // Screen time used to lose ~1 s per 10 s heartbeat (seen on a real machine:
    // +9 per beat). The remainder must carry over to the next beat.
    #[tokio::test]
    async fn heartbeat_keeps_the_sub_second_remainder() {
        let (hb, _rx) = test_loop();
        let mut session_states: SessionStates = HashMap::new();
        session_states.insert(1000, HashMap::from([("1".to_string(), SessionUsageState::default())]));
        let today = "2026-10-20";

        // 9.7 s since the last beat: count 9 s, keep the 0.7 s
        let mut active_since = HashMap::from([(1000, Some(Instant::now() - Duration::from_millis(9_700)))]);
        hb.send_heartbeat(&session_states, &mut active_since, true, today).await.unwrap();
        let left = active_since[&1000].unwrap().elapsed();
        assert!(left >= Duration::from_millis(650) && left < Duration::from_millis(900), "{left:?}");
        assert_eq!(hb.db.lock().await.get_usage_seconds(1000, today).unwrap(), 9);

        // the carried 0.7 s plus another 9.4 s add up to a full 10 s beat
        let since = active_since[&1000].unwrap() - Duration::from_millis(9_400);
        active_since.insert(1000, Some(since));
        hb.send_heartbeat(&session_states, &mut active_since, true, today).await.unwrap();
        assert_eq!(hb.db.lock().await.get_usage_seconds(1000, today).unwrap(), 19);

        // a long gap counts one interval and starts afresh
        active_since.insert(1000, Some(Instant::now() - Duration::from_secs(600)));
        hb.send_heartbeat(&session_states, &mut active_since, true, today).await.unwrap();
        assert_eq!(hb.db.lock().await.get_usage_seconds(1000, today).unwrap(), 29);
        assert!(active_since[&1000].unwrap().elapsed() < Duration::from_millis(100));
    }

    // Regression test for #30: a session the agent locked (time is up) must not
    // count, even when logind still reports it unlocked and not idle — which is
    // what happens under screen lockers that never set LockedHint. Once the lock
    // lifts, counting resumes from that moment; the locked minutes never count.
    #[tokio::test]
    async fn no_time_counts_while_the_agent_has_locked_the_user() {
        let (hb, _rx) = test_loop();
        let mut session_states: SessionStates = HashMap::new();
        // logind's view: active, not locked, not idle (the locker didn't say otherwise)
        let unlocked = SessionUsageState { active: Some(true), locked: Some(false), idle: Some(false) };
        session_states.insert(1000, HashMap::from([("1".to_string(), unlocked)]));
        let today = "2026-11-20";

        hb.locked_uids.lock().await.insert(1000);
        let mut active_since = HashMap::from([(1000, Some(Instant::now() - Duration::from_secs(9)))]);
        for _ in 0..3 {
            hb.send_heartbeat(&session_states, &mut active_since, true, today).await.unwrap();
        }
        assert_eq!(hb.db.lock().await.get_usage_seconds(1000, today).unwrap(), 0, "nothing while locked");
        assert!(active_since[&1000].unwrap().elapsed() < Duration::from_millis(100), "timer held at now");

        // more time granted: the lock lifts and counting resumes from here
        hb.locked_uids.lock().await.remove(&1000);
        active_since.insert(1000, Some(Instant::now() - Duration::from_secs(5)));
        hb.send_heartbeat(&session_states, &mut active_since, true, today).await.unwrap();
        assert_eq!(hb.db.lock().await.get_usage_seconds(1000, today).unwrap(), 5);
    }

    // Regression test for #13: once a managed uid's session count drops to
    // zero, send_heartbeat used to return without sending anything at all —
    // leaving the WebSocket fully silent and at the mercy of the server's 90s
    // idle timeout, which forced a reconnect (and, separately, a duplicate
    // usage_sync) even though nothing was actually wrong.
    #[tokio::test]
    async fn send_heartbeat_keeps_connection_alive_with_no_active_sessions() {
        let (hb, mut outbound_rx) = test_loop();

        // Nobody logged in — session_states has no entry for uid 1000.
        let session_states: SessionStates = HashMap::new();
        let mut active_since: HashMap<u32, Option<Instant>> = HashMap::new();

        hb.send_heartbeat(&session_states, &mut active_since, true, "2026-09-14")
            .await
            .unwrap();

        let msg = outbound_rx.try_recv().expect(
            "agent must send something to keep the WebSocket connection alive \
             even when no managed user has an active session",
        );
        assert_eq!(msg.msg_type, MSG_HEARTBEAT);
        let payload: Heartbeat = serde_json::from_value(msg.payload).unwrap();
        assert!(payload.users.is_empty());
    }

    #[tokio::test]
    async fn send_heartbeat_sends_users_normally_when_sessions_are_active() {
        let (hb, mut outbound_rx) = test_loop();

        let mut session_states: SessionStates = HashMap::new();
        session_states.insert(1000, HashMap::from([("1".to_string(), SessionUsageState::default())]));
        let mut active_since: HashMap<u32, Option<Instant>> = HashMap::new();

        hb.send_heartbeat(&session_states, &mut active_since, true, "2026-09-14")
            .await
            .unwrap();

        let msg = outbound_rx.try_recv().unwrap();
        assert_eq!(msg.msg_type, MSG_HEARTBEAT);
        let payload: Heartbeat = serde_json::from_value(msg.payload).unwrap();
        assert_eq!(payload.users.len(), 1);
        assert_eq!(payload.users[0].local_uid, 1000);
    }

    fn push(cfg: UserConfig) -> ServerMessage {
        ServerMessage::ConfigPush(common::messages::ConfigPush { config_version: 2, users: vec![cfg] })
    }

    fn update(enforce: EnforceAction) -> ServerMessage {
        ServerMessage::RemainingUpdate(common::messages::RemainingUpdate {
            users: vec![common::models::RemainingEntry {
                local_uid: 1000,
                remaining_minutes: 30,
                limit_today_minutes: Some(60),
                used_today_minutes: 30,
                adjustments_today_minutes: 0,
                current_window_ends_at: None,
                next_window_starts_at: None,
                enforce,
                group_usage_elsewhere: Vec::new(),
                pass_remaining_seconds: None,
                time_request: None,
            }],
        })
    }

    // Extra time and Unlock both arrive as a config push followed by "allow". The
    // push must not forget the lock, or the screen is never unlocked.
    // #40: a login check gets the server's answer as of now.
    #[tokio::test]
    async fn a_login_check_asks_the_server_and_gets_its_answer() {
        let (mut hb, mut sent) = test_loop();
        hb.db.lock().await.set_agent_mode(AgentMode::Online).unwrap();
        let (reply, answer) = tokio::sync::oneshot::channel();
        hb.ask_about_login(crate::status_dbus::LoginCheck { uid: 1000, reply }).await.unwrap();
        let asked: Heartbeat = sent.try_recv().unwrap().parse_payload().unwrap();
        assert_eq!(asked.users.len(), 1);
        assert_eq!((asked.users[0].local_uid, asked.users[0].active_seconds_since_last), (1000, 0));
        hb.handle_server_message(update(EnforceAction::Lock)).await.unwrap();
        assert_eq!(answer.await.unwrap(), EnforceAction::Lock);
        assert!(hb.pending_logins.is_empty());
    }

    #[tokio::test]
    async fn an_offline_login_check_is_left_to_the_local_rules() {
        let (mut hb, mut sent) = test_loop();
        hb.db.lock().await.set_agent_mode(AgentMode::Offline).unwrap();
        let (reply, answer) = tokio::sync::oneshot::channel();
        hb.ask_about_login(crate::status_dbus::LoginCheck { uid: 1000, reply }).await.unwrap();
        assert!(answer.await.is_err());
        assert!(sent.try_recv().is_err());
    }

    #[tokio::test]
    async fn config_push_keeps_the_lock_so_allow_can_unlock() {
        let parent_locked = UserConfig { parent_lock: Some(common::models::ParentLock { until: None }), ..user_config(1000) };
        for before in [user_config(1000), parent_locked] {
            let (mut hb, _rx) = test_loop();
            hb.db.lock().await.apply_config_push(&[before]).unwrap();
            hb.locked_uids.lock().await.insert(1000);
            hb.handle_server_message(push(user_config(1000))).await.unwrap();
            assert!(hb.locked_uids.lock().await.contains(&1000));
            hb.handle_server_message(update(EnforceAction::Allow)).await.unwrap();
            assert!(!hb.locked_uids.lock().await.contains(&1000));
            assert!(hb.restart_lock.lock().unwrap().is_empty());
        }
    }

    // When the push is what lets a lock end the session ("keep apps running"
    // switched off, or a parent lock lifted), the lock flow starts over.
    #[tokio::test]
    async fn lock_restarts_only_when_the_session_is_no_longer_held() {
        let keep = UserConfig { preserve_tasks_on_lock: true, ..user_config(1000) };
        let parent = UserConfig { parent_lock: Some(common::models::ParentLock { until: None }), ..user_config(1000) };
        for (before, after, restarts) in [
            (keep.clone(), user_config(1000), true),
            (parent.clone(), user_config(1000), true),
            (user_config(1000), user_config(1000), false),
            (keep.clone(), keep, false),
            (parent.clone(), parent, false),
        ] {
            let (mut hb, _rx) = test_loop();
            hb.db.lock().await.apply_config_push(&[before]).unwrap();
            hb.locked_uids.lock().await.insert(1000);
            hb.handle_server_message(push(after)).await.unwrap();
            assert_eq!(hb.arm_lock(1000).await, restarts);
            assert!(!hb.arm_lock(1000).await, "only once");
        }
    }
}

#[cfg(test)]
mod total_warning_tests {
    use super::due_total_warning;
    use std::collections::HashSet;

    #[test]
    fn one_notice_per_crossing_and_re_arms_after_extra_time() {
        let th = [15, 5, 1];
        let mut n = HashSet::new();
        assert!(!due_total_warning(&th, 20, &mut n));
        assert!(due_total_warning(&th, 15, &mut n));
        assert!(!due_total_warning(&th, 14, &mut n));
        assert!(due_total_warning(&th, 5, &mut n));
        assert!(due_total_warning(&th, 1, &mut n));
        assert!(!due_total_warning(&th, 0, &mut n));
        // a parent takes 17 of 20 minutes away: one notice, not 15 and 5 together
        let mut n = HashSet::new();
        assert!(due_total_warning(&th, 3, &mut n));
        assert!(!due_total_warning(&th, 2, &mut n));
        assert!(due_total_warning(&th, 1, &mut n));
        // extra time re-arms the 5 minute warning
        assert!(!due_total_warning(&th, 10, &mut n));
        assert!(due_total_warning(&th, 5, &mut n));
    }
}


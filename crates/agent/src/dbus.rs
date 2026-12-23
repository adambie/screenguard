use anyhow::{Context, Result};
use futures_util::StreamExt;
use std::collections::HashMap;
use tokio::sync::mpsc;
use zbus::{Connection, proxy};

#[derive(Debug, Clone)]
pub enum SessionEvent {
    StartupSnapshot { sessions: Vec<(u32, String)> },
    SessionStarted { uid: u32, session_id: String },
    SessionEnded { uid: u32, session_id: String },
    StateChanged { uid: u32, session_id: String, state: SessionUsageState },
    PrepareForSleep { suspend: bool },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SessionUsageState {
    pub active: Option<bool>,
    pub locked: Option<bool>,
    pub idle: Option<bool>,
}

pub(crate) fn session_counts_usage(state: &SessionUsageState) -> bool {
    state.active == Some(true)
        && state.locked == Some(false)
        && state.idle == Some(false)
}

pub(crate) fn uid_counts_usage<'a>(
    states: impl IntoIterator<Item = &'a SessionUsageState>,
) -> bool {
    states.into_iter().any(session_counts_usage)
}

#[proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
trait Login1Manager {
    #[zbus(signal)]
    fn session_new(&self, session_id: String, object_path: zbus::zvariant::OwnedObjectPath) -> Result<()>;

    #[zbus(signal)]
    fn session_removed(&self, session_id: String, object_path: zbus::zvariant::OwnedObjectPath) -> Result<()>;

    #[zbus(signal)]
    fn prepare_for_sleep(&self, start: bool) -> Result<()>;

    fn list_sessions(
        &self,
    ) -> zbus::Result<Vec<(String, u32, String, String, zbus::zvariant::OwnedObjectPath)>>;

    fn get_session(&self, session_id: &str) -> zbus::Result<zbus::zvariant::OwnedObjectPath>;

    fn kill_session(&self, session_id: &str, who: &str, signal_number: i32) -> zbus::Result<()>;
}

#[proxy(
    interface = "org.freedesktop.login1.Session",
    default_service = "org.freedesktop.login1"
)]
trait Login1Session {
    #[zbus(property)]
    fn user(&self) -> zbus::Result<(u32, zbus::zvariant::OwnedObjectPath)>;

    #[zbus(property)]
    fn idle_hint(&self) -> zbus::Result<bool>;

    #[zbus(property)]
    fn active(&self) -> zbus::Result<bool>;

    #[zbus(property)]
    fn locked_hint(&self) -> zbus::Result<bool>;

    #[zbus(property, name = "Type")]
    fn session_type(&self) -> zbus::Result<String>;

    /// "user", or "greeter" for the login screen's own session.
    #[zbus(property)]
    fn class(&self) -> zbus::Result<String>;

    #[zbus(property)]
    fn desktop(&self) -> zbus::Result<String>;

    #[zbus(property)]
    fn leader(&self) -> zbus::Result<u32>;

    #[zbus(property)]
    fn scope(&self) -> zbus::Result<String>;

    fn lock(&self) -> zbus::Result<()>;

    fn unlock(&self) -> zbus::Result<()>;

    fn terminate(&self) -> zbus::Result<()>;
}

#[proxy(
    interface = "org.freedesktop.systemd1.Manager",
    default_service = "org.freedesktop.systemd1",
    default_path = "/org/freedesktop/systemd1"
)]
trait Systemd1Manager {
    fn stop_unit(&self, name: &str, mode: &str) -> zbus::Result<zbus::zvariant::OwnedObjectPath>;

    fn kill_unit(&self, name: &str, who: &str, signal: i32) -> zbus::Result<()>;

    fn get_unit(&self, name: &str) -> zbus::Result<zbus::zvariant::OwnedObjectPath>;
}

#[proxy(interface = "org.freedesktop.systemd1.Unit", default_service = "org.freedesktop.systemd1")]
trait Systemd1Unit {
    #[zbus(property)]
    fn active_state(&self) -> zbus::Result<String>;
}

#[proxy(
    interface = "org.cinnamon.ScreenSaver",
    default_service = "org.cinnamon.ScreenSaver",
    default_path = "/org/cinnamon/ScreenSaver"
)]
trait CinnamonScreenSaver {
    fn lock(&self, message: &str) -> zbus::Result<()>;
    fn get_active(&self) -> zbus::Result<bool>;
}

pub struct DbusMonitor {
    conn: Connection,
    tx: mpsc::Sender<SessionEvent>,
}

impl DbusMonitor {
    pub async fn new(tx: mpsc::Sender<SessionEvent>) -> Result<Self> {
        let conn = Connection::system().await?;
        Ok(Self { conn, tx })
    }

    pub async fn run(self) -> Result<()> {
        let manager = Login1ManagerProxy::new(&self.conn).await?;
        let mut session_uids = HashMap::new();

        // Emit events for graphical sessions already present at startup.
        // TTY/SSH sessions are excluded — they are never idle and must not count as screen time.
        if let Ok(sessions) = manager.list_sessions().await {
            let mut graphical = Vec::new();
            for (session_id, uid, _user, _seat, path) in sessions {
                if !self.is_graphical_session(&path).await {
                    continue;
                }
                graphical.push((session_id, uid, path));
            }

            // Snapshot first so heartbeat can reconcile DB before processing any SessionStarted.
            let _ = self.tx.send(SessionEvent::StartupSnapshot {
                sessions: graphical.iter().map(|(sid, uid, _)| (*uid, sid.clone())).collect(),
            }).await;

            for (session_id, uid, path) in graphical {
                session_uids.insert(session_id.clone(), uid);
                let state = self.get_session_state(&path, uid, &session_id).await;
                let _ = self.tx.send(SessionEvent::SessionStarted {
                    uid,
                    session_id: session_id.clone(),
                }).await;
                let _ = self.tx.send(SessionEvent::StateChanged {
                    uid,
                    session_id: session_id.clone(),
                    state,
                }).await;
                let tx = self.tx.clone();
                let conn = self.conn.clone();
                tokio::spawn(async move {
                    let _ = watch_session_state(conn, path, uid, session_id, tx).await;
                });
            }
        }

        let mut new_stream = manager.receive_session_new().await?;
        let mut removed_stream = manager.receive_session_removed().await?;
        let mut sleep_stream = manager.receive_prepare_for_sleep().await?;

        loop {
            tokio::select! {
                Some(signal) = new_stream.next() => {
                    let args = signal.args()?;
                    let session_id = args.session_id.to_string();
                    let path = args.object_path.clone();
                    let uid = self.get_session_uid(&path).await.unwrap_or(0);
                    if uid > 0 && self.is_graphical_session(&path).await {
                        tracing::info!("Session started: uid={uid} session={session_id}");
                        session_uids.insert(session_id.clone(), uid);
                        let state = self.get_session_state(&path, uid, &session_id).await;
                        let _ = self.tx.send(SessionEvent::SessionStarted {
                            uid,
                            session_id: session_id.clone(),
                        }).await;
                        let tx = self.tx.clone();
                        let conn = self.conn.clone();
                        let sid = session_id.clone();
                        let p = path.clone();
                        tokio::spawn(async move {
                            let _ = watch_session_state(conn, p, uid, sid, tx).await;
                        });
                        let _ = self.tx.send(SessionEvent::StateChanged {
                            uid,
                            session_id,
                            state,
                        }).await;
                    }
                }
                Some(signal) = removed_stream.next() => {
                    let args = signal.args()?;
                    let session_id = args.session_id.to_string();
                    let path = args.object_path.clone();
                    let uid = match session_uids.remove(&session_id) {
                        Some(uid) => uid,
                        None => self.get_session_uid(&path).await.unwrap_or(0),
                    };
                    tracing::info!("Session ended: uid={uid} session={session_id}");
                    let _ = self.tx.send(SessionEvent::SessionEnded { uid, session_id }).await;
                }
                Some(signal) = sleep_stream.next() => {
                    let args = signal.args()?;
                    let _ = self.tx.send(SessionEvent::PrepareForSleep {
                        suspend: args.start,
                    }).await;
                }
            }
        }
    }

    async fn get_session_uid(&self, path: &zbus::zvariant::OwnedObjectPath) -> Result<u32> {
        let session = Login1SessionProxy::builder(&self.conn)
            .path(path.as_ref())?
            .build()
            .await?;
        let (uid, _) = session.user().await?;
        Ok(uid)
    }

    async fn get_session_state(
        &self,
        path: &zbus::zvariant::OwnedObjectPath,
        uid: u32,
        session_id: &str,
    ) -> SessionUsageState {
        let Ok(builder) = Login1SessionProxy::builder(&self.conn).path(path.as_ref()) else {
            tracing::warn!("Cannot monitor state for uid={uid} session={session_id}: invalid object path");
            return SessionUsageState::default();
        };
        let Ok(session) = builder.build().await else {
            tracing::warn!("Cannot monitor state for uid={uid} session={session_id}: proxy unavailable");
            return SessionUsageState::default();
        };
        read_session_state(&session, uid, session_id).await
    }

    /// Returns true only for graphical sessions (x11 or wayland).
    /// TTY, SSH, and other non-graphical sessions are never counted as screen time.
    async fn is_graphical_session(&self, path: &zbus::zvariant::OwnedObjectPath) -> bool {
        let Ok(session) = Login1SessionProxy::builder(&self.conn)
            .path(path.as_ref())
            .and_then(|b| Ok(b))
        else {
            return false;
        };
        let Ok(session) = session.build().await else { return false; };
        matches!(
            session.session_type().await.as_deref(),
            Ok("x11") | Ok("wayland") | Ok("mir")
        )
    }
}

async fn watch_session_state(
    conn: Connection,
    path: zbus::zvariant::OwnedObjectPath,
    uid: u32,
    session_id: String,
    tx: mpsc::Sender<SessionEvent>,
) -> Result<()> {
    let session = Login1SessionProxy::builder(&conn)
        .path(path.as_ref())?
        .build()
        .await?;

    let mut active_stream = session.receive_active_changed().await;
    let mut locked_stream = session.receive_locked_hint_changed().await;
    let mut idle_stream = session.receive_idle_hint_changed().await;
    let state = read_session_state(&session, uid, &session_id).await;
    let _ = tx.send(SessionEvent::StateChanged {
        uid,
        session_id: session_id.clone(),
        state,
    }).await;
    loop {
        tokio::select! {
            Some(_) = active_stream.next() => {}
            Some(_) = locked_stream.next() => {}
            Some(_) = idle_stream.next() => {}
            else => break,
        }
        let state = read_session_state(&session, uid, &session_id).await;
        let _ = tx.send(SessionEvent::StateChanged {
            uid,
            session_id: session_id.clone(),
            state,
        }).await;
    }
    Ok(())
}

async fn read_session_state(
    session: &Login1SessionProxy<'_>,
    uid: u32,
    session_id: &str,
) -> SessionUsageState {
    let active = session.active().await.map_err(|e| {
        tracing::warn!("Cannot read Active for uid={uid} session={session_id}: {e}");
        e
    }).ok();
    let locked = session.locked_hint().await.map_err(|e| {
        tracing::warn!("Cannot read LockedHint for uid={uid} session={session_id}: {e}");
        e
    }).ok();
    let idle = session.idle_hint().await.map_err(|e| {
        tracing::warn!("Cannot read IdleHint for uid={uid} session={session_id}: {e}");
        e
    }).ok();
    SessionUsageState { active, locked, idle }
}

/// Lock all sessions. Cinnamon on X11 does not respond to logind Session.Lock(), so for
/// sessions explicitly identified as Cinnamon we call org.cinnamon.ScreenSaver.Lock() via
/// a subprocess running as the target user, with logind as fallback if that fails.
pub async fn lock_sessions(session_ids: &[String]) -> Result<()> {
    let conn = Connection::system().await?;
    let manager = Login1ManagerProxy::new(&conn).await?;
    let sessions = manager.list_sessions().await?;

    for (sid, uid, _user, _seat, path) in &sessions {
        if !session_ids.contains(sid) {
            continue;
        }
        let Ok(session) = Login1SessionProxy::builder(&conn)
            .path(path.as_ref())?
            .build()
            .await
        else {
            tracing::warn!("Cannot build session proxy for uid={uid} session={sid}");
            continue;
        };

        let desktop = session.desktop().await.unwrap_or_default();
        if is_cinnamon(&desktop) {
            if try_cinnamon_lock(*uid).await {
                tracing::info!("Cinnamon lock verified for uid={uid} session={sid}");
                continue;
            }
            tracing::warn!(
                "Cinnamon lock unconfirmed for uid={uid} session={sid}; falling back to logind"
            );
        }

        let _ = session.lock().await;
        tracing::info!("logind Session.Lock() sent for uid={uid} session={sid}");
    }
    Ok(())
}

/// Returns true only for sessions explicitly identified as running Cinnamon.
/// Empty or unrecognised desktop strings return false so non-Cinnamon sessions
/// always go straight to the logind path.
fn is_cinnamon(desktop: &str) -> bool {
    !desktop.is_empty()
        && desktop.split([':', ';']).any(|part| {
            matches!(
                part.trim().to_ascii_lowercase().as_str(),
                "cinnamon" | "x-cinnamon" | "cinnamon2d" | "x-cinnamon2d"
            )
        })
}

/// Spawns the agent binary as the target user to call org.cinnamon.ScreenSaver.Lock()
/// on their session bus. Returns true if the screensaver confirmed active (exit 0).
async fn try_cinnamon_lock(uid: u32) -> bool {
    let socket = format!("/run/user/{uid}/bus");
    if !std::path::Path::new(&socket).exists() {
        return false;
    }
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!("Cannot locate agent binary for Cinnamon lock: {e}");
            return false;
        }
    };
    let gid = lookup_gid_for_uid(uid).unwrap_or(uid);
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        tokio::process::Command::new(exe)
            .arg("--lock-cinnamon")
            .env_clear()
            .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path=/run/user/{uid}/bus"))
            .env("XDG_RUNTIME_DIR", format!("/run/user/{uid}"))
            .uid(uid)
            .gid(gid)
            .kill_on_drop(true)
            .status(),
    )
    .await;
    matches!(result, Ok(Ok(s)) if s.code() == Some(0))
}

/// Called when the agent binary is invoked with `--lock-cinnamon` as the target user.
/// Connects to the user session bus, requests Cinnamon lock, and verifies it activated.
/// Exit 0 = locked and confirmed; exit 1 = unavailable or unconfirmed.
pub async fn lock_cinnamon_as_current_user() -> i32 {
    let conn = match Connection::session().await {
        Ok(c) => c,
        Err(e) => {
            tracing::debug!("Cannot connect to session bus for Cinnamon lock: {e}");
            return 1;
        }
    };
    let proxy = match CinnamonScreenSaverProxy::new(&conn).await {
        Ok(p) => p,
        Err(e) => {
            tracing::debug!("Cannot create Cinnamon ScreenSaver proxy: {e}");
            return 1;
        }
    };
    if let Err(e) = proxy.lock("ScreenGuard").await {
        tracing::debug!("Cinnamon ScreenSaver.Lock failed: {e}");
        return 1;
    }
    // Poll GetActive briefly — the screensaver takes a moment to report active.
    for i in 0..5usize {
        match proxy.get_active().await {
            Ok(true) => return 0,
            Ok(false) => {}
            Err(e) => {
                tracing::debug!("Cinnamon ScreenSaver.GetActive failed: {e}");
                return 1;
            }
        }
        if i < 4 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
    tracing::debug!("Cinnamon lock sent but GetActive returned false after 5 checks");
    1
}

/// Unlock all sessions in the given list via DBus.
/// Called when enforcement is lifted (e.g. admin grants more time).
pub async fn unlock_sessions(session_ids: &[String]) -> Result<()> {
    let conn = Connection::system().await?;
    let manager = Login1ManagerProxy::new(&conn).await?;
    let sessions = manager.list_sessions().await?;

    for (sid, _uid, _user, _seat, path) in &sessions {
        if session_ids.contains(sid)
            && let Ok(session) = Login1SessionProxy::builder(&conn)
                .path(path.as_ref())?
                .build()
                .await
            {
                let _ = session.unlock().await;
            }
    }
    tracing::info!("Unlocked {} session(s): {:?}", session_ids.len(), session_ids);
    Ok(())
}

/// Whether a systemd unit is done stopping (inactive, failed, or already unloaded).
async fn unit_stopped(conn: &Connection, systemd: &Systemd1ManagerProxy<'_>, unit: &str) -> bool {
    let Ok(path) = systemd.get_unit(unit).await else { return true };
    let state = async {
        Systemd1UnitProxy::builder(conn).path(path)?.build().await?.active_state().await
    }
    .await;
    matches!(state.as_deref(), Ok("inactive") | Ok("failed"))
}

/// How long stopping the user's services (compositor included) gets before SIGKILL.
const USER_STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(8);

/// Stop `user@UID.service` for the session's user, so the compositor (which lives there on
/// Plasma 6 and GNOME) releases the GPU and VT. Returns once the unit has stopped or the
/// session is gone (SIGKILLing the unit after `USER_STOP_WAIT`); true if the session is gone.
async fn stop_user_manager(conn: &Connection, manager: &Login1ManagerProxy<'_>, sid: &str) -> bool {
    let uid = async {
        let path = manager.get_session(sid).await?;
        let session = Login1SessionProxy::builder(conn).path(path)?.build().await?;
        let (uid, _) = session.user().await?;
        anyhow::Ok(uid)
    }
    .await;
    let Ok(uid) = uid else { return false };
    if uid == 0 {
        return false;
    }
    let unit = format!("user@{uid}.service");
    let systemd = match Systemd1ManagerProxy::new(conn).await {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("Cannot reach systemd to stop {unit}: {e}");
            return false;
        }
    };
    match systemd.stop_unit(&unit, "replace").await {
        Ok(_) => tracing::info!("Stopping {unit} (compositor and user services)"),
        Err(e) => tracing::warn!("StopUnit {unit} failed: {e}"),
    }
    // Done when the session is gone, or as soon as the user manager has stopped (the
    // compositor has then released the GPU and VT); the scope's leftovers are handled by
    // the caller's next step.
    let deadline = tokio::time::Instant::now() + USER_STOP_WAIT;
    while tokio::time::Instant::now() < deadline {
        if manager.get_session(sid).await.is_err() {
            return true;
        }
        if unit_stopped(conn, &systemd, &unit).await {
            return manager.get_session(sid).await.is_err();
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    match systemd.kill_unit(&unit, "all", 9).await {
        Ok(()) => tracing::warn!("{unit} still running after {USER_STOP_WAIT:?}, sent SIGKILL"),
        Err(e) => tracing::debug!("KillUnit {unit}: {e}"),
    }
    manager.get_session(sid).await.is_err()
}

/// Terminate all sessions in the given list.
///
/// 1. Stop the user's service manager (`user@UID.service`), which holds the compositor on
///    Plasma 6 and GNOME. The compositor has to release the GPU and VT before the greeter
///    starts, otherwise the greeter comes up without a display. SIGKILL it if it resists.
/// 2. SIGKILL the session user's processes in the session scope, leaving the display
///    manager's session leader alive so it sees a normal logout and brings the greeter
///    back (see `session_kill`).
/// 3. Last resort: Manager.KillSession(..., "all", SIGKILL), which always ends it.
///
/// SIGKILL is used so lock-screen daemons (kscreenlocker, swaylock, etc.) that resist
/// SIGTERM are removed.
pub async fn terminate_sessions(session_ids: &[String]) -> Result<()> {
    let conn = Connection::system().await?;
    let manager = Login1ManagerProxy::new(&conn).await?;

    for sid in session_ids {
        if stop_user_manager(&conn, &manager, sid).await {
            tracing::info!("Session {sid} ended after stopping the user's services");
            continue;
        }

        match logout_keeping_leader(&conn, &manager, sid).await {
            Ok(true) => {
                tracing::info!("Session {sid} ended; display manager's session leader kept alive");
                continue;
            }
            Ok(false) => tracing::warn!(
                "Session {sid} still present after killing its user processes, \
                 falling back to KillSession(all, SIGKILL)"
            ),
            Err(e) => tracing::warn!(
                "Cannot end session {sid} while keeping its leader ({e:#}), \
                 falling back to KillSession(all, SIGKILL)"
            ),
        }
        match manager.kill_session(sid, "all", 9).await {
            Ok(()) => tracing::info!("Sent SIGKILL to session {sid}"),
            Err(e) => tracing::warn!("kill_session failed for {sid}: {e}"),
        }
    }
    tracing::info!("Terminated {} session(s): {:?}", session_ids.len(), session_ids);
    Ok(())
}

/// How long the display manager gets to close the session after its user processes die.
const LOGOUT_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Ok(true) once the session is gone, Ok(false) if it outlived `LOGOUT_WAIT`.
async fn logout_keeping_leader(
    conn: &Connection,
    manager: &Login1ManagerProxy<'_>,
    sid: &str,
) -> Result<bool> {
    let path = manager.get_session(sid).await.context("GetSession")?;
    let session = Login1SessionProxy::builder(conn).path(path)?.build().await?;
    let (uid, _) = session.user().await.context("User")?;
    let leader = session.leader().await.context("Leader")?;
    let scope = session.scope().await.context("Scope")?;
    if leader == 0 {
        anyhow::bail!("session has no leader");
    }
    let dir = crate::session_kill::session_scope_dir(leader, &scope)
        .with_context(|| format!("no cgroup matching scope {scope:?} for leader {leader}"))?;

    let first = {
        let dir = dir.clone();
        tokio::task::spawn_blocking(move || crate::session_kill::kill_user_processes(&dir, uid, leader))
            .await?
    };
    // Zero is fine: after the earlier steps the session may only be waiting for its
    // leader to close PAM. Waiting below then lets it finish on its own, instead of the
    // KillSession fallback killing the leader.
    tracing::info!("Sent SIGKILL to {first} process(es) of uid={uid} in session {sid} (leader {leader} spared)");

    let deadline = tokio::time::Instant::now() + LOGOUT_WAIT;
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        if manager.get_session(sid).await.is_err() {
            return Ok(true);
        }
        // Catch anything forked while we were killing (or respawned since).
        let dir = dir.clone();
        tokio::task::spawn_blocking(move || crate::session_kill::kill_user_processes(&dir, uid, leader))
            .await?;
    }
    Ok(false)
}

/// Send a desktop notification to a user by spawning the agent binary as that user.
/// This avoids the D-Bus peer-credential rejection that occurs when root connects directly
/// to a user's session bus socket.
pub async fn send_desktop_notification(uid: u32, summary: &str, body: &str) -> Result<()> {
    let socket = format!("/run/user/{uid}/bus");
    if !std::path::Path::new(&socket).exists() {
        tracing::debug!("No session bus for uid={uid}, skipping notification");
        return Ok(());
    }

    let exe = std::env::current_exe().context("Cannot determine agent executable path")?;
    let gid = lookup_gid_for_uid(uid).unwrap_or(uid);

    let child = tokio::process::Command::new(&exe)
        .arg("--notify")
        .arg(summary)
        .arg(body)
        .env_clear()
        .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path=/run/user/{uid}/bus"))
        .env("XDG_RUNTIME_DIR", format!("/run/user/{uid}"))
        .uid(uid)
        .gid(gid)
        .kill_on_drop(true)
        .spawn();
    match child {
        // Reap it in the background: an un-waited child stays a <defunct> zombie under
        // the agent for as long as the agent runs. Bounded so a hung session bus can't
        // pile up helpers.
        Ok(mut child) => {
            tokio::spawn(async move {
                if tokio::time::timeout(std::time::Duration::from_secs(30), child.wait()).await.is_err() {
                    let _ = child.kill().await;
                }
            });
        }
        Err(e) => tracing::warn!("Failed to spawn notification subprocess for uid={uid}: {e}"),
    }

    Ok(())
}

/// How a notification asks for attention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoticeStyle {
    /// Critical: GNOME shows it over full-screen apps (games, videos) and keeps
    /// it until dismissed; normal banners are hidden there.
    pub critical: bool,
    /// A sound theme name; GNOME plays nothing unless the notification asks.
    pub sound: Option<&'static str>,
}

impl NoticeStyle {
    pub const PLAIN: NoticeStyle = NoticeStyle { critical: false, sound: None };
}

/// Warnings this close to the end (#48): critical, so a child in a full-screen
/// game sees them and has time to save. Earlier ones: a normal banner.
pub const CRITICAL_WARNING_MINUTES: i32 = 5;

/// The style of a "N minutes left" warning (total or an app group) and of the
/// lock notice (0 minutes).
pub fn warning_style(minutes_left: i32) -> NoticeStyle {
    if minutes_left <= CRITICAL_WARNING_MINUTES {
        NoticeStyle { critical: true, sound: Some("dialog-warning") }
    } else {
        NoticeStyle { critical: false, sound: Some("message-new-instant") }
    }
}

/// Last notice per (uid, channel). Held across the send, so two notices of one
/// channel can't both replace the same predecessor.
static TIME_NOTICES: std::sync::LazyLock<tokio::sync::Mutex<HashMap<(u32, String), u32>>> =
    std::sync::LazyLock::new(Default::default);

/// The one channel for a child's time notices: total and app-group warnings,
/// extra time, apps closing, the lock. One channel, because a critical notice
/// stays until dismissed and would hold back a notice of any other channel.
pub const TIME_CHANNEL: &str = "time";

/// Notices of one `channel` replace each other (#48): GNOME holds a banner
/// until the user moves the mouse or types, so separate warnings queued up
/// behind the first one and were never seen, and a critical one stays until
/// dismissed, so "time added" must take its place.
pub async fn send_time_notice(uid: u32, channel: &str, summary: &str, body: &str, style: NoticeStyle) {
    let mut last = TIME_NOTICES.lock().await;
    let key = (uid, channel.to_string());
    let replaces = last.get(&key).copied().unwrap_or(0);
    match send_notification(uid, summary, body, replaces, style).await {
        Ok(Some(id)) => {
            last.insert(key, id);
        }
        Ok(None) => {
            last.remove(&key);
        }
        Err(e) => tracing::warn!("Screen time notification failed for uid={uid}: {e}"),
    }
}

/// Like `send_desktop_notification`, but closing the notification `replaces`
/// (0: none) first and returning the new one's id, so a run of notices about
/// the same thing shows only the latest instead of queueing up behind each other.
pub async fn send_notification(uid: u32, summary: &str, body: &str, replaces: u32, style: NoticeStyle) -> Result<Option<u32>> {
    let socket = format!("/run/user/{uid}/bus");
    if !std::path::Path::new(&socket).exists() {
        tracing::debug!("No session bus for uid={uid}, skipping notification");
        return Ok(None);
    }
    let exe = std::env::current_exe().context("Cannot determine agent executable path")?;
    let gid = lookup_gid_for_uid(uid).unwrap_or(uid);
    let child = tokio::process::Command::new(&exe)
        .arg("--notify")
        .arg(summary)
        .arg(body)
        .arg(replaces.to_string())
        .arg(if style.critical { "critical" } else { "normal" })
        .arg(style.sound.unwrap_or(""))
        .env_clear()
        .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path=/run/user/{uid}/bus"))
        .env("XDG_RUNTIME_DIR", format!("/run/user/{uid}"))
        .uid(uid)
        .gid(gid)
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(std::time::Duration::from_secs(10), child)
        .await
        .context("notification helper timed out")??;
    Ok(String::from_utf8_lossy(&out.stdout).lines().last().and_then(|l| l.trim().parse().ok()))
}

/// Called when the agent binary is invoked with `--notify`.
/// At this point the process is already running as the target user, so the session
/// bus connection uses the correct peer credentials.
/// Shows a notification and returns its id. `previous` (0: none) is closed
/// first rather than updated in place: GNOME shows no new banner for an update
/// of a notification whose banner was already shown, but closing it also takes
/// it out of the banner queue, so a run of notices never piles up.
pub async fn notify_as_current_user(summary: &str, body: &str, previous: u32, style: NoticeStyle) -> Result<u32> {
    let conn = zbus::Connection::session().await?;
    let proxy = NotificationsProxy::new(&conn).await?;
    if previous != 0 {
        let _ = proxy.close_notification(previous).await; // already gone: fine
    }
    let mut hints: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();
    // urgency: 1 normal, 2 critical (freedesktop notification spec)
    hints.insert("urgency", zbus::zvariant::Value::U8(if style.critical { 2 } else { 1 }));
    if let Some(sound) = style.sound {
        hints.insert("sound-name", zbus::zvariant::Value::from(sound));
    }
    let (icon, timeout) = if style.critical { ("dialog-warning", 0) } else { ("dialog-information", 5000) };
    Ok(proxy.notify("ScreenGuard", 0, icon, summary, body, &[], hints, timeout).await?)
}

/// The `--notify` helper's style arguments: `critical`/`normal` and a sound name.
pub fn parse_notice_style(urgency: Option<&str>, sound: Option<&str>) -> NoticeStyle {
    NoticeStyle {
        critical: urgency == Some("critical"),
        sound: match sound {
            Some("dialog-warning") => Some("dialog-warning"),
            Some("message-new-instant") => Some("message-new-instant"),
            _ => None,
        },
    }
}

/// Graphical sessions of real users (not the login screen's): (uid, user name, session id).
pub async fn graphical_user_sessions() -> Result<Vec<(u32, String, String)>> {
    let conn = Connection::system().await?;
    let manager = Login1ManagerProxy::new(&conn).await?;
    let mut found = Vec::new();
    for (session_id, uid, user, _seat, path) in manager.list_sessions().await? {
        let Ok(session) = Login1SessionProxy::builder(&conn).path(path)?.build().await else {
            continue;
        };
        let kind = session.session_type().await.unwrap_or_default();
        let class = session.class().await.unwrap_or_default();
        if matches!(kind.as_str(), "x11" | "wayland") && class == "user" {
            found.push((uid, user, session_id));
        }
    }
    Ok(found)
}

pub(crate) fn lookup_gid_for_uid(uid: u32) -> Option<u32> {
    let content = std::fs::read_to_string("/etc/passwd").ok()?;
    for line in content.lines() {
        let mut fields = line.split(':');
        let _name = fields.next()?;
        let _pass = fields.next()?;
        let uid_str = fields.next()?;
        let gid_str = fields.next()?;
        if uid_str.parse::<u32>().ok() == Some(uid) {
            return gid_str.parse().ok();
        }
    }
    None
}

#[proxy(
    interface = "org.freedesktop.Notifications",
    default_service = "org.freedesktop.Notifications",
    default_path = "/org/freedesktop/Notifications"
)]
trait Notifications {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: &[&str],
        hints: HashMap<&str, zbus::zvariant::Value<'_>>,
        expire_timeout: i32,
    ) -> zbus::Result<u32>;

    fn close_notification(&self, id: u32) -> zbus::Result<()>;
}

#[cfg(test)]
mod notice_tests {
    use super::*;

    #[test]
    fn last_five_minutes_are_critical_with_a_warning_sound() {
        assert_eq!(warning_style(15), NoticeStyle { critical: false, sound: Some("message-new-instant") });
        assert_eq!(warning_style(6), NoticeStyle { critical: false, sound: Some("message-new-instant") });
        for m in [5, 1, 0] {
            assert_eq!(warning_style(m), NoticeStyle { critical: true, sound: Some("dialog-warning") });
        }
    }

    #[test]
    fn helper_style_arguments_round_trip() {
        for style in [NoticeStyle::PLAIN, warning_style(15), warning_style(1)] {
            let urgency = if style.critical { "critical" } else { "normal" };
            assert_eq!(parse_notice_style(Some(urgency), Some(style.sound.unwrap_or(""))), style);
        }
        // an agent before #48 passes neither
        assert_eq!(parse_notice_style(None, None), NoticeStyle::PLAIN);
    }
}

#[cfg(test)]
mod tests {
    use super::{is_cinnamon, session_counts_usage, uid_counts_usage, SessionUsageState};

    fn state(active: bool, locked: bool, idle: bool) -> SessionUsageState {
        SessionUsageState {
            active: Some(active),
            locked: Some(locked),
            idle: Some(idle),
        }
    }

    #[test]
    fn active_unlocked_non_idle_session_counts() {
        assert!(session_counts_usage(&state(true, false, false)));
    }

    #[test]
    fn active_locked_non_idle_session_does_not_count() {
        assert!(!session_counts_usage(&state(true, true, false)));
    }

    #[test]
    fn inactive_unlocked_non_idle_session_does_not_count() {
        assert!(!session_counts_usage(&state(false, false, false)));
    }

    #[test]
    fn active_unlocked_idle_session_does_not_count() {
        assert!(!session_counts_usage(&state(true, false, true)));
    }

    #[test]
    fn inactive_locked_non_idle_session_does_not_count() {
        assert!(!session_counts_usage(&state(false, true, false)));
    }

    #[test]
    fn locked_idle_session_does_not_count() {
        assert!(!session_counts_usage(&state(true, true, true)));
    }

    #[test]
    fn one_qualifying_session_makes_uid_count() {
        let states = [state(false, false, false), state(true, false, false)];
        assert!(uid_counts_usage(&states));
    }

    #[test]
    fn no_qualifying_sessions_make_uid_not_count() {
        let states = [state(true, true, false), state(false, false, false)];
        assert!(!uid_counts_usage(&states));
    }

    #[test]
    fn multiple_qualifying_sessions_still_make_one_uid_count() {
        let states = [state(true, false, false), state(true, false, false)];
        assert!(uid_counts_usage(&states));
    }

    #[test]
    fn unknown_property_fails_closed() {
        let states = [SessionUsageState {
            active: Some(true),
            locked: None,
            idle: Some(false),
        }];
        assert!(!uid_counts_usage(&states));
    }

    #[test]
    fn is_cinnamon_recognises_cinnamon_desktops() {
        assert!(is_cinnamon("cinnamon"));
        assert!(is_cinnamon("X-Cinnamon"));
        assert!(is_cinnamon("cinnamon2d"));
        assert!(is_cinnamon("x-cinnamon2d"));
        assert!(is_cinnamon("GNOME:X-Cinnamon"));
    }

    #[test]
    fn is_cinnamon_rejects_non_cinnamon_and_unknown() {
        assert!(!is_cinnamon(""));
        assert!(!is_cinnamon("GNOME"));
        assert!(!is_cinnamon("KDE"));
        assert!(!is_cinnamon("XFCE"));
        assert!(!is_cinnamon("Hyprland"));
    }
}

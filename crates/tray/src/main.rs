mod i18n;
mod icon;

use common::child_usage::ChildUsage;
use common::tray_settings::TraySettings;
use icon::IconKind;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;
use zbus::{interface, object_server::SignalEmitter, proxy, Connection};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, StructureBuilder, Value};

// ── agent D-Bus proxy (system bus) ────────────────────────────────────────────

#[proxy(
    interface = "org.screenguard.Agent1",
    default_service = "org.screenguard.Agent",
    default_path = "/org/screenguard/Agent",
)]
trait AgentInterface {
    /// Returns (remaining_seconds, enforce, updated_at, server_http_url, language).
    async fn status(&self, uid: u32) -> zbus::Result<(i64, String, u64, String, String)>;

    /// Like `status`, plus whether a daily limit or schedule window applies today.
    async fn status2(&self, uid: u32) -> zbus::Result<(i64, String, u64, String, String, bool)>;

    /// The caller's day as JSON (`ChildUsage`); agents from #48 on.
    async fn usage(&self) -> zbus::Result<String>;
}

/// Agent status as seen by the tray. `limited` is `None` when talking to an
/// older agent that only exposes `Status`.
struct AgentStatus {
    remaining_seconds: i64,
    enforce: String,
    updated_at: u64,
    server_url: String,
    language: String,
    limited: Option<bool>,
    /// From agents with `Usage` (#48): today's limit and the groups.
    usage: Option<ChildUsage>,
}

async fn fetch_status(agent: &AgentInterfaceProxy<'_>, uid: u32) -> zbus::Result<AgentStatus> {
    if let Ok((remaining_seconds, enforce, updated_at, server_url, language, limited)) =
        agent.status2(uid).await
    {
        return Ok(AgentStatus {
            remaining_seconds,
            enforce,
            updated_at,
            server_url,
            language,
            limited: Some(limited),
            usage: agent.usage().await.ok().and_then(|j| serde_json::from_str(&j).ok()),
        });
    }
    let (remaining_seconds, enforce, updated_at, server_url, language) = agent.status(uid).await?;
    Ok(AgentStatus { remaining_seconds, enforce, updated_at, server_url, language, limited: None, usage: None })
}

// ── tray state ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
struct TrayState {
    status: String,
    icon_name: String,
    title: String,
    tooltip: String,
    icon: IconKind,
    /// Text beside the icon (AppIndicator hosts); empty when switched off.
    label: String,
}

impl TrayState {
    fn passive(lang: &str) -> Self {
        Self {
            status: "Passive".into(),
            icon_name: "chronometer".into(),
            title: "ScreenGuard".into(),
            tooltip: i18n::tooltip_unavailable(lang).into(),
            icon: IconKind::Offline,
            label: String::new(),
        }
    }

    fn from_status(st: &AgentStatus, settings: &TraySettings) -> Self {
        let now_ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let mut s = Self::from_values(
            st.remaining_seconds,
            &st.enforce,
            st.updated_at,
            &st.language,
            st.limited,
            now_ts,
        );
        if let Some(u) = &st.usage {
            s.add_usage(u);
        }
        if settings.show_label && s.is_active() {
            s.label = s.title.clone();
        }
        s
    }

    /// With the agent's `Usage`: the bar on the icon, and the limited groups in the tooltip.
    fn add_usage(&mut self, u: &ChildUsage) {
        if let IconKind::Normal { fraction } | IconKind::Low { fraction } = &mut self.icon
            && let Some(l) = u.total.limit_seconds.filter(|&l| l > 0)
        {
            *fraction = Some((u.total.remaining_seconds.max(0) as f32 / l as f32).min(1.0));
        }
        if !self.is_active() {
            return;
        }
        let lang = u.language.as_str();
        for g in u.groups.iter().filter(|g| g.limit_seconds.is_some() && !common::tray_settings::is_block_list(g)) {
            let left = g.remaining_seconds().unwrap_or(0);
            let text = if g.limit_seconds == Some(0) || left <= 0 {
                i18n::group_none_left(lang).to_string()
            } else {
                i18n::group_left(lang, &fmt_remaining(left))
            };
            self.tooltip.push_str(&format!("\n{}: {text}", g.name));
        }
    }

    fn from_values(
        remaining_seconds: i64,
        enforce: &str,
        updated_at: u64,
        lang: &str,
        limited: Option<bool>,
        now_ts: u64,
    ) -> Self {
        if updated_at == 0 || now_ts.saturating_sub(updated_at) > 120 {
            return Self::passive(lang);
        }

        // Whole minutes, no local countdown (#54): the server sends whole minutes
        // on every heartbeat, so counting down from each update made the display
        // jump back up to the full minute every ~10 s.
        let effective = remaining_seconds.max(0);

        match enforce {
            "lock" => Self {
                status: "NeedsAttention".into(),
                icon_name: "system-lock-screen".into(),
                title: "Locked".into(),
                tooltip: i18n::tooltip_locked(lang).into(),
                icon: IconKind::Locked,
                label: String::new(),
            },
            "warn" => Self {
                status: "Active".into(),
                icon_name: "dialog-warning".into(),
                title: fmt_remaining(effective),
                tooltip: i18n::tooltip_warning(lang, &fmt_remaining(effective)),
                icon: icon::kind_for("warn", false, false, effective, None),
                label: String::new(),
            },
            _ => {
                // Older agents don't report `limited`; the server sends a full
                // day (1440 min) when nothing caps today, so treat ~24h as unlimited.
                let unlimited = match limited {
                    Some(l) => !l,
                    None => effective > 23 * 3600,
                };
                let (title, tooltip) = if unlimited {
                    ("Unlimited".into(), i18n::tooltip_unlimited(lang).into())
                } else {
                    let t = fmt_remaining(effective);
                    let tip = i18n::tooltip_remaining(lang, &t);
                    (t, tip)
                };
                Self {
                    status: "Active".into(),
                    icon_name: "chronometer".into(),
                    title,
                    tooltip,
                    icon: icon::kind_for("allow", false, unlimited, effective, None),
                    label: String::new(),
                }
            }
        }
    }

    fn is_active(&self) -> bool {
        self.status != "Passive"
    }
}

/// The server's minutes are rounded up (used time is rounded down), so "10m"
/// means more than 9 and at most 10 minutes left, and "1m" is the last minute:
/// that one is shown as "<1m".
fn fmt_remaining(secs: i64) -> String {
    if secs <= 0 {
        return "Time's up!".to_string();
    }
    if secs <= 60 {
        return "<1m".to_string();
    }
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    if h > 0 {
        format!("{h}h {m:02}m")
    } else {
        format!("{m}m")
    }
}

fn read_uid() -> u32 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("Uid:"))?
                .split_whitespace()
                .nth(1)?
                .parse::<u32>()
                .ok()
        })
        .unwrap_or(1000)
}

// ── com.canonical.dbusmenu ────────────────────────────────────────────────────

type MenuProps = HashMap<String, OwnedValue>;
type MenuItem = (i32, MenuProps, Vec<OwnedValue>);

fn str_ov(s: &str) -> OwnedValue {
    OwnedValue::try_from(Value::from(s.to_string())).unwrap()
}

fn item_ov(id: i32, props: MenuProps) -> OwnedValue {
    let children: Vec<OwnedValue> = vec![];
    let s = StructureBuilder::new()
        .append_field(Value::I32(id))
        .append_field(Value::from(props))
        .append_field(Value::from(children))
        .build()
        .expect("menu item");
    OwnedValue::try_from(s).expect("menu item owned")
}

fn label_item(id: i32, label: &str, enabled: bool) -> OwnedValue {
    let mut props = MenuProps::new();
    props.insert("label".into(), str_ov(label));
    props.insert("enabled".into(), OwnedValue::from(enabled));
    item_ov(id, props)
}

fn separator_item(id: i32) -> OwnedValue {
    let mut props = MenuProps::new();
    props.insert("type".into(), str_ov("separator"));
    item_ov(id, props)
}

struct DbusMenu {
    server_url: Arc<std::sync::Mutex<String>>,
    language: Arc<std::sync::Mutex<String>>,
}

#[interface(name = "com.canonical.dbusmenu")]
impl DbusMenu {
    fn get_layout(
        &self,
        _parent_id: i32,
        _recursion: i32,
        _props: Vec<String>,
    ) -> (u32, MenuItem) {
        let has_url = !self.server_url.lock().unwrap().is_empty();
        let version_label = concat!("ScreenGuard ", env!("SCREENGUARD_VERSION"));
        let children = vec![
            label_item(10, version_label, false),
            separator_item(11),
            label_item(3, i18n::menu_open_dashboard(&self.language.lock().unwrap()), true),
            label_item(1, "Open Admin Page", has_url),
            separator_item(2),
            label_item(99, "Quit", true),
        ];
        let root: MenuItem = (0, MenuProps::new(), children);
        (1u32, root)
    }

    fn get_group_properties(
        &self,
        _ids: Vec<i32>,
        _props: Vec<String>,
    ) -> Vec<(i32, MenuProps)> {
        vec![]
    }

    fn event(&self, id: i32, event_id: String, _data: OwnedValue, _ts: u32) {
        if event_id != "clicked" {
            return;
        }
        match id {
            1 => {
                let url = self.server_url.lock().unwrap().clone();
                if !url.is_empty() {
                    spawn_reaped(std::process::Command::new("xdg-open").arg(&url));
                }
            }
            3 => open_dashboard(false),
            99 => std::process::exit(0),
            _ => {}
        }
    }

    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    fn event_group(&self, _events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        vec![]
    }

    fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (vec![], vec![])
    }

    #[zbus(property)]
    fn version(&self) -> u32 {
        4
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }

    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        vec![]
    }

    #[zbus(signal)]
    async fn layout_updated(
        emitter: &SignalEmitter<'_>,
        revision: u32,
        parent: i32,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn items_properties_updated(
        emitter: &SignalEmitter<'_>,
        updated: Vec<(i32, MenuProps)>,
        removed: Vec<(i32, Vec<String>)>,
    ) -> zbus::Result<()>;
}

// ── StatusNotifierItem ────────────────────────────────────────────────────────

struct Sni {
    state: Arc<Mutex<TrayState>>,
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl Sni {
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }

    #[zbus(property)]
    fn id(&self) -> &str {
        "ScreenGuard"
    }

    #[zbus(property)]
    async fn title(&self) -> String {
        self.state.lock().await.title.clone()
    }

    #[zbus(property)]
    async fn status(&self) -> String {
        self.state.lock().await.status.clone()
    }

    /// Empty, so hosts draw `icon_pixmap` instead of a theme icon (#48).
    #[zbus(property)]
    fn icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    async fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        icon::pixmaps(self.state.lock().await.icon)
    }

    #[zbus(property)]
    async fn x_ayatana_label(&self) -> String {
        self.state.lock().await.label.clone()
    }

    #[zbus(property)]
    fn x_ayatana_label_guide(&self) -> &str {
        "00h 00m"
    }

    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        OwnedObjectPath::try_from("/StatusNotifierItem/Menu").unwrap()
    }

    /// Combined tooltip struct expected by KDE Plasma: (icon_name, icon_pixmaps, title, subtitle)
    #[zbus(property)]
    async fn tool_tip(&self) -> (String, Vec<(i32, i32, Vec<u8>)>, String, String) {
        let state = self.state.lock().await;
        (
            String::new(),
            vec![],
            "ScreenGuard".to_string(),
            state.tooltip.clone(),
        )
    }

    // Individual properties kept for compatibility with other environments.
    #[zbus(property)]
    fn tool_tip_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn tool_tip_icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        vec![]
    }

    #[zbus(property)]
    fn tool_tip_title(&self) -> &str {
        "ScreenGuard"
    }

    #[zbus(property)]
    async fn tool_tip_sub_title(&self) -> String {
        self.state.lock().await.tooltip.clone()
    }

    /// Left click: open the dashboard, or close it when it's open (#48).
    fn activate(&self, _x: i32, _y: i32) {
        open_dashboard(true);
    }
    fn context_menu(&self, _x: i32, _y: i32) {}
    fn secondary_activate(&self, _x: i32, _y: i32) {}

    #[zbus(signal)]
    async fn new_title(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_status(emitter: &SignalEmitter<'_>, status: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn x_ayatana_new_label(
        emitter: &SignalEmitter<'_>,
        label: &str,
        guide: &str,
    ) -> zbus::Result<()>;
}

/// Starts `screenguard-dashboard` (next to this binary, else from PATH). With
/// `toggle` (a click on the icon) a dashboard already open closes; otherwise
/// (the menu, login) it is shown again.
fn open_dashboard(toggle: bool) {
    let next_to_us = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("screenguard-dashboard")))
        .filter(|p| p.exists());
    let path = next_to_us.unwrap_or_else(|| "screenguard-dashboard".into());
    let mut cmd = std::process::Command::new(&path);
    if toggle {
        cmd.arg("--toggle");
    }
    spawn_reaped(&mut cmd);
}

/// Spawns and waits in a thread, so the exited child doesn't stay a zombie.
fn spawn_reaped(cmd: &mut std::process::Command) {
    match cmd.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => eprintln!("Could not start {:?}: {e}", cmd.get_program()),
    }
}

// ── StatusNotifierWatcher proxy ───────────────────────────────────────────────

#[proxy(
    interface = "org.kde.StatusNotifierWatcher",
    default_service = "org.kde.StatusNotifierWatcher",
    default_path = "/StatusNotifierWatcher"
)]
trait StatusNotifierWatcher {
    fn register_status_notifier_item(&self, service: &str) -> zbus::Result<()>;
}

// ── main ──────────────────────────────────────────────────────────────────────

/// Well-known name the running tray holds on the session bus.
const TRAY_BUS_NAME: &str = "org.screenguard.Tray";

/// Takes `TRAY_BUS_NAME` without queueing: false if another tray holds it.
async fn claim_single_instance(conn: &Connection) -> zbus::Result<bool> {
    use zbus::fdo::{RequestNameFlags, RequestNameReply};
    match conn.request_name_with_flags(TRAY_BUS_NAME, RequestNameFlags::DoNotQueue.into()).await {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => Ok(true),
        Ok(_) | Err(zbus::Error::NameTaken) => Ok(false),
        Err(e) => Err(e),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let uid = read_uid();

    // One tray per user session. The agent starts the tray for sessions already
    // open when it starts (after an update the old tray is stopped), and the
    // desktop's autostart starts one at login: whichever comes second leaves.
    let conn = Connection::session().await?;
    if !claim_single_instance(&conn).await? {
        eprintln!("screenguard-tray is already running in this session");
        return Ok(());
    }

    // Connect to system bus and wait for agent service.
    let sys_conn = Connection::system().await?;
    let agent = loop {
        if let Ok(p) = AgentInterfaceProxy::new(&sys_conn).await {
            if p.status(uid).await.is_ok() {
                break p;
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    };

    // Wait for an Active state before registering with the SNI watcher.
    // GNOME AppIndicator caches the initial status and drops Passive icons.
    let initial_state = loop {
        if let Ok(st) = fetch_status(&agent, uid).await {
            let s = TrayState::from_status(&st, &TraySettings::load());
            if s.is_active() {
                break s;
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    };

    let server_url = Arc::new(std::sync::Mutex::new(String::new()));
    let language = Arc::new(std::sync::Mutex::new(String::from("en")));
    let state = Arc::new(Mutex::new(initial_state));

    let pid = std::process::id();
    let service_name = format!("org.kde.StatusNotifierItem-{pid}-1");

    conn.request_name(service_name.as_str()).await?;

    conn.object_server()
        .at("/StatusNotifierItem", Sni { state: state.clone() })
        .await?;

    conn.object_server()
        .at(
            "/StatusNotifierItem/Menu",
            DbusMenu { server_url: server_url.clone(), language: language.clone() },
        )
        .await?;

    if let Ok(watcher) = StatusNotifierWatcherProxy::new(&conn).await {
        let _ = watcher.register_status_notifier_item(&service_name).await;
    }

    let iface_ref = conn
        .object_server()
        .interface::<_, Sni>("/StatusNotifierItem")
        .await?;
    let emitter = iface_ref.signal_emitter().clone();

    // not when the agent restarted the tray mid-session (after an update)
    let at_login = !std::env::args().any(|a| a == "--started-by-agent");
    if at_login && TraySettings::load().open_at_login {
        open_dashboard(false);
    }

    // Poll agent every 2 s and push SNI signals on change.
    let mut ticker = tokio::time::interval(Duration::from_secs(2));
    loop {
        ticker.tick().await;

        let st = match fetch_status(&agent, uid).await {
            Ok(v) => v,
            Err(_) => continue,
        };

        let new_state = TrayState::from_status(&st, &TraySettings::load());
        *server_url.lock().unwrap() = st.server_url;
        *language.lock().unwrap() = st.language;
        let mut current = state.lock().await;

        if new_state != *current {
            let new_status = new_state.status.clone();
            let new_label = new_state.label.clone();
            let label_changed = new_state.label != current.label;
            let icon_changed = new_state.icon != current.icon;
            let status_changed = new_state.status != current.status;
            let title_changed = new_state.title != current.title;
            let tooltip_changed = new_state.tooltip != current.tooltip;
            *current = new_state;
            drop(current);

            if title_changed {
                let _ = Sni::new_title(&emitter).await;
            }
            if label_changed {
                let _ = Sni::x_ayatana_new_label(&emitter, &new_label, "00h 00m").await;
            }
            if icon_changed {
                let _ = Sni::new_icon(&emitter).await;
            }
            if status_changed {
                let _ = Sni::new_status(&emitter, &new_status).await;
            }
            if tooltip_changed {
                let _ = Sni::new_tool_tip(&emitter).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_000_000;

    fn state(remaining: i64, enforce: &str, limited: Option<bool>) -> TrayState {
        TrayState::from_values(remaining, enforce, NOW, "en", limited, NOW)
    }

    #[test]
    fn long_limit_shows_countdown_not_unlimited() {
        // #25: a 9h daily limit must not be reported as "No time limit today".
        let s = state(9 * 3600, "allow", Some(true));
        assert_eq!(s.title, "9h 00m");
        assert_eq!(s.tooltip, "9h 00m remaining today");
    }

    #[test]
    fn no_limit_shows_unlimited() {
        let s = state(1440 * 60, "allow", Some(false));
        assert_eq!(s.title, "Unlimited");
        assert_eq!(s.tooltip, "No time limit today");
        assert_eq!(s.icon, IconKind::Unlimited);
    }

    #[test]
    fn legacy_agent_full_day_is_unlimited() {
        assert_eq!(state(1440 * 60, "allow", None).title, "Unlimited");
    }

    #[test]
    fn legacy_agent_long_limit_shows_countdown() {
        assert_eq!(state(9 * 3600, "allow", None).title, "9h 00m");
    }

    #[test]
    fn short_remaining_shows_minutes() {
        let s = state(45 * 60, "allow", Some(true));
        assert_eq!(s.title, "45m");
        assert_eq!(s.icon, IconKind::Normal { fraction: None });
    }

    #[test]
    fn no_local_countdown_between_updates() {
        // #54: an update 60 s old still shows what it said, so the next update
        // with the same minutes cannot make the display jump back up.
        let s = TrayState::from_values(10 * 60, "allow", NOW - 60, "en", Some(true), NOW);
        assert_eq!(s.title, "10m");
    }

    #[test]
    fn last_minute_shows_less_than_a_minute() {
        let s = state(60, "warn", Some(true));
        assert_eq!(s.title, "<1m");
        assert_eq!(s.tooltip, "Warning — <1m remaining");
        assert_eq!(s.icon, IconKind::LastMinutes(1));
        assert_eq!(state(2 * 60, "warn", Some(true)).title, "2m");
    }

    #[test]
    fn hours_keep_minutes() {
        assert_eq!(state(3600 + 5 * 60, "allow", Some(true)).title, "1h 05m");
        assert_eq!(state(3600, "allow", Some(true)).title, "1h 00m");
    }

    #[test]
    fn warn_state() {
        let s = state(5 * 60, "warn", Some(true));
        assert_eq!(s.icon_name, "dialog-warning");
        assert_eq!(s.tooltip, "Warning — 5m remaining");
    }

    #[test]
    fn lock_state() {
        let s = state(0, "lock", Some(true));
        assert_eq!(s.status, "NeedsAttention");
        assert_eq!(s.title, "Locked");
        assert_eq!(s.icon, IconKind::Locked);
    }

    #[test]
    fn stale_or_missing_update_is_passive() {
        assert!(!TrayState::from_values(3600, "allow", 0, "en", Some(true), NOW).is_active());
        let stale = TrayState::from_values(3600, "allow", NOW - 121, "en", Some(true), NOW);
        assert!(!stale.is_active());
    }

    #[test]
    fn localized_tooltip() {
        let s = TrayState::from_values(2 * 3600, "allow", NOW, "de", Some(true), NOW);
        assert_eq!(s.tooltip, "Noch 2h 00m heute");
    }

    #[test]
    fn usage_adds_the_bar_and_limited_groups_to_the_tooltip() {
        use common::child_usage::{GroupUsageView, TotalUsage};
        let g = |id: &str, limit: Option<u64>, used: u64| GroupUsageView { id: id.into(), name: id.into(), builtin: None, limit_seconds: limit, used_seconds: used };
        let u = ChildUsage {
            language: "en".into(),
            total: TotalUsage { limit_seconds: Some(4 * 3600), remaining_seconds: 3600, limited: true, ..Default::default() },
            groups: vec![g("Games", Some(3600), 2700), g("School", None, 60), g("Chat", Some(0), 0), GroupUsageView { builtin: Some("blocked".into()), ..g("Blocked", Some(0), 0) }],
            ..Default::default()
        };
        let mut s = state(3600, "allow", Some(true));
        s.add_usage(&u);
        assert_eq!(s.icon, IconKind::Normal { fraction: Some(0.25) });
        assert_eq!(s.tooltip, "1h 00m remaining today\nGames: 15m left\nChat: no time left");
    }

    #[test]
    fn label_follows_the_setting() {
        let st = AgentStatus {
            remaining_seconds: 1800, enforce: "allow".into(), updated_at: 0, server_url: String::new(),
            language: "en".into(), limited: Some(true), usage: None,
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let st = AgentStatus { updated_at: now, ..st };
        assert_eq!(TrayState::from_status(&st, &TraySettings::default()).label, "30m");
        let off = TraySettings { show_label: false, ..Default::default() };
        assert_eq!(TrayState::from_status(&st, &off).label, "");
    }
}

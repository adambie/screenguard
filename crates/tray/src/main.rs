mod i18n;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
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

    /// Returns (updated_at, groups) for the app groups with a limit today.
    async fn app_groups(&self, uid: u32) -> zbus::Result<(u64, Vec<WireAppGroup>)>;
}

/// (name, not allowed today, remaining_seconds) of one limited app group.
type WireAppGroup = (String, bool, u64);

/// Agent status as seen by the tray. `limited` is `None` when talking to an
/// older agent that only exposes `Status`.
struct AgentStatus {
    remaining_seconds: i64,
    enforce: String,
    updated_at: u64,
    server_url: String,
    language: String,
    limited: Option<bool>,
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
        });
    }
    let (remaining_seconds, enforce, updated_at, server_url, language) = agent.status(uid).await?;
    Ok(AgentStatus { remaining_seconds, enforce, updated_at, server_url, language, limited: None })
}

/// One managed-app group with a limit today, as reported by the agent.
struct AppGroup {
    name: String,
    blocked: bool,
    remaining_seconds: u64,
}

/// The agent's last app group report; `updated_at` 0 = none.
#[derive(Default)]
struct GroupReport {
    updated_at: u64,
    groups: Vec<AppGroup>,
}

/// Group reports older than this are not shown; the agent refreshes every 5 s.
const GROUP_FRESH_SECS: u64 = 30;

/// How long to leave an agent without `AppGroups` alone before asking again.
const OLD_AGENT_RETRY: Duration = Duration::from_secs(300);

/// App group data kept between polls.
#[derive(Default)]
struct GroupFeed {
    report: GroupReport,
    retry_at: Option<Instant>,
}

impl GroupFeed {
    /// On errors other than an agent too old for `AppGroups` the previous
    /// report stays; its `updated_at` lets it expire if the agent is gone.
    async fn poll(&mut self, agent: &AgentInterfaceProxy<'_>, uid: u32) {
        if self.retry_at.is_some_and(|t| Instant::now() < t) {
            return;
        }
        match agent.app_groups(uid).await {
            Ok((updated_at, groups)) => {
                let groups = groups
                    .into_iter()
                    .map(|(name, blocked, remaining_seconds)| AppGroup { name, blocked, remaining_seconds })
                    .collect();
                self.report = GroupReport { updated_at, groups };
            }
            Err(e) if is_unknown_method(&e) => {
                self.report = GroupReport::default();
                self.retry_at = Some(Instant::now() + OLD_AGENT_RETRY);
            }
            Err(_) => {}
        }
    }
}

fn is_unknown_method(e: &zbus::Error) -> bool {
    matches!(e, zbus::Error::MethodError(name, ..) if name.as_str() == "org.freedesktop.DBus.Error.UnknownMethod")
}

// ── tray state ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
struct TrayState {
    status: String,
    icon_name: String,
    title: String,
    tooltip: String,
    /// One line per limited app group; also shown as menu items.
    group_lines: Vec<String>,
}

impl TrayState {
    fn passive(lang: &str) -> Self {
        Self {
            status: "Passive".into(),
            icon_name: "chronometer".into(),
            title: "ScreenGuard".into(),
            tooltip: i18n::tooltip_unavailable(lang).into(),
            group_lines: Vec::new(),
        }
    }

    fn from_status(st: &AgentStatus, groups: &GroupReport) -> Self {
        let now_ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        Self::from_values(
            st.remaining_seconds,
            &st.enforce,
            st.updated_at,
            &st.language,
            st.limited,
            now_ts,
        )
        .with_groups(&st.language, groups, now_ts)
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
                group_lines: Vec::new(),
            },
            "warn" => Self {
                status: "Active".into(),
                icon_name: "dialog-warning".into(),
                title: fmt_remaining(effective),
                tooltip: i18n::tooltip_warning(lang, &fmt_remaining(effective)),
                group_lines: Vec::new(),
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
                    group_lines: Vec::new(),
                }
            }
        }
    }

    /// Adds the app group lines below the screen-time line while the group
    /// report is fresh, also when the screen-time status is not: offline the
    /// agent keeps enforcing group limits. Not when locked: no app is usable then.
    fn with_groups(mut self, lang: &str, report: &GroupReport, now_ts: u64) -> Self {
        let fresh = report.updated_at != 0 && now_ts.saturating_sub(report.updated_at) <= GROUP_FRESH_SECS;
        if !fresh || self.status == "NeedsAttention" {
            return self;
        }
        self.group_lines = report.groups.iter().map(|g| group_line(lang, g)).collect();
        for line in &self.group_lines {
            self.tooltip.push('\n');
            self.tooltip.push_str(line);
        }
        self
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

/// "Games: 25m left". The agent's remaining time is used as-is: group time
/// only runs while one of the group's apps is open.
fn group_line(lang: &str, g: &AppGroup) -> String {
    if g.blocked {
        i18n::group_blocked(lang, &g.name)
    } else if g.remaining_seconds == 0 {
        i18n::group_time_up(lang, &g.name)
    } else {
        i18n::group_remaining(lang, &g.name, &fmt_group_remaining(g.remaining_seconds))
    }
}

/// Whole minutes, rounded up so "0m" never shows while time is left.
fn fmt_group_remaining(secs: u64) -> String {
    let mins = secs.div_ceil(60);
    let (h, m) = (mins / 60, mins % 60);
    if h > 0 { format!("{h}h {m:02}m") } else { format!("{m}m") }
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

// ── bitmap font renderer ──────────────────────────────────────────────────────

const FONT_W: usize = 4;
const FONT_H: usize = 5;

const GLYPHS: &[(char, [u8; FONT_H])] = &[
    ('0', [0b0110, 0b1010, 0b1010, 0b1010, 0b0110]),
    ('1', [0b0010, 0b0110, 0b0010, 0b0010, 0b0111]),
    ('2', [0b0110, 0b1010, 0b0100, 0b1000, 0b1110]),
    ('3', [0b1110, 0b0010, 0b0110, 0b0010, 0b1110]),
    ('4', [0b1010, 0b1010, 0b1110, 0b0010, 0b0010]),
    ('5', [0b1110, 0b1000, 0b1110, 0b0010, 0b1110]),
    ('6', [0b0110, 0b1000, 0b1110, 0b1010, 0b0110]),
    ('7', [0b1110, 0b0010, 0b0100, 0b0100, 0b0100]),
    ('8', [0b0110, 0b1010, 0b0110, 0b1010, 0b0110]),
    ('9', [0b0110, 0b1010, 0b0110, 0b0010, 0b0110]),
    ('h', [0b1000, 0b1000, 0b1110, 0b1010, 0b1010]),
    ('m', [0b0000, 0b1010, 0b1110, 0b1010, 0b1010]),
    ('s', [0b0110, 0b1000, 0b0110, 0b0010, 0b1100]),
    ('U', [0b1010, 0b1010, 0b1010, 0b1010, 0b0110]),
    ('L', [0b1000, 0b1000, 0b1000, 0b1000, 0b1110]),
    ('!', [0b0100, 0b0100, 0b0100, 0b0000, 0b0100]),
    ('<', [0b0010, 0b0100, 0b1000, 0b0100, 0b0010]),
    (' ', [0b0000, 0b0000, 0b0000, 0b0000, 0b0000]),
];

fn glyph(c: char) -> [u8; FONT_H] {
    GLYPHS
        .iter()
        .find(|(ch, _)| *ch == c)
        .map(|(_, g)| *g)
        .unwrap_or([0u8; FONT_H])
}

fn render_text_icon(text: &str, fg: u32, bg: u32) -> (i32, i32, Vec<u8>) {
    const W: usize = 22;
    const H: usize = 22;
    const SCALE: usize = 2;

    let chars: Vec<char> = text.chars().collect();
    let text_w = chars.len() * (FONT_W * SCALE + 1);
    let text_h = FONT_H * SCALE;

    let x0 = ((W as isize - text_w as isize) / 2).max(0) as usize;
    let y0 = ((H as isize - text_h as isize) / 2).max(0) as usize;

    let mut buf = vec![bg; W * H];

    for (ci, &c) in chars.iter().enumerate() {
        let glyph_data = glyph(c);
        let cx = x0 + ci * (FONT_W * SCALE + 1);
        for row in 0..FONT_H {
            for col in 0..FONT_W {
                let bit = (glyph_data[row] >> (FONT_W - 1 - col)) & 1;
                if bit == 1 {
                    for dy in 0..SCALE {
                        for dx in 0..SCALE {
                            let px = cx + col * SCALE + dx;
                            let py = y0 + row * SCALE + dy;
                            if px < W && py < H {
                                buf[py * W + px] = fg;
                            }
                        }
                    }
                }
            }
        }
    }

    let bytes: Vec<u8> = buf.iter().flat_map(|&px| px.to_be_bytes()).collect();
    (W as i32, H as i32, bytes)
}

/// Short label for the KDE pixmap: first space-separated word of title.
/// "1h 23m" → "1h", "45m 30s" → "45m", "Unlimited" → "U", "Locked" → "L!"
fn pixmap_label(state: &TrayState) -> String {
    match state.title.as_str() {
        "Unlimited" => "U".into(),
        "Locked" => "L!".into(),
        other => other.split_whitespace().next().unwrap_or("").to_string(),
    }
}

fn make_pixmap(state: &TrayState) -> Vec<(i32, i32, Vec<u8>)> {
    let fg: u32 = match state.status.as_str() {
        "NeedsAttention" => 0xFF_FF4444,
        "Active" if state.icon_name == "dialog-warning" => 0xFF_FFA500,
        _ => 0xFF_FFFFFF,
    };
    let bg: u32 = 0x00_000000;
    let label = pixmap_label(state);
    let (w, h, data) = render_text_icon(&label, fg, bg);
    vec![(w, h, data)]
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

/// Group lines get ids from here on, clear of the fixed items (1, 2, 10-12, 99).
const GROUP_ITEM_BASE: i32 = 1000;

/// dbusmenu reads `_` as an access-key marker; `__` is a literal underscore.
fn menu_label(text: &str) -> String {
    text.replace('_', "__")
}

struct MenuState {
    server_url: String,
    group_lines: Vec<String>,
    revision: u32,
}

/// What the menu host has to be told after `MenuState::update`.
#[derive(Debug, PartialEq)]
enum MenuChange {
    Unchanged,
    /// New `label` of these items; the layout is the same.
    Labels(Vec<(i32, String)>),
    /// Items appeared, disappeared or changed state; `revision` was bumped.
    Layout,
}

impl MenuState {
    fn update(&mut self, server_url: String, group_lines: Vec<String>) -> MenuChange {
        let change = if group_lines.len() != self.group_lines.len()
            || server_url.is_empty() != self.server_url.is_empty()
        {
            self.revision += 1;
            MenuChange::Layout
        } else {
            let labels: Vec<_> = (GROUP_ITEM_BASE..)
                .zip(self.group_lines.iter().zip(&group_lines))
                .filter(|(_, (old, new))| old != new)
                .map(|(id, (_, new))| (id, menu_label(new)))
                .collect();
            if labels.is_empty() { MenuChange::Unchanged } else { MenuChange::Labels(labels) }
        };
        self.server_url = server_url;
        self.group_lines = group_lines;
        change
    }
}

struct DbusMenu {
    menu: Arc<std::sync::Mutex<MenuState>>,
}

#[interface(name = "com.canonical.dbusmenu")]
impl DbusMenu {
    fn get_layout(
        &self,
        _parent_id: i32,
        _recursion: i32,
        _props: Vec<String>,
    ) -> (u32, MenuItem) {
        let menu = self.menu.lock().unwrap();
        let version_label = concat!("ScreenGuard ", env!("SCREENGUARD_VERSION"));
        let mut children = vec![label_item(10, version_label, false), separator_item(11)];
        if !menu.group_lines.is_empty() {
            children.extend(
                (GROUP_ITEM_BASE..)
                    .zip(&menu.group_lines)
                    .map(|(id, line)| label_item(id, &menu_label(line), false)),
            );
            children.push(separator_item(12));
        }
        children.extend([
            label_item(1, "Open Admin Page", !menu.server_url.is_empty()),
            separator_item(2),
            label_item(99, "Quit", true),
        ]);
        let root: MenuItem = (0, MenuProps::new(), children);
        (menu.revision, root)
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
                let url = self.menu.lock().unwrap().server_url.clone();
                if !url.is_empty() {
                    let _ = std::process::Command::new("xdg-open").arg(&url).spawn();
                }
            }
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

    #[zbus(property)]
    async fn icon_name(&self) -> String {
        self.state.lock().await.icon_name.clone()
    }

    #[zbus(property)]
    async fn icon_pixmap(&self) -> Vec<(i32, i32, Vec<u8>)> {
        make_pixmap(&*self.state.lock().await)
    }

    #[zbus(property)]
    async fn x_ayatana_label(&self) -> String {
        self.state.lock().await.title.clone()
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
            "chronometer".to_string(),
            vec![],
            "ScreenGuard".to_string(),
            state.tooltip.clone(),
        )
    }

    // Individual properties kept for compatibility with other environments.
    #[zbus(property)]
    fn tool_tip_icon_name(&self) -> &str {
        "chronometer"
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

    fn activate(&self, _x: i32, _y: i32) {}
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

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let uid = read_uid();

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
    let mut groups = GroupFeed::default();
    let (initial_state, server_url) = loop {
        if let Ok(st) = fetch_status(&agent, uid).await {
            groups.poll(&agent, uid).await;
            let s = TrayState::from_status(&st, &groups.report);
            if s.is_active() {
                break (s, st.server_url);
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    };

    let menu = Arc::new(std::sync::Mutex::new(MenuState {
        server_url,
        group_lines: initial_state.group_lines.clone(),
        revision: 1,
    }));
    let state = Arc::new(Mutex::new(initial_state));

    let pid = std::process::id();
    let service_name = format!("org.kde.StatusNotifierItem-{pid}-1");

    let conn = Connection::session().await?;
    conn.request_name(service_name.as_str()).await?;

    conn.object_server()
        .at("/StatusNotifierItem", Sni { state: state.clone() })
        .await?;

    conn.object_server()
        .at(
            "/StatusNotifierItem/Menu",
            DbusMenu { menu: menu.clone() },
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
    let menu_emitter = conn
        .object_server()
        .interface::<_, DbusMenu>("/StatusNotifierItem/Menu")
        .await?
        .signal_emitter()
        .clone();

    // Poll agent every 2 s and push SNI signals on change.
    let mut ticker = tokio::time::interval(Duration::from_secs(2));
    loop {
        ticker.tick().await;

        let st = match fetch_status(&agent, uid).await {
            Ok(v) => v,
            Err(_) => continue,
        };

        groups.poll(&agent, uid).await;
        let new_state = TrayState::from_status(&st, &groups.report);
        let (change, revision) = {
            let mut m = menu.lock().unwrap();
            let change = m.update(st.server_url, new_state.group_lines.clone());
            (change, m.revision)
        };
        match change {
            MenuChange::Unchanged => {}
            MenuChange::Labels(labels) => {
                let updated = labels
                    .into_iter()
                    .map(|(id, label)| (id, MenuProps::from([("label".to_string(), str_ov(&label))])))
                    .collect();
                let _ = DbusMenu::items_properties_updated(&menu_emitter, updated, vec![]).await;
            }
            MenuChange::Layout => {
                let _ = DbusMenu::layout_updated(&menu_emitter, revision, 0).await;
            }
        }
        let mut current = state.lock().await;

        if new_state != *current {
            let new_status = new_state.status.clone();
            let new_title = new_state.title.clone();
            let icon_changed = new_state.icon_name != current.icon_name
                || new_state.title != current.title;
            let status_changed = new_state.status != current.status;
            let title_changed = new_state.title != current.title;
            let tooltip_changed = new_state.tooltip != current.tooltip;
            *current = new_state;
            drop(current);

            if title_changed {
                let _ = Sni::new_title(&emitter).await;
                let _ = Sni::x_ayatana_new_label(&emitter, &new_title, "00h 00m").await;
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
        assert_eq!(pixmap_label(&s), "U");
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
        assert_eq!(pixmap_label(&s), "45m");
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
        assert_eq!(pixmap_label(&s), "<1m");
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
        assert_eq!(pixmap_label(&s), "L!");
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

    fn group(name: &str, blocked: bool, remaining_seconds: u64) -> AppGroup {
        AppGroup { name: name.into(), blocked, remaining_seconds }
    }

    fn report(updated_at: u64, groups: Vec<AppGroup>) -> GroupReport {
        GroupReport { updated_at, groups }
    }

    fn groups() -> GroupReport {
        report(NOW, vec![group("Games", false, 25 * 60), group("Social", true, 0), group("Video", false, 0)])
    }

    fn with_groups(s: TrayState, report: &GroupReport) -> TrayState {
        s.with_groups("en", report, NOW)
    }

    #[test]
    fn group_lines_in_agent_order() {
        let s = with_groups(state(3600, "allow", Some(true)), &groups());
        assert_eq!(
            s.group_lines,
            ["Games: 25m left", "Social: not allowed today", "Video: time's up"]
        );
    }

    #[test]
    fn group_lines_follow_screen_time_in_tooltip() {
        let s = with_groups(state(3600, "allow", Some(true)), &groups());
        assert_eq!(
            s.tooltip,
            "1h 00m remaining today\nGames: 25m left\nSocial: not allowed today\nVideo: time's up"
        );
        assert_eq!(s.title, "1h 00m");
    }

    #[test]
    fn group_time_rounds_up_to_whole_minutes() {
        let line = |secs| group_line("en", &group("Games", false, secs));
        assert_eq!(line(1), "Games: 1m left");
        assert_eq!(line(60), "Games: 1m left");
        assert_eq!(line(61), "Games: 2m left");
        assert_eq!(line(90 * 60), "Games: 1h 30m left");
    }

    #[test]
    fn blocked_group_wins_over_remaining_time() {
        assert_eq!(group_line("en", &group("Games", true, 600)), "Games: not allowed today");
    }

    #[test]
    fn no_groups_leaves_tooltip_unchanged() {
        let s = with_groups(state(3600, "allow", Some(true)), &report(NOW, vec![]));
        assert_eq!(s.tooltip, "1h 00m remaining today");
        assert!(s.group_lines.is_empty());
    }

    #[test]
    fn warn_state_shows_groups() {
        let s = with_groups(state(5 * 60, "warn", Some(true)), &groups());
        assert_eq!(s.group_lines.len(), 3);
        assert!(s.tooltip.starts_with("Warning — 5m 00s remaining\nGames: 25m left"));
    }

    #[test]
    fn fresh_groups_show_while_screen_time_is_passive() {
        let passive = TrayState::from_values(3600, "allow", NOW - 600, "en", Some(true), NOW);
        let s = with_groups(passive, &groups());
        assert!(!s.is_active());
        assert_eq!(s.group_lines.len(), 3);
        assert!(s.tooltip.starts_with("Status unavailable\nGames: 25m left"));
    }

    #[test]
    fn stale_or_missing_group_report_is_hidden() {
        let active = || state(3600, "allow", Some(true));
        let mut stale = groups();
        stale.updated_at = NOW - GROUP_FRESH_SECS - 1;
        let s = with_groups(active(), &stale);
        assert!(s.group_lines.is_empty());
        assert_eq!(s.tooltip, "1h 00m remaining today");
        let mut recent = groups();
        recent.updated_at = NOW - GROUP_FRESH_SECS;
        assert_eq!(with_groups(active(), &recent).group_lines.len(), 3);
        assert!(with_groups(active(), &GroupReport::default()).group_lines.is_empty());
    }

    #[test]
    fn locked_hides_groups() {
        let locked = with_groups(state(0, "lock", Some(true)), &groups());
        assert!(locked.group_lines.is_empty());
        assert_eq!(locked.tooltip, "Screen time limit reached");
    }

    #[test]
    fn localized_group_lines() {
        let s = TrayState::from_values(2 * 3600, "allow", NOW, "hu", Some(true), NOW).with_groups(
            "hu",
            &report(NOW, vec![group("Játékok", false, 25 * 60), group("Közösségi", true, 0)]),
            NOW,
        );
        assert_eq!(s.tooltip, "Ma még 2h 00m maradt\nJátékok: még 25m\nKözösségi: ma nem engedélyezett");
    }

    #[test]
    fn menu_label_escapes_underscores() {
        assert_eq!(menu_label("my_games: 5m left"), "my__games: 5m left");
    }

    fn menu(server_url: &str, group_lines: &[&str]) -> MenuState {
        MenuState {
            server_url: server_url.into(),
            group_lines: lines(group_lines),
            revision: 1,
        }
    }

    fn lines(l: &[&str]) -> Vec<String> {
        l.iter().map(|l| l.to_string()).collect()
    }

    #[test]
    fn changed_group_text_updates_labels_only() {
        let mut m = menu("http://s", &["A_1: 5m left", "B: 3m left"]);
        let change = m.update("http://s".into(), lines(&["A_1: 4m left", "B: 3m left"]));
        assert_eq!(change, MenuChange::Labels(vec![(GROUP_ITEM_BASE, "A__1: 4m left".into())]));
        assert_eq!(m.revision, 1);
        assert_eq!(m.update("http://s".into(), lines(&["A_1: 4m left", "B: 3m left"])), MenuChange::Unchanged);
    }

    #[test]
    fn added_group_or_admin_link_change_updates_layout() {
        let mut m = menu("http://s", &["A: 5m left"]);
        assert_eq!(m.update("http://s".into(), lines(&["A: 5m left", "B: 1m left"])), MenuChange::Layout);
        assert_eq!(m.revision, 2);
        assert_eq!(m.update(String::new(), lines(&["A: 5m left", "B: 1m left"])), MenuChange::Layout);
        assert_eq!(m.revision, 3);
        assert_eq!(m.update(String::new(), vec![]), MenuChange::Layout);
        assert_eq!(m.revision, 4);
    }
}

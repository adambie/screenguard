//! `screenguard-dashboard`: the child's window (#48), opened by a left click on
//! the tray. Shows today's time from the agent and keeps the child's own tray
//! settings. Starting it while one runs in the session closes that one, so the
//! tray icon toggles the window.

mod i18n;
mod view;

use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::child_usage::{ChildUsage, TotalUsage};
use common::usage_history::UsageHistory;
use common::tray_settings::{Theme as ThemeSetting, TraySettings};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use zbus::{interface, proxy, Connection};

use i18n::{fill, tr, K};

slint::include_modules!();

const BUS_NAME: &str = "org.screenguard.Dashboard";
const BUS_PATH: &str = "/org/screenguard/Dashboard";

#[proxy(
    interface = "org.screenguard.Agent1",
    default_service = "org.screenguard.Agent",
    default_path = "/org/screenguard/Agent"
)]
trait Agent {
    async fn status2(&self, uid: u32) -> zbus::Result<(i64, String, u64, String, String, bool)>;
    async fn usage(&self) -> zbus::Result<String>;
    async fn history(&self) -> zbus::Result<String>;
}

#[proxy(interface = "org.screenguard.Dashboard1", default_service = "org.screenguard.Dashboard", default_path = "/org/screenguard/Dashboard")]
trait Running {
    async fn toggle(&self) -> zbus::Result<()>;
}

#[proxy(interface = "org.freedesktop.portal.Settings", default_service = "org.freedesktop.portal.Desktop", default_path = "/org/freedesktop/portal/desktop")]
trait PortalSettings {
    fn read_one(&self, namespace: &str, key: &str) -> zbus::Result<zbus::zvariant::OwnedValue>;
    fn read(&self, namespace: &str, key: &str) -> zbus::Result<zbus::zvariant::OwnedValue>;
}

/// The running dashboard's interface. A second start with `--toggle` (a click on
/// the tray icon) closes it; without (the menu, login) it replaces it, because
/// on Wayland only a new window comes to the front, an open one can't be raised.
struct Running;

#[interface(name = "org.screenguard.Dashboard1")]
impl Running {
    fn toggle(&self) {
        let _ = slint::invoke_from_event_loop(|| {
            let _ = slint::quit_event_loop();
        });
    }
}

/// What the window works from; the UI thread re-renders from it.
#[derive(Default)]
struct Model {
    usage: ChildUsage,
    settings: TraySettings,
    system_dark: bool,
    /// The agent answers `History` (agents before the week graph don't): cards open.
    history_ok: bool,
    history: Option<UsageHistory>,
    /// The counter whose last 7 days are shown; never saved, so the window
    /// always opens on today.
    week_key: Option<String>,
}

fn uid() -> u32 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("Uid:"))?.split_whitespace().nth(1)?.parse().ok())
        .unwrap_or(0)
}

/// The full name from /etc/passwd (first GECOS field), else the login name.
fn display_name(uid: u32) -> String {
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    passwd
        .lines()
        .map(|l| l.split(':').collect::<Vec<_>>())
        .find(|f| f.len() > 4 && f[2].parse() == Ok(uid))
        .map(|f| {
            let full = f[4].split(',').next().unwrap_or("").trim();
            let first = full.split_whitespace().next().unwrap_or("");
            if first.is_empty() { f[0].to_string() } else { first.to_string() }
        })
        .unwrap_or_else(|| std::env::var("USER").unwrap_or_default())
}

/// The caller's day from the agent; an agent from before #48 only has `Status2`.
async fn fetch(agent: &AgentProxy<'_>, uid: u32) -> Option<ChildUsage> {
    if let Ok(json) = agent.usage().await
        && let Ok(u) = serde_json::from_str(&json)
    {
        return Some(u);
    }
    let (remaining, enforce, updated_at, _, language, limited) = agent.status2(uid).await.ok()?;
    Some(ChildUsage {
        enforce,
        updated_at,
        language,
        total: TotalUsage { remaining_seconds: remaining, limited, ..Default::default() },
        ..Default::default()
    })
}

/// GNOME / KDE dark preference through the desktop portal (1 = dark).
async fn system_prefers_dark(conn: &Connection) -> bool {
    let Ok(p) = PortalSettingsProxy::new(conn).await else { return false };
    let v = match p.read_one("org.freedesktop.appearance", "color-scheme").await {
        Ok(v) => v,
        // portals before ReadOne wrap the value in one more variant
        Err(_) => match p.read("org.freedesktop.appearance", "color-scheme").await {
            Ok(v) => v,
            Err(_) => return false,
        },
    };
    color_scheme_is_dark(&v)
}

fn color_scheme_is_dark(v: &zbus::zvariant::Value<'_>) -> bool {
    match v {
        zbus::zvariant::Value::U32(n) => *n == 1,
        zbus::zvariant::Value::Value(inner) => color_scheme_is_dark(inner),
        _ => false,
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

/// The ring's arc for `fraction` of a full turn, clockwise from 12 o'clock,
/// on the 124×124 box (centre 62, radius 54). Empty string = no arc.
fn ring_path(fraction: f32) -> String {
    let f = fraction.clamp(0.0, 1.0);
    if f <= 0.001 {
        return String::new();
    }
    if f >= 0.999 {
        return "M62 8a54 54 0 1 1 0 108a54 54 0 1 1 0-108".into();
    }
    let a = f * std::f32::consts::TAU;
    let (x, y) = (62.0 + 54.0 * a.sin(), 62.0 - 54.0 * a.cos());
    let large = if f > 0.5 { 1 } else { 0 };
    format!("M62 8A54 54 0 {large} 1 {x:.2} {y:.2}")
}

fn choice(c: &view::Choice) -> ChoiceData {
    ChoiceData { key: c.key.clone().into(), label: c.label.clone().into(), detail: c.detail.clone().into(), checked: c.checked }
}

fn strings(w: &DashboardWindow, lang: &str, name: &str) {
    w.set_greeting(fill(lang, K::Hello, &[("n", name)]).into());
    let date = chrono::Local::now().format_localized("%A, %x", i18n::chrono_locale(lang)).to_string();
    w.set_date_line(capitalize(&date).into());
    w.set_s_screen_time(tr(lang, K::ScreenTimeToday).to_uppercase().into());
    w.set_s_settings(tr(lang, K::Settings).into());
    w.set_s_back(tr(lang, K::Back).into());
    w.set_s_offline(tr(lang, K::Offline).into());
    w.set_s_offline_hint(tr(lang, K::OfflineHint).into());
    w.set_s_nothing(tr(lang, K::Nothing).into());
    w.set_s_counters(tr(lang, K::CountersShown).to_uppercase().into());
    w.set_s_automatic(tr(lang, K::Automatic).into());
    w.set_s_automatic_hint(tr(lang, K::AutomaticHint).into());
    w.set_s_choose(tr(lang, K::Choose).into());
    w.set_s_groups(tr(lang, K::AppGroups).into());
    w.set_s_apps(tr(lang, K::AppsHint).into());
    w.set_s_no_apps(tr(lang, K::NoAppsYet).into());
    w.set_s_tray(tr(lang, K::TrayAndWindow).to_uppercase().into());
    w.set_s_show_label(tr(lang, K::ShowLabel).into());
    w.set_s_open_at_login(tr(lang, K::OpenAtLogin).into());
    w.set_s_theme(tr(lang, K::Theme).to_uppercase().into());
    w.set_s_show_week(tr(lang, K::ShowWeek).into());
    w.set_s_last_7_days(tr(lang, K::Last7Days).into());
    w.set_s_week_total(tr(lang, K::WeekTotal).to_uppercase().into());
    w.set_s_daily_average(tr(lang, K::DailyAverage).to_uppercase().into());
    w.set_s_most_used(tr(lang, K::MostUsed).to_uppercase().into());
    let themes: Vec<SharedString> = [K::ThemeSystem, K::ThemeLight, K::ThemeDark].iter().map(|k| tr(lang, *k).into()).collect();
    if let Some(m) = update_list(w.get_s_themes(), themes) {
        w.set_s_themes(m);
    }
}

/// Updates a list in place, so rows keep their elements (and keyboard focus)
/// across re-renders; returns a new model only the first time.
fn update_list<T: Clone + PartialEq + 'static>(current: ModelRc<T>, new: Vec<T>) -> Option<ModelRc<T>> {
    use slint::Model;
    match current.as_any().downcast_ref::<VecModel<T>>() {
        Some(m) if m.row_count() == new.len() => {
            for (i, item) in new.into_iter().enumerate() {
                if m.row_data(i).as_ref() != Some(&item) {
                    m.set_row_data(i, item);
                }
            }
            None
        }
        Some(m) => {
            m.set_vec(new);
            None
        }
        None => Some(ModelRc::new(VecModel::from(new))),
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// Pushes the model into the window.
fn render(w: &DashboardWindow, m: &Model, name: &str) {
    let lang = if m.usage.language.is_empty() { "en" } else { m.usage.language.as_str() };
    strings(w, lang, name);
    let d = view::dashboard(&m.usage, &m.settings, now());
    w.set_offline(d.offline);
    w.set_nothing_chosen(d.nothing_chosen);
    w.set_updated(d.updated.into());
    w.set_hero(match d.hero {
        Some(h) => HeroData {
            visible: true,
            ring_path: ring_path(h.fraction).into(),
            ring_text: h.ring_text.into(),
            ring_sub: h.ring_sub.into(),
            headline: h.headline.into(),
            used: h.used.into(),
            window: h.window.into(),
            tone: h.tone as i32,
        },
        None => HeroData::default(),
    });
    let rows: Vec<RowData> = d
        .rows
        .into_iter()
        .map(|r| RowData {
            key: r.key.into(),
            glyph: r.glyph as i32,
            title: r.title.into(),
            value: r.value.into(),
            tone: r.tone as i32,
            has_progress: r.progress.is_some(),
            progress: r.progress.unwrap_or(0.0),
            detail: r.detail.into(),
        })
        .collect();
    if let Some(m) = update_list(w.get_rows(), rows) {
        w.set_rows(m);
    }

    w.set_can_open(m.history_ok);
    render_week(w, m);

    let s = view::settings_view(&m.usage, &m.settings);
    w.set_chosen_mode(s.chosen_mode);
    w.set_total_choice(choice(&s.total));
    if let Some(m) = update_list(w.get_group_choices(), s.groups.iter().map(choice).collect()) {
        w.set_group_choices(m);
    }
    if let Some(m) = update_list(w.get_app_choices(), s.apps.iter().map(choice).collect()) {
        w.set_app_choices(m);
    }
    w.set_show_label(s.show_label);
    w.set_open_at_login(s.open_at_login);
    w.set_theme_index(s.theme);
    let dark = match m.settings.theme {
        ThemeSetting::System => m.system_dark,
        ThemeSetting::Light => false,
        ThemeSetting::Dark => true,
    };
    w.global::<Theme>().set_dark(dark);
}

/// The week view, when one is open and its history has arrived.
fn render_week(w: &DashboardWindow, m: &Model) {
    let (Some(key), Some(h)) = (&m.week_key, &m.history) else { return };
    let Some(wk) = view::week(h, &m.usage, &m.settings, key) else { return };
    w.set_week(WeekData {
        glyph: wk.glyph as i32,
        title: wk.title.into(),
        total: wk.total.into(),
        average: wk.average.into(),
        limit_legend: wk.limit_legend.into(),
        group_line: wk.group_line.into(),
        footnote: wk.footnote.into(),
    });
    let bars = wk
        .bars
        .into_iter()
        .map(|b| BarData {
            label: b.label.into(),
            value: b.value.into(),
            height: b.height,
            has_limit: b.limit.is_some(),
            limit: b.limit.unwrap_or(0.0),
            today: b.today,
        })
        .collect();
    if let Some(m) = update_list(w.get_week_bars(), bars) {
        w.set_week_bars(m);
    }
    let top = wk.top.into_iter().map(|a| TopAppData { name: a.name.into(), value: a.value.into(), share: a.share }).collect();
    if let Some(m) = update_list(w.get_week_top(), top) {
        w.set_week_top(m);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build()?;

    // `--demo <file.json> [--settings] [--history <file.json> --week <key>] [--name <n>]`:
    // show a saved `ChildUsage` (and `UsageHistory`) without the agent, for
    // screenshots and design work.
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--demo") {
        let json = std::fs::read_to_string(args.get(i + 1).ok_or("--demo needs a file")?)?;
        let mut usage: ChildUsage = serde_json::from_str(&json)?;
        usage.updated_at = now();
        let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
        let history: Option<UsageHistory> = match arg("--history") {
            Some(f) => Some(serde_json::from_str(&std::fs::read_to_string(f)?)?),
            None => None,
        };
        let m = Model {
            usage,
            settings: TraySettings::load(),
            history_ok: history.is_some(),
            history,
            week_key: arg("--week"),
            ..Default::default()
        };
        let w = DashboardWindow::new()?;
        w.set_version(env!("SCREENGUARD_VERSION").into());
        w.set_show_settings(args.iter().any(|a| a == "--settings"));
        w.set_show_week(m.week_key.is_some());
        render(&w, &m, &arg("--name").unwrap_or_else(|| "Ola".into()));
        w.run()?;
        return Ok(());
    }

    // One dashboard per session: a click on the icon (`--toggle`) closes an open
    // one; any other start closes it and takes its place.
    let toggle = args.iter().any(|a| a == "--toggle");
    let session = rt.block_on(async {
        let conn = Connection::session().await?;
        use zbus::fdo::{RequestNameFlags, RequestNameReply};
        let mut asked = false;
        for _ in 0..40 {
            match conn.request_name_with_flags(BUS_NAME, RequestNameFlags::DoNotQueue.into()).await {
                Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
                    conn.object_server().at(BUS_PATH, Running).await?;
                    return Ok::<_, zbus::Error>(Some(conn));
                }
                Ok(_) | Err(zbus::Error::NameTaken) => {
                    if !asked {
                        RunningProxy::new(&conn).await?.toggle().await?;
                        asked = true;
                        if toggle {
                            return Ok(None);
                        }
                    }
                    // wait for the old window to quit and free the name
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    })?;
    let Some(session) = session else { return Ok(()) };

    let uid = uid();
    let name = Rc::new(display_name(uid));
    let model = Arc::new(Mutex::new(Model { settings: TraySettings::load(), ..Default::default() }));
    let w = DashboardWindow::new()?;
    w.set_version(env!("SCREENGUARD_VERSION").into());
    render(&w, &model.lock().unwrap(), &name);

    // settings callbacks: change, save, re-render
    let changed = {
        let (model, weak, name) = (model.clone(), w.as_weak(), name.clone());
        Rc::new(move |f: &dyn Fn(&mut Model)| {
            let mut m = model.lock().unwrap();
            f(&mut m);
            if let Err(e) = m.settings.save() {
                eprintln!("Saving the settings failed: {e}");
            }
            if let Some(w) = weak.upgrade() {
                render(&w, &m, &name);
            }
        })
    };
    let c = changed.clone();
    w.on_set_chosen_mode(move |on| c(&|m| { let u = m.usage.clone(); view::set_mode(&mut m.settings, &u, on) }));
    let c = changed.clone();
    w.on_toggle_choice(move |key, on| c(&|m| { let u = m.usage.clone(); view::toggle(&mut m.settings, &u, &key, on) }));
    let c = changed.clone();
    w.on_set_show_label(move |on| c(&|m| m.settings.show_label = on));
    let c = changed.clone();
    w.on_set_open_at_login(move |on| c(&|m| m.settings.open_at_login = on));
    let c = changed.clone();
    w.on_set_theme(move |i| {
        c(&|m| {
            m.settings.theme = match i {
                1 => ThemeSetting::Light,
                2 => ThemeSetting::Dark,
                _ => ThemeSetting::System,
            }
        })
    });

    // week view: open on a card's click, fetch its history right away
    let wake = Arc::new(tokio::sync::Notify::new());
    {
        let (model, weak, name, wake) = (model.clone(), w.as_weak(), name.clone(), wake.clone());
        w.on_open_week(move |key| {
            let mut m = model.lock().unwrap();
            m.week_key = Some(key.to_string());
            if let Some(w) = weak.upgrade() {
                w.set_show_week(true);
                render(&w, &m, &name);
            }
            wake.notify_one();
        });
    }
    {
        let model = model.clone();
        w.on_close_week(move || model.lock().unwrap().week_key = None);
    }

    // agent polling: every 3 s while the window is open
    {
        let (model, weak, name) = (model.clone(), w.as_weak(), (*name).clone());
        rt.spawn(async move {
            let system = Connection::system().await.ok();
            let agent = match &system {
                Some(c) => AgentProxy::new(c).await.ok(),
                None => None,
            };
            let mut tick = tokio::time::interval(Duration::from_secs(3));
            loop {
                tokio::select! {
                    _ = tick.tick() => {}
                    _ = wake.notified() => {}
                }
                let usage = match &agent {
                    Some(a) => fetch(a, uid).await,
                    None => None,
                };
                // the history while a week is shown, and until the agent first answers
                // (an older agent never does; one restarting answers later)
                let want = {
                    let m = model.lock().unwrap();
                    !m.history_ok || m.week_key.is_some()
                };
                let history = match (&agent, want) {
                    (Some(a), true) => Some(a.history().await.ok().and_then(|j| serde_json::from_str::<UsageHistory>(&j).ok())),
                    _ => None,
                };
                let dark = system_prefers_dark(&session).await;
                {
                    let mut m = model.lock().unwrap();
                    // no answer = agent gone: keep the last data, it turns "offline" once stale
                    if let Some(u) = usage {
                        m.usage = u;
                    }
                    if let Some(h) = history {
                        m.history_ok = h.is_some();
                        if h.is_some() {
                            m.history = h;
                        }
                    }
                    m.system_dark = dark;
                }
                let (model, name) = (model.clone(), name.clone());
                let _ = weak.upgrade_in_event_loop(move |w| render(&w, &model.lock().unwrap(), &name));
            }
        });
    }

    w.run()?;
    rt.shutdown_timeout(Duration::from_millis(200));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_paths() {
        assert_eq!(ring_path(0.0), "");
        assert!(ring_path(1.0).starts_with("M62 8a54"));
        // a quarter ends at 3 o'clock with the small arc
        assert_eq!(ring_path(0.25), "M62 8A54 54 0 0 1 116.00 62.00");
        // three quarters ends at 9 o'clock with the large arc
        assert_eq!(ring_path(0.75), "M62 8A54 54 0 1 1 8.00 62.00");
    }

    #[test]
    fn portal_color_scheme() {
        use zbus::zvariant::Value;
        assert!(color_scheme_is_dark(&Value::U32(1)));
        assert!(!color_scheme_is_dark(&Value::U32(2)));
        assert!(color_scheme_is_dark(&Value::Value(Box::new(Value::U32(1)))));
    }
}

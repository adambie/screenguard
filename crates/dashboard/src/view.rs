//! What the window shows, worked out from the agent's data and the child's
//! settings. Plain Rust, no UI types, so it's unit tested.

use common::child_usage::{ChildUsage, GroupUsageView};
use common::usage_history::UsageHistory;
use common::tray_settings::{is_block_list, unused_app, visible_counters, Counter, CounterMode, Theme, TraySettings};

use crate::i18n::{fill, tr, K};

/// Colour role, mapped to the web UI's palette in the .slint file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Accent = 0,
    Ok = 1,
    Warn = 2,
    Danger = 3,
    Muted = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    Games = 0,
    Web = 1,
    Group = 2,
    App = 3,
    Clock = 4,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hero {
    pub ring_text: String,
    pub ring_sub: String,
    pub headline: String,
    pub used: String,
    pub window: String,
    /// 0–1, the coloured part of the ring.
    pub fraction: f32,
    pub tone: Tone,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// What a click opens: `total`, `group:<id>` or `app:<id>` (as `Choice::key`).
    pub key: String,
    pub glyph: Glyph,
    pub title: String,
    pub value: String,
    pub tone: Tone,
    /// Used share of the limit, `None` = no bar.
    pub progress: Option<f32>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Dashboard {
    pub offline: bool,
    pub hero: Option<Hero>,
    pub rows: Vec<Row>,
    pub nothing_chosen: bool,
    pub updated: String,
}

/// Agents report every ~10 s; older than this means the agent lost the server
/// (the tray uses the same limit).
pub const STALE_AFTER: u64 = 120;

/// "1h 25m", "25m", "<1m" — the tray's format.
pub fn fmt_dur(secs: i64) -> String {
    let secs = secs.max(0);
    if secs == 0 {
        return "0m".into();
    }
    if secs < 60 {
        return "<1m".into();
    }
    let (h, m) = (secs / 3600, secs % 3600 / 60);
    if h > 0 { format!("{h}h {m:02}m") } else { format!("{m}m") }
}

/// "1:25" inside the ring.
fn fmt_clock(secs: i64) -> String {
    let secs = secs.max(0);
    format!("{}:{:02}", secs / 3600, secs % 3600 / 60)
}

fn tone_for_left(left: i64) -> Tone {
    if left <= 0 {
        Tone::Danger
    } else if left <= 15 * 60 {
        Tone::Warn
    } else {
        Tone::Ok
    }
}

fn hero(u: &ChildUsage) -> Hero {
    let lang = u.language.as_str();
    let t = &u.total;
    let used = fmt_dur(t.used_seconds as i64);
    let window = t.window_ends_at.as_deref().map(|w| fill(lang, K::AllowedUntil, &[("t", w)])).unwrap_or_default();
    if u.enforce == "lock" {
        return Hero {
            ring_text: fmt_clock(0),
            ring_sub: tr(lang, K::LeftShort).into(),
            headline: if t.limited && t.remaining_seconds <= 0 { tr(lang, K::TimesUp) } else { tr(lang, K::Locked) }.into(),
            used: fill(lang, K::UsedToday, &[("u", &used)]),
            window: String::new(),
            fraction: 0.0,
            tone: Tone::Danger,
        };
    }
    if !t.limited {
        return Hero {
            ring_text: fmt_clock(t.used_seconds as i64),
            ring_sub: tr(lang, K::UsedShort).into(),
            headline: tr(lang, K::NoLimitToday).into(),
            used: fill(lang, K::UsedToday, &[("u", &used)]),
            window,
            fraction: 1.0,
            tone: Tone::Ok,
        };
    }
    let left = t.remaining_seconds.max(0);
    let fraction = match t.limit_seconds {
        Some(l) if l > 0 => (left as f32 / l as f32).clamp(0.0, 1.0),
        _ => 1.0,
    };
    let tone = match left {
        0 => Tone::Danger,
        l if l <= 5 * 60 => Tone::Danger,
        l if l <= 15 * 60 => Tone::Warn,
        _ => Tone::Accent,
    };
    Hero {
        ring_text: fmt_clock(left),
        ring_sub: tr(lang, K::LeftShort).into(),
        headline: if left == 0 { tr(lang, K::TimesUp).into() } else { fill(lang, K::Left, &[("t", &fmt_dur(left))]) },
        used: match t.limit_seconds {
            Some(l) => fill(lang, K::UsedOf, &[("u", &used), ("l", &fmt_dur(l as i64))]),
            // agents before #48 report neither limit nor used time: say nothing
            None if t.used_seconds == 0 => String::new(),
            None => fill(lang, K::UsedToday, &[("u", &used)]),
        },
        window,
        fraction,
        tone,
    }
}

fn glyph_for(builtin: Option<&str>) -> Glyph {
    match builtin {
        Some("games") => Glyph::Games,
        Some("browsers") => Glyph::Web,
        _ => Glyph::Group,
    }
}

fn group_row(lang: &str, g: &GroupUsageView) -> Row {
    let used = fmt_dur(g.used_seconds as i64);
    let glyph = glyph_for(g.builtin.as_deref());
    match g.limit_seconds {
        Some(0) => Row { key: format!("group:{}", g.id), glyph, title: g.name.clone(), value: tr(lang, K::BlockedToday).into(), tone: Tone::Danger, progress: None, detail: String::new() },
        Some(l) => {
            let left = l as i64 - g.used_seconds as i64;
            Row {
                key: format!("group:{}", g.id),
                glyph,
                title: g.name.clone(),
                value: if left <= 0 { tr(lang, K::NoTimeLeft).into() } else { fill(lang, K::Left, &[("t", &fmt_dur(left))]) },
                tone: tone_for_left(left),
                progress: Some((g.used_seconds as f32 / l as f32).clamp(0.0, 1.0)),
                detail: fill(lang, K::GroupUsedOf, &[("u", &used), ("l", &fmt_dur(l as i64))]),
            }
        }
        None => Row { key: format!("group:{}", g.id), glyph, title: g.name.clone(), value: fill(lang, K::AppToday, &[("u", &used)]), tone: Tone::Muted, progress: None, detail: tr(lang, K::NoLimit).into() },
    }
}

/// The main view. `now` in Unix seconds.
pub fn dashboard(u: &ChildUsage, settings: &TraySettings, now: u64) -> Dashboard {
    let lang = u.language.as_str();
    let age = now.saturating_sub(u.updated_at);
    let offline = u.updated_at == 0 || age > STALE_AFTER;
    let updated = if offline {
        String::new()
    } else if age < 60 {
        tr(lang, K::UpdatedNow).into()
    } else {
        fill(lang, K::UpdatedMin, &[("n", &(age / 60).to_string())])
    };
    if offline {
        return Dashboard { offline, hero: None, rows: Vec::new(), nothing_chosen: false, updated };
    }
    let mut hero_view = None;
    let mut rows = Vec::new();
    let counters = visible_counters(settings, u);
    for c in &counters {
        match c {
            Counter::Total => hero_view = Some(hero(u)),
            Counter::Group(g) => rows.push(group_row(lang, g)),
            Counter::App(a) => {
                let group = a.group_id.as_ref().and_then(|id| u.groups.iter().find(|g| &g.id == id));
                rows.push(Row {
                    key: format!("app:{}", a.id),
                    glyph: Glyph::App,
                    title: a.name.clone(),
                    value: fill(lang, K::AppToday, &[("u", &fmt_dur(a.used_seconds as i64))]),
                    tone: Tone::Muted,
                    progress: None,
                    detail: match group {
                        Some(g) => fill(lang, K::CountsTowards, &[("g", &g.name)]),
                        None => tr(lang, K::ThisComputer).into(),
                    },
                });
            }
        }
    }
    Dashboard { offline, hero: hero_view, rows, nothing_chosen: counters.is_empty(), updated }
}

/// One tick box in the settings.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    /// `total`, `group:<id>` or `app:<id>`.
    pub key: String,
    pub label: String,
    pub detail: String,
    pub checked: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SettingsView {
    pub chosen_mode: bool,
    pub total: Choice,
    pub groups: Vec<Choice>,
    pub apps: Vec<Choice>,
    pub show_label: bool,
    pub open_at_login: bool,
    /// 0 system, 1 light, 2 dark
    pub theme: i32,
}

pub fn settings_view(u: &ChildUsage, s: &TraySettings) -> SettingsView {
    let lang = u.language.as_str();
    // Automatic ticks (greyed out) what it shows, so the child sees what it picks
    let auto = s.counters == CounterMode::Automatic;
    SettingsView {
        chosen_mode: s.counters == CounterMode::Chosen,
        total: Choice { key: "total".into(), label: tr(lang, K::TotalItem).into(), detail: String::new(), checked: auto || s.show_total },
        groups: u
            .groups
            .iter()
            .map(|g| Choice {
                key: format!("group:{}", g.id),
                label: g.name.clone(),
                detail: match g.limit_seconds {
                    Some(0) => tr(lang, K::BlockedToday).into(),
                    Some(l) => fill(lang, K::PerDay, &[("l", &fmt_dur(l as i64))]),
                    None => tr(lang, K::NoLimit).into(),
                },
                checked: if auto { g.limit_seconds.is_some() && !is_block_list(g) } else { s.groups.contains(&g.id) },
            })
            .collect(),
        // today's apps, then chosen ones not used yet today (so they can be unticked)
        apps: u
            .apps
            .iter()
            .cloned()
            .chain(s.apps.iter().filter(|id| !u.apps.iter().any(|a| &a.id == *id)).map(|id| unused_app(s, id)))
            .map(|a| Choice {
                key: format!("app:{}", a.id),
                label: a.name.clone(),
                detail: fmt_dur(a.used_seconds as i64),
                checked: !auto && s.apps.contains(&a.id),
            })
            .collect(),
        show_label: s.show_label,
        open_at_login: s.open_at_login,
        theme: match s.theme {
            Theme::System => 0,
            Theme::Light => 1,
            Theme::Dark => 2,
        },
    }
}

/// Applies one tick box (`Choice::key`) to the settings. Choosing anything
/// switches to `Chosen`, seeded with what Automatic showed, so ticking one box
/// doesn't make the rest vanish.
pub fn toggle(s: &mut TraySettings, u: &ChildUsage, key: &str, on: bool) {
    if s.counters == CounterMode::Automatic {
        s.counters = CounterMode::Chosen;
        s.show_total = true;
        s.groups = automatic_groups(u);
    }
    let set = |list: &mut Vec<String>, id: &str| {
        list.retain(|x| x != id);
        if on {
            list.push(id.to_string());
        }
    };
    if key == "total" {
        s.show_total = on;
    } else if let Some(id) = key.strip_prefix("group:") {
        set(&mut s.groups, id);
    } else if let Some(id) = key.strip_prefix("app:") {
        set(&mut s.apps, id);
        if on {
            if let Some(a) = u.apps.iter().find(|a| a.id == id) {
                s.app_names.insert(id.to_string(), a.name.clone());
            }
        } else {
            s.app_names.remove(id);
        }
    }
}

/// The groups Automatic shows.
fn automatic_groups(u: &ChildUsage) -> Vec<String> {
    u.groups.iter().filter(|g| g.limit_seconds.is_some() && !is_block_list(g)).map(|g| g.id.clone()).collect()
}

/// Switching to Chosen starts from what Automatic showed.
pub fn set_mode(s: &mut TraySettings, u: &ChildUsage, chosen: bool) {
    if chosen && s.counters == CounterMode::Automatic {
        s.counters = CounterMode::Chosen;
        if s.groups.is_empty() && s.apps.is_empty() {
            s.show_total = true;
            s.groups = automatic_groups(u);
        }
    } else if !chosen {
        s.counters = CounterMode::Automatic;
    }
}

/// One day's bar in the week graph.
#[derive(Debug, Clone, PartialEq)]
pub struct Bar {
    pub label: String,
    pub value: String,
    /// Share of the graph's height, 0–1.
    pub height: f32,
    /// The limit line's share of the height, `None` = no line.
    pub limit: Option<f32>,
    pub today: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TopApp {
    pub name: String,
    pub value: String,
    /// Bar length against the most used app, 0–1.
    pub share: f32,
}

/// The "last 7 days" view of one counter.
#[derive(Debug, Clone, PartialEq)]
pub struct Week {
    pub glyph: Glyph,
    pub title: String,
    pub total: String,
    pub average: String,
    pub bars: Vec<Bar>,
    /// Legend for the dashed line; empty = no limit drawn.
    pub limit_legend: String,
    /// "In group: Games" under an app's graph.
    pub group_line: String,
    pub top: Vec<TopApp>,
    /// "* Only time on this computer is counted. …", when the child used another computer today.
    pub footnote: String,
}

/// Rounds the graph's top up to a whole step, so bars and lines keep room.
fn graph_top(max: u64) -> u64 {
    let step = if max <= 3600 { 900 } else if max <= 3 * 3600 { 1800 } else { 3600 };
    max.max(1).div_ceil(step) * step
}

/// "Mon" in the child's language, from YYYY-MM-DD.
fn weekday_label(date: &str, lang: &str) -> String {
    match chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d") {
        Ok(d) => capitalize(&d.format_localized("%a", crate::i18n::chrono_locale(lang)).to_string().replace('.', "")),
        Err(_) => String::new(),
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// The week view for `key` (`total`, `group:<id>`, `app:<id>`); `None` when
/// the counter isn't known any more.
pub fn week(h: &UsageHistory, u: &ChildUsage, s: &TraySettings, key: &str) -> Option<Week> {
    let lang = u.language.as_str();
    // (glyph, title, per-day seconds, per-day limit, today on all computers)
    let (glyph, title, values, limits, all_today): (Glyph, String, Vec<u64>, Vec<Option<u64>>, Option<u64>) = if key == "total" {
        (
            Glyph::Clock,
            tr(lang, K::WeekScreenTime).into(),
            h.days.iter().map(|d| d.total_seconds).collect(),
            h.days.iter().map(|d| d.limit_seconds.filter(|&l| l > 0)).collect(),
            Some(u.total.used_seconds),
        )
    } else if let Some(id) = key.strip_prefix("group:") {
        let live = u.groups.iter().find(|g| g.id == id);
        let known = h.groups.iter().find(|g| g.id == id);
        let (name, builtin) = match (known, live) {
            (Some(g), _) => (g.name.clone(), g.builtin.clone()),
            (None, Some(g)) => (g.name.clone(), g.builtin.clone()),
            (None, None) => return None,
        };
        (
            glyph_for(builtin.as_deref()),
            name,
            h.days.iter().map(|d| d.groups.get(id).copied().unwrap_or(0)).collect(),
            h.days.iter().map(|d| d.group_limits.get(id).copied()).collect(),
            live.map(|g| g.used_seconds),
        )
    } else {
        let id = key.strip_prefix("app:")?;
        let name = h
            .apps
            .iter()
            .find(|a| a.id == id)
            .map(|a| a.name.clone())
            .or_else(|| u.apps.iter().find(|a| a.id == id).map(|a| a.name.clone()))
            .or_else(|| s.app_names.get(id).cloned())?;
        (Glyph::App, name, h.days.iter().map(|d| d.apps.get(id).copied().unwrap_or(0)).collect(), vec![None; h.days.len()], None)
    };

    let top = graph_top(values.iter().copied().chain(limits.iter().flatten().copied()).max().unwrap_or(0).max(900));
    let last = values.len().saturating_sub(1);
    // the server's figure for today (all computers) visibly above this computer's;
    // apps have no such figure, so they go by the child's day as a whole
    let elsewhere = match all_today {
        Some(all) => common::usage_history::used_elsewhere(all, values.last().copied().unwrap_or(0), 0),
        None => h.other_computers,
    };
    let star = if elsewhere { "*" } else { "" };
    let bars = h
        .days
        .iter()
        .zip(values.iter().zip(&limits))
        .enumerate()
        .map(|(i, (d, (&v, l)))| Bar {
            label: if i == last { tr(lang, K::TodayShort).into() } else { weekday_label(&d.date, lang) },
            value: if i == last { format!("{}{star}", fmt_dur(v as i64)) } else { fmt_dur(v as i64) },
            height: (v as f32 / top as f32).clamp(0.0, 1.0),
            limit: l.map(|l| (l as f32 / top as f32).clamp(0.0, 1.0)),
            today: i == last,
        })
        .collect();
    let sum: u64 = values.iter().sum();
    let days = values.len().max(1) as u64;
    let limit_legend = if limits.iter().all(Option::is_none) {
        String::new()
    } else if key == "total" {
        tr(lang, K::DailyLimitLine).into()
    } else {
        tr(lang, K::GroupLimitLine).into()
    };
    let group_line = match key.strip_prefix("app:") {
        Some(id) => h
            .apps
            .iter()
            .find(|a| a.id == id)
            .and_then(|a| a.group_id.as_ref())
            .and_then(|g| h.groups.iter().find(|x| &x.id == g))
            .map(|g| fill(lang, K::InGroup, &[("g", &g.name)]))
            .unwrap_or_default(),
        None => String::new(),
    };
    let top_apps = match key.strip_prefix("group:") {
        Some(id) => {
            let mut apps: Vec<(String, u64)> = h
                .apps
                .iter()
                .filter(|a| a.group_id.as_deref() == Some(id))
                .map(|a| (a.name.clone(), h.days.iter().map(|d| d.apps.get(&a.id).copied().unwrap_or(0)).sum()))
                .filter(|(_, secs)| *secs > 0)
                .collect();
            apps.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            apps.truncate(3);
            let most = apps.first().map_or(1, |a| a.1.max(1));
            apps.into_iter()
                .map(|(name, secs)| TopApp { name, value: fmt_dur(secs as i64), share: secs as f32 / most as f32 })
                .collect()
        }
        None => Vec::new(),
    };
    let footnote = if !elsewhere {
        String::new()
    } else {
        match all_today {
            Some(t) => format!("{}\n{}", tr(lang, K::OnlyHere), fill(lang, K::AllToday, &[("t", &fmt_dur(t as i64))])),
            None => tr(lang, K::OnlyHere).into(),
        }
    };
    Some(Week {
        glyph,
        title,
        total: fmt_dur(sum as i64),
        average: fmt_dur((sum / days) as i64),
        bars,
        limit_legend,
        group_line,
        top: top_apps,
        footnote,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::child_usage::{AppUsageView, TotalUsage};

    const NOW: u64 = 1_000_000;

    fn g(id: &str, builtin: Option<&str>, limit: Option<u64>, used: u64) -> GroupUsageView {
        GroupUsageView { id: id.into(), name: id.into(), builtin: builtin.map(str::to_string), limit_seconds: limit, used_seconds: used }
    }

    fn usage() -> ChildUsage {
        ChildUsage {
            enforce: "allow".into(),
            updated_at: NOW - 30,
            language: "en".into(),
            total: TotalUsage { used_seconds: 95 * 60, limit_seconds: Some(3 * 3600), remaining_seconds: 85 * 60, limited: true, window_ends_at: Some("20:00".into()) },
            groups: vec![g("games", Some("games"), Some(3600), 45 * 60), g("browsers", Some("browsers"), Some(5400), 20 * 60), g("school", None, None, 600), g("chat", None, Some(0), 0)],
            apps: vec![AppUsageView { id: "desktop:mc".into(), name: "Minecraft".into(), used_seconds: 1800, group_id: Some("games".into()) }],
        }
    }

    #[test]
    fn durations() {
        assert_eq!(fmt_dur(0), "0m");
        assert_eq!(fmt_dur(30), "<1m");
        assert_eq!(fmt_dur(25 * 60), "25m");
        assert_eq!(fmt_dur(85 * 60), "1h 25m");
        assert_eq!(fmt_clock(85 * 60), "1:25");
    }

    #[test]
    fn automatic_view_matches_the_mockup() {
        let d = dashboard(&usage(), &TraySettings::default(), NOW);
        assert!(!d.offline);
        let h = d.hero.unwrap();
        assert_eq!((h.ring_text.as_str(), h.headline.as_str()), ("1:25", "1h 25m left"));
        assert_eq!(h.used, "Used 1h 35m of 3h 00m");
        assert_eq!(h.window, "Allowed until 20:00");
        assert_eq!(h.tone, Tone::Accent);
        assert!((h.fraction - 85.0 / 180.0).abs() < 1e-6);
        // limited groups only, blocked included
        let titles: Vec<&str> = d.rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, ["games", "browsers", "chat"]);
        assert_eq!((d.rows[0].value.as_str(), d.rows[0].tone, d.rows[0].glyph), ("15m left", Tone::Warn, Glyph::Games));
        assert_eq!(d.rows[1].tone, Tone::Ok);
        assert_eq!(d.rows[0].detail, "45m of 1h 00m used");
        assert_eq!(d.rows[0].progress, Some(0.75));
        assert_eq!((d.rows[2].value.as_str(), d.rows[2].tone), ("Blocked today", Tone::Danger));
        assert_eq!(d.updated, "Updated just now");
    }

    #[test]
    fn stale_data_shows_offline() {
        let mut u = usage();
        u.updated_at = NOW - STALE_AFTER - 1;
        let d = dashboard(&u, &TraySettings::default(), NOW);
        assert!(d.offline && d.hero.is_none() && d.rows.is_empty());
    }

    #[test]
    fn hero_states() {
        let mut u = usage();
        u.enforce = "lock".into();
        u.total.remaining_seconds = 0;
        let h = hero(&u);
        assert_eq!((h.headline.as_str(), h.tone), ("Time's up for today", Tone::Danger));

        let mut u = usage();
        u.total.limited = false;
        u.total.limit_seconds = None;
        let h = hero(&u);
        assert_eq!((h.headline.as_str(), h.ring_sub.as_str(), h.tone), ("No time limit today", "used", Tone::Ok));

        // an old agent's fallback: remaining only
        let mut u = usage();
        u.total = TotalUsage { remaining_seconds: 3840, limited: true, ..Default::default() };
        let h = hero(&u);
        assert_eq!((h.headline.as_str(), h.used.as_str(), h.fraction), ("1h 04m left", "", 1.0));

        let mut u = usage();
        u.total.remaining_seconds = 4 * 60;
        assert_eq!(hero(&u).tone, Tone::Danger);
        u.total.remaining_seconds = 10 * 60;
        assert_eq!(hero(&u).tone, Tone::Warn);
    }

    #[test]
    fn chosen_apps_and_unlimited_groups() {
        let s = TraySettings { counters: CounterMode::Chosen, show_total: false, groups: vec!["school".into()], apps: vec!["desktop:mc".into()], ..Default::default() };
        let d = dashboard(&usage(), &s, NOW);
        assert!(d.hero.is_none());
        assert_eq!((d.rows[0].value.as_str(), d.rows[0].detail.as_str()), ("10m today", "No limit today"));
        assert_eq!(d.rows[1].detail, "On this computer · counts towards games");
        let none = TraySettings { counters: CounterMode::Chosen, show_total: false, ..Default::default() };
        assert!(dashboard(&usage(), &none, NOW).nothing_chosen);
    }

    #[test]
    fn first_tick_keeps_what_automatic_showed() {
        let u = usage();
        let mut s = TraySettings::default();
        toggle(&mut s, &u, "app:desktop:mc", true);
        assert_eq!(s.counters, CounterMode::Chosen);
        assert!(s.show_total);
        assert_eq!(s.groups, ["games", "browsers", "chat"]);
        assert_eq!(s.apps, ["desktop:mc"]);
        toggle(&mut s, &u, "group:browsers", false);
        toggle(&mut s, &u, "total", false);
        assert_eq!(s.groups, ["games", "chat"]);
        assert!(!s.show_total);
        let v = settings_view(&u, &s);
        assert!(v.chosen_mode && v.apps[0].checked && !v.groups[1].checked);
        assert_eq!(v.groups[0].detail, "1h 00m today");
        assert_eq!(v.groups[3].detail, "Blocked today");
    }

    #[test]
    fn automatic_ticks_what_it_shows() {
        let v = settings_view(&usage(), &TraySettings::default());
        assert!(!v.chosen_mode && v.total.checked);
        assert_eq!(v.groups.iter().map(|c| c.checked).collect::<Vec<_>>(), [true, true, false, true]);
        assert!(!v.apps[0].checked);
    }

    #[test]
    fn ticked_app_stays_listed_the_next_day() {
        let mut s = TraySettings::default();
        toggle(&mut s, &usage(), "app:desktop:mc", true);
        assert_eq!(s.app_names.get("desktop:mc").map(String::as_str), Some("Minecraft"));
        let mut tomorrow = usage();
        tomorrow.apps.clear();
        let d = dashboard(&tomorrow, &s, NOW);
        let row = d.rows.iter().find(|r| r.title == "Minecraft").expect("still shown");
        assert_eq!(row.value, "0m today");
        let v = settings_view(&tomorrow, &s);
        assert!(v.apps.iter().any(|c| c.label == "Minecraft" && c.checked), "still untickable");
        toggle(&mut s, &tomorrow, "app:desktop:mc", false);
        assert!(s.apps.is_empty() && s.app_names.is_empty());
    }

    #[test]
    fn mode_switch_seeds_once() {
        let u = usage();
        let mut s = TraySettings::default();
        set_mode(&mut s, &u, true);
        assert_eq!(s.groups.len(), 3);
        s.groups = vec!["school".into()];
        set_mode(&mut s, &u, false);
        set_mode(&mut s, &u, true);
        assert_eq!(s.groups, ["school"], "earlier choice is kept");
    }
    fn history(other: bool) -> UsageHistory {
        use common::usage_history::{HistoryApp, HistoryDay, HistoryGroup};
        // 2026-12-17 is a Thursday; today is Wednesday 2026-12-23
        let days = (17..=23)
            .map(|d| HistoryDay {
                date: format!("2026-12-{d}"),
                total_seconds: if d == 21 { 0 } else { 3600 + (d as u64 - 17) * 600 },
                limit_seconds: Some(2 * 3600),
                groups: [("games".to_string(), 1800)].into(),
                group_limits: [("games".to_string(), 3600)].into(),
                apps: [("desktop:mc".to_string(), 1200), ("desktop:kart".to_string(), 600)].into(),
            })
            .collect();
        UsageHistory {
            days,
            groups: vec![HistoryGroup { id: "games".into(), name: "Games".into(), builtin: Some("games".into()) }],
            apps: vec![
                HistoryApp { id: "desktop:mc".into(), name: "Minecraft".into(), group_id: Some("games".into()) },
                HistoryApp { id: "desktop:kart".into(), name: "Kart".into(), group_id: Some("games".into()) },
            ],
            other_computers: other,
        }
    }

    #[test]
    fn week_of_total_screen_time() {
        let w = week(&history(false), &usage(), &TraySettings::default(), "total").unwrap();
        assert_eq!(w.glyph, Glyph::Clock);
        let labels: Vec<&str> = w.bars.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(labels, ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Today"]);
        assert_eq!(w.bars[4].value, "0m");
        assert_eq!(w.bars[4].height, 0.0);
        // tallest day 2h, limit 2h: the graph tops at 2h, so both reach the top
        assert_eq!(w.bars[6].value, "2h 00m");
        assert_eq!(w.bars[6].height, 1.0);
        assert_eq!(w.bars[6].limit, Some(1.0));
        assert!(w.bars[6].today && !w.bars[5].today);
        assert_eq!(w.limit_legend, "Daily limit (as set now)");
        assert!(w.footnote.is_empty() && w.top.is_empty());
    }

    #[test]
    fn week_of_a_group_lists_its_most_used_apps() {
        let w = week(&history(false), &usage(), &TraySettings::default(), "group:games").unwrap();
        assert_eq!((w.title.as_str(), w.glyph), ("Games", Glyph::Games));
        assert_eq!(w.total, "3h 30m");
        assert_eq!(w.average, "30m");
        let top: Vec<(&str, &str)> = w.top.iter().map(|a| (a.name.as_str(), a.value.as_str())).collect();
        assert_eq!(top, [("Minecraft", "2h 20m"), ("Kart", "1h 10m")]);
        assert_eq!(w.top[1].share, 0.5);
        assert_eq!(w.limit_legend, "Group limit (as set now)");
    }

    #[test]
    fn week_of_an_app_has_no_limit_and_names_its_group() {
        let w = week(&history(false), &usage(), &TraySettings::default(), "app:desktop:mc").unwrap();
        assert!(w.limit_legend.is_empty());
        assert!(w.bars.iter().all(|b| b.limit.is_none()));
        assert_eq!(w.group_line, "In group: Games");
        assert!(week(&history(false), &usage(), &TraySettings::default(), "app:desktop:gone").is_none());
    }

    #[test]
    fn other_computers_star_today_and_explain() {
        let mut u = usage();
        u.language = "pl".into();
        u.total.used_seconds = 3 * 3600;
        let w = week(&history(true), &u, &TraySettings::default(), "total").unwrap();
        assert_eq!(w.bars[6].value, "2h 00m*");
        assert_eq!(w.bars[5].value, "1h 50m", "only today carries the star");
        assert_eq!(w.footnote, "* Liczony jest tylko czas na tym komputerze.\nDziś na wszystkich komputerach: 3h 00m");
        // games: 45m on all computers against 30m here
        let g = week(&history(true), &u, &TraySettings::default(), "group:games").unwrap();
        assert_eq!(g.bars[6].value, "30m*");
        // a group whose numbers match gets no star, even on a day with other computers
        u.groups[0].used_seconds = 1800;
        let g = week(&history(true), &u, &TraySettings::default(), "group:games").unwrap();
        assert_eq!((g.bars[6].value.as_str(), g.footnote.as_str()), ("30m", ""));
        let a = week(&history(true), &u, &TraySettings::default(), "app:desktop:mc").unwrap();
        assert_eq!(a.footnote, "* Liczony jest tylko czas na tym komputerze.");
    }

    #[test]
    fn graph_top_rounds_up() {
        assert_eq!(graph_top(0), 900);
        assert_eq!(graph_top(3000), 3600);
        assert_eq!(graph_top(3700), 5400);
        assert_eq!(graph_top(4 * 3600 + 1), 5 * 3600);
    }

    #[test]
    fn rows_carry_the_key_a_click_opens() {
        let d = dashboard(&usage(), &TraySettings::default(), NOW);
        assert!(d.rows.iter().all(|r| r.key.starts_with("group:")));
    }
}


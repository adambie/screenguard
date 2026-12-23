//! What the window shows, worked out from the agent's data and the child's
//! settings. Plain Rust, no UI types, so it's unit tested.

use common::child_usage::{ChildUsage, GroupUsageView};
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
        Some(0) => Row { glyph, title: g.name.clone(), value: tr(lang, K::BlockedToday).into(), tone: Tone::Danger, progress: None, detail: String::new() },
        Some(l) => {
            let left = l as i64 - g.used_seconds as i64;
            Row {
                glyph,
                title: g.name.clone(),
                value: if left <= 0 { tr(lang, K::NoTimeLeft).into() } else { fill(lang, K::Left, &[("t", &fmt_dur(left))]) },
                tone: tone_for_left(left),
                progress: Some((g.used_seconds as f32 / l as f32).clamp(0.0, 1.0)),
                detail: fill(lang, K::GroupUsedOf, &[("u", &used), ("l", &fmt_dur(l as i64))]),
            }
        }
        None => Row { glyph, title: g.name.clone(), value: fill(lang, K::AppToday, &[("u", &used)]), tone: Tone::Muted, progress: None, detail: tr(lang, K::NoLimit).into() },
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
}

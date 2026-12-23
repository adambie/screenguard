//! The child's own settings for the tray and dashboard (#48), in
//! `~/.config/screenguard/tray.toml`. Written by the dashboard, read by both
//! (the tray re-reads it on every poll). They only change what the child sees,
//! never a limit, so they live with the child and not on the server.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::child_usage::{AppUsageView, ChildUsage, GroupUsageView};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TraySettings {
    /// Which counters the dashboard shows.
    pub counters: CounterMode,
    /// With `Chosen`: show the day's total.
    pub show_total: bool,
    /// With `Chosen`: group ids, in the order shown.
    pub groups: Vec<String>,
    /// With `Chosen`: app ids, in the order shown.
    pub apps: Vec<String>,
    /// Names of the chosen apps, so one not used yet today still shows.
    pub app_names: std::collections::BTreeMap<String, String>,
    /// Countdown text next to the tray icon, where the panel can show text.
    pub show_label: bool,
    /// The tray opens the dashboard when the session starts.
    pub open_at_login: bool,
    pub theme: Theme,
}

impl Default for TraySettings {
    fn default() -> Self {
        Self {
            counters: CounterMode::Automatic,
            show_total: true,
            groups: Vec::new(),
            apps: Vec::new(),
            app_names: Default::default(),
            show_label: true,
            open_at_login: false,
            theme: Theme::System,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CounterMode {
    /// The total plus every group with a limit today.
    Automatic,
    Chosen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    System,
    Light,
    Dark,
}

/// `$XDG_CONFIG_HOME/screenguard/tray.toml`, else `~/.config/screenguard/tray.toml`.
pub fn settings_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("screenguard").join("tray.toml"))
}

impl TraySettings {
    /// Defaults when the file is missing or unreadable: a broken file must not
    /// take the tray down.
    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path).ok().and_then(|s| toml::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn load() -> Self {
        settings_path().map(|p| Self::load_from(&p)).unwrap_or_default()
    }

    /// Writes via a temporary file so the tray never reads half a file.
    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = toml::to_string(self).map_err(std::io::Error::other)?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)
    }

    pub fn save(&self) -> std::io::Result<()> {
        match settings_path() {
            Some(p) => self.save_to(&p),
            None => Err(std::io::Error::other("no home directory")),
        }
    }
}

/// A chosen app with no time today: 0 minutes, under the name saved when it was ticked.
pub fn unused_app(settings: &TraySettings, id: &str) -> AppUsageView {
    let name = settings.app_names.get(id).cloned().unwrap_or_else(|| id.split_once(':').map_or(id, |(_, n)| n).to_string());
    AppUsageView { id: id.to_string(), name, used_seconds: 0, group_id: None }
}

/// The predefined `blocked` group is a block list (0 minutes every day), not a
/// daily limit: Automatic leaves it out, the child can still choose it.
pub fn is_block_list(g: &GroupUsageView) -> bool {
    g.builtin.as_deref() == Some("blocked")
}

/// One counter on the dashboard.
#[derive(Debug, Clone, PartialEq)]
pub enum Counter {
    Total,
    Group(GroupUsageView),
    App(AppUsageView),
}

/// The counters to show, in order. Automatic: the total, then every group with a
/// limit today (blocked ones too, so the child sees why a game won't open).
/// Chosen: what was ticked; a group that no longer exists is left out, an app
/// not used yet today shows with 0 minutes.
pub fn visible_counters(settings: &TraySettings, usage: &ChildUsage) -> Vec<Counter> {
    let mut out = Vec::new();
    match settings.counters {
        CounterMode::Automatic => {
            out.push(Counter::Total);
            out.extend(usage.groups.iter().filter(|g| g.limit_seconds.is_some() && !is_block_list(g)).cloned().map(Counter::Group));
        }
        CounterMode::Chosen => {
            if settings.show_total {
                out.push(Counter::Total);
            }
            for id in &settings.groups {
                if let Some(g) = usage.groups.iter().find(|g| &g.id == id) {
                    out.push(Counter::Group(g.clone()));
                }
            }
            for id in &settings.apps {
                out.push(Counter::App(match usage.apps.iter().find(|a| &a.id == id) {
                    Some(a) => a.clone(),
                    None => unused_app(settings, id),
                }));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(id: &str, limit: Option<u64>) -> GroupUsageView {
        GroupUsageView { id: id.into(), name: id.into(), builtin: None, limit_seconds: limit, used_seconds: 0 }
    }

    fn usage() -> ChildUsage {
        let mut blocked = group("blocked", Some(0));
        blocked.builtin = Some("blocked".into());
        ChildUsage {
            groups: vec![group("games", Some(3600)), group("school", None), group("social", Some(0)), blocked],
            apps: vec![AppUsageView { id: "desktop:mc".into(), name: "Minecraft".into(), used_seconds: 60, group_id: Some("games".into()) }],
            ..Default::default()
        }
    }

    #[test]
    fn automatic_shows_total_and_limited_groups_but_not_the_block_list() {
        let c = visible_counters(&TraySettings::default(), &usage());
        assert_eq!(c.len(), 3);
        assert_eq!(c[0], Counter::Total);
        assert!(matches!(&c[1], Counter::Group(g) if g.id == "games"));
        assert!(matches!(&c[2], Counter::Group(g) if g.id == "social"));
    }

    #[test]
    fn chosen_keeps_order_and_skips_what_is_gone() {
        let s = TraySettings {
            counters: CounterMode::Chosen,
            show_total: false,
            groups: vec!["school".into(), "deleted".into(), "games".into()],
            apps: vec!["desktop:mc".into(), "desktop:unused".into()],
            ..Default::default()
        };
        let c = visible_counters(&s, &usage());
        let ids: Vec<String> = c
            .iter()
            .map(|c| match c {
                Counter::Total => "total".into(),
                Counter::Group(g) => g.id.clone(),
                Counter::App(a) => a.id.clone(),
            })
            .collect();
        assert_eq!(ids, ["school", "games", "desktop:mc", "desktop:unused"]);
        // an app not used today keeps showing, under its saved name
        let mut s = s;
        s.app_names.insert("desktop:unused".into(), "Unused App".into());
        let c = visible_counters(&s, &usage());
        assert!(matches!(&c[3], Counter::App(a) if a.name == "Unused App" && a.used_seconds == 0));
    }

    #[test]
    fn file_round_trip_and_bad_files_fall_back_to_defaults() {
        let dir = std::env::temp_dir().join(format!("sg-tray-settings-{}", std::process::id()));
        let path = dir.join("screenguard").join("tray.toml");
        assert_eq!(TraySettings::load_from(&path), TraySettings::default());

        let s = TraySettings { show_label: false, theme: Theme::Dark, counters: CounterMode::Chosen, groups: vec!["g".into()], ..Default::default() };
        s.save_to(&path).unwrap();
        assert_eq!(TraySettings::load_from(&path), s);

        // a partial file keeps defaults for the rest; garbage gives defaults
        std::fs::write(&path, "show_label = false\n").unwrap();
        let p = TraySettings::load_from(&path);
        assert!(!p.show_label && p.counters == CounterMode::Automatic && p.theme == Theme::System);
        std::fs::write(&path, "this is = = not toml").unwrap();
        assert_eq!(TraySettings::load_from(&path), TraySettings::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! The child's last 7 days on this computer, for the window's week graph,
//! read from the agent's own usage tables (`usage_log`, `group_usage_log`,
//! `app_usage_log`) and the cached limits.

use chrono::{Datelike, NaiveDate};
use common::child_usage::ChildUsage;
use common::models::AppGroupConfig;
use common::usage_history::{used_elsewhere, HistoryApp, HistoryDay, HistoryGroup, UsageHistory, HISTORY_DAYS};
use std::collections::BTreeMap;

use crate::db::{CachedLimit, Db};

/// One day's rows, as read from the database.
#[derive(Default)]
pub struct DayRows {
    pub total: u64,
    pub groups: std::collections::HashMap<String, u64>,
    /// (app id, display name, `;`-separated categories, seconds)
    pub apps: Vec<(String, String, String, u64)>,
}

pub fn read(db: &Db, uid: u32, today: NaiveDate, now: &ChildUsage) -> UsageHistory {
    let days: Vec<(NaiveDate, DayRows)> = (0..HISTORY_DAYS as i64)
        .rev()
        .map(|back| {
            let d = today - chrono::Duration::days(back);
            let date = d.to_string();
            let rows = DayRows {
                total: db.get_usage_seconds(uid, &date).unwrap_or(0),
                groups: db.get_group_usage(uid, &date).unwrap_or_default(),
                apps: db.get_app_usage_day(uid, &date).unwrap_or_default(),
            };
            (d, rows)
        })
        .collect();
    let limits = db.get_cached_daily_limits(uid).unwrap_or_default();
    let groups = db.get_cached_app_groups(uid, &today.to_string()).unwrap_or_default();
    let elsewhere: u64 = db.get_group_elsewhere(uid, &today.to_string()).unwrap_or_default().values().sum();
    build(&days, &limits, &groups, now, elsewhere)
}

/// Pure part of [`read`]: `days` oldest first, today last; `now` is today's
/// state as the server reported it (all computers).
pub fn build(
    days: &[(NaiveDate, DayRows)],
    limits: &[CachedLimit],
    groups: &[AppGroupConfig],
    now: &ChildUsage,
    group_elsewhere: u64,
) -> UsageHistory {
    let lang = now.language.as_str();
    let last = days.len().saturating_sub(1);
    let order: Vec<(&str, &[common::apps::GroupRule])> = groups.iter().map(|g| (g.id.as_str(), g.rules.as_slice())).collect();
    let mut apps: BTreeMap<String, HistoryApp> = BTreeMap::new();
    let out_days = days
        .iter()
        .enumerate()
        .map(|(i, (date, rows))| {
            let weekday = date.weekday().num_days_from_monday() as u8;
            let is_today = i == last;
            let limit_seconds = if is_today && now.total.limit_seconds.is_some() {
                now.total.limit_seconds
            } else {
                limits.iter().find(|l| l.day_of_week == weekday).map(|l| l.allowed_minutes as u64 * 60)
            };
            let group_limits = groups
                .iter()
                .filter_map(|g| {
                    let today_view = now.groups.iter().find(|v| v.id == g.id).and_then(|v| v.limit_seconds);
                    let limit = match (is_today, today_view) {
                        (true, Some(l)) => Some(l),
                        _ => g.daily_limits.iter().find(|l| l.day_of_week == weekday).map(|l| l.allowed_minutes as u64 * 60),
                    };
                    // 0 = blocked that day: no line to draw
                    limit.filter(|&l| l > 0).map(|l| (g.id.clone(), l))
                })
                .collect();
            let mut day_apps = BTreeMap::new();
            for (id, name, cats, secs) in &rows.apps {
                if *secs == 0 {
                    continue;
                }
                day_apps.insert(id.clone(), *secs);
                // newer days overwrite: the latest name and categories win
                let cats: Vec<String> = cats.split(';').filter(|c| !c.is_empty()).map(str::to_string).collect();
                apps.insert(
                    id.clone(),
                    HistoryApp {
                        id: id.clone(),
                        name: name.clone(),
                        group_id: common::apps::assign_group(&order, id, &cats).map(str::to_string),
                    },
                );
            }
            HistoryDay {
                date: date.to_string(),
                total_seconds: rows.total,
                limit_seconds,
                groups: rows.groups.iter().filter(|(_, s)| **s > 0).map(|(k, v)| (k.clone(), *v)).collect(),
                group_limits,
                apps: day_apps,
            }
        })
        .collect::<Vec<_>>();
    let local_today = days.last().map_or(0, |(_, r)| r.total);
    UsageHistory {
        days: out_days,
        groups: groups
            .iter()
            .map(|g| HistoryGroup {
                id: g.id.clone(),
                name: crate::i18n::group_name(g.builtin.as_deref(), &g.name, lang),
                builtin: g.builtin.clone(),
            })
            .collect(),
        apps: apps.into_values().collect(),
        other_computers: now.updated_at != 0 && used_elsewhere(now.total.used_seconds, local_today, group_elsewhere),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::child_usage::{GroupUsageView, TotalUsage};

    fn day(s: &str, total: u64) -> (NaiveDate, DayRows) {
        (s.parse().unwrap(), DayRows { total, ..Default::default() })
    }

    fn games() -> AppGroupConfig {
        serde_json::from_value(serde_json::json!({
            "id": "g1", "name": "Games", "builtin": "games",
            "rules": [{"kind": "category", "value": "Game"}],
            "daily_limits": [{"day_of_week": 0, "allowed_minutes": 60}, {"day_of_week": 1, "allowed_minutes": 0}]
        }))
        .unwrap()
    }

    #[test]
    fn limits_follow_weekdays_and_today_uses_the_server_figure() {
        // 2026-12-21 is a Monday
        let days = vec![day("2026-12-21", 600), day("2026-12-22", 0), day("2026-12-23", 300)];
        let limits = vec![CachedLimit { day_of_week: 0, allowed_minutes: 120 }, CachedLimit { day_of_week: 2, allowed_minutes: 90 }];
        let now = ChildUsage {
            updated_at: 1,
            language: "pl".into(),
            total: TotalUsage { used_seconds: 300, limit_seconds: Some(120 * 60), ..Default::default() },
            groups: vec![GroupUsageView { id: "g1".into(), name: "Gry".into(), builtin: Some("games".into()), limit_seconds: Some(1800), used_seconds: 0 }],
            ..Default::default()
        };
        let h = build(&days, &limits, &[games()], &now, 0);
        let l: Vec<Option<u64>> = h.days.iter().map(|d| d.limit_seconds).collect();
        assert_eq!(l, vec![Some(7200), None, Some(7200)], "today: the server's limit with extra time");
        assert_eq!(h.days[0].group_limits.get("g1"), Some(&3600));
        assert!(h.days[1].group_limits.is_empty(), "blocked day draws no line");
        assert_eq!(h.days[2].group_limits.get("g1"), Some(&1800));
        assert_eq!(h.groups[0].name, "Gry");
        assert!(!h.other_computers);
    }

    #[test]
    fn apps_get_their_group_and_latest_name() {
        let mut d1 = day("2026-12-22", 0);
        d1.1.apps = vec![("desktop:mc".into(), "Minecraft Old".into(), "Game".into(), 60), ("desktop:zero".into(), "Z".into(), "".into(), 0)];
        let mut d2 = day("2026-12-23", 0);
        d2.1.apps = vec![("desktop:mc".into(), "Minecraft".into(), "Game".into(), 30)];
        let h = build(&[d1, d2], &[], &[games()], &ChildUsage::default(), 0);
        assert_eq!(h.apps.len(), 1, "unused apps are left out");
        assert_eq!((h.apps[0].name.as_str(), h.apps[0].group_id.as_deref()), ("Minecraft", Some("g1")));
        assert_eq!(h.days[0].apps.get("desktop:mc"), Some(&60));
    }

    #[test]
    fn server_count_above_local_means_other_computers() {
        let days = vec![day("2026-12-23", 600)];
        let mut now = ChildUsage { updated_at: 1, ..Default::default() };
        now.total.used_seconds = 4000;
        assert!(build(&days, &[], &[], &now, 0).other_computers);
        now.total.used_seconds = 600;
        assert!(!build(&days, &[], &[], &now, 0).other_computers);
        assert!(build(&days, &[], &[], &now, 120).other_computers);
        // nothing from the server yet: say nothing
        now.updated_at = 0;
        now.total.used_seconds = 4000;
        assert!(!build(&days, &[], &[], &now, 0).other_computers);
    }
}

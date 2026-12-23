//! The last 7 days on this computer, as the agent hands them to the child's
//! window over D-Bus (`org.screenguard.Agent1.History`, JSON). Kept locally by
//! the agent; the server is not asked for it.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// How many days the window shows, today included.
pub const HISTORY_DAYS: usize = 7;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageHistory {
    /// Oldest first; the last one is today.
    pub days: Vec<HistoryDay>,
    /// Groups as configured now, names already translated.
    #[serde(default)]
    pub groups: Vec<HistoryGroup>,
    /// Apps seen in these days, with the group each counts towards now.
    #[serde(default)]
    pub apps: Vec<HistoryApp>,
    /// The child also used another computer today, so this computer's numbers
    /// fall short of what the server counts.
    #[serde(default)]
    pub other_computers: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HistoryDay {
    /// YYYY-MM-DD, local time.
    pub date: String,
    /// Screen time on this computer.
    pub total_seconds: u64,
    /// The daily limit for that weekday as set now; for today, with extra time.
    #[serde(default)]
    pub limit_seconds: Option<u64>,
    /// Group id → seconds on this computer.
    #[serde(default)]
    pub groups: BTreeMap<String, u64>,
    /// Group id → that weekday's group limit as set now (groups without one are absent).
    #[serde(default)]
    pub group_limits: BTreeMap<String, u64>,
    /// App id → seconds on this computer.
    #[serde(default)]
    pub apps: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HistoryGroup {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub builtin: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HistoryApp {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub group_id: Option<String>,
}

/// Whether the server's count for today (all computers) is visibly above this
/// computer's own: more than a sync's worth of difference, or group time
/// reported from elsewhere.
pub fn used_elsewhere(server_today: u64, local_today: u64, group_elsewhere: u64) -> bool {
    const SLACK: u64 = 3 * 60;
    group_elsewhere > 0 || server_today > local_today + SLACK
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_computers_needs_more_than_sync_lag() {
        assert!(!used_elsewhere(0, 0, 0));
        // server counts in whole minutes and a little behind: never "elsewhere"
        assert!(!used_elsewhere(3600, 3700, 0));
        assert!(!used_elsewhere(3780, 3600, 0));
        assert!(used_elsewhere(3781, 3600, 0));
        assert!(used_elsewhere(0, 0, 60));
    }

    #[test]
    fn old_json_without_optional_fields_parses() {
        let h: UsageHistory = serde_json::from_str(r#"{"days":[{"date":"2026-12-23","total_seconds":60}]}"#).unwrap();
        assert_eq!(h.days[0].limit_seconds, None);
        assert!(!h.other_computers);
    }
}

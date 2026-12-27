use chrono::{NaiveDate, NaiveTime};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Schedule {
    pub day_of_week: u8,
    pub start_time: NaiveTime,
    pub end_time: NaiveTime,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyLimit {
    pub day_of_week: u8,
    pub allowed_minutes: u32,
}

/// One screen time warning, as a parent set it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Warning {
    /// Minutes left when it fires.
    pub minutes: u32,
    /// Whether `message` is shown with it.
    pub enabled: bool,
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserConfig {
    pub local_uid: u32,
    pub profile_id: Uuid,
    pub status: UserStatus,
    pub schedules: Vec<Schedule>,
    pub daily_limits: Vec<DailyLimit>,
    pub adjustments_today: i32,
    pub adjustment_message: Option<String>,
    pub lockout_grace_minutes: u32,
    #[serde(default)]
    pub preserve_tasks_on_lock: bool,
    pub warning_thresholds_minutes: Vec<u32>,
    /// What each warning says. `warning_thresholds_minutes` decides when one
    /// fires; this is only looked up for the text. Empty from older servers.
    #[serde(default)]
    pub warnings: Vec<Warning>,
    #[serde(default = "default_lang")]
    pub language: String,
    #[serde(default)]
    pub blocked_domains: Vec<String>,
    /// App groups with this profile's limits (#27). Absent from older servers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub app_groups: Vec<AppGroupConfig>,
    /// New-app approval (#27): present only when the mode is on for the profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_approval: Option<AppApprovalConfig>,
    /// A parent locked this profile (#28). Absent = not locked; absent from older
    /// servers, ignored by older agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_lock: Option<ParentLock>,
    /// Today's allowed hours added by a parent on top of `schedules`, so they
    /// hold offline too. Ignored by older agents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_windows: Vec<crate::windows::TimeSpan>,
}

/// A lock set by a parent (#28), independent of time: the user stays locked
/// whatever time is left, the session is never ended, nothing is counted, and
/// the remaining time is untouched for when the lock is lifted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParentLock {
    /// Unix seconds at which the lock ends by itself ("for today" = the parent's
    /// next midnight). `None` = until a parent unlocks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<i64>,
}

impl ParentLock {
    /// Whether the lock is in force at `now` (unix seconds).
    pub fn active_at(&self, now: i64) -> bool {
        self.until.is_none_or(|until| now < until)
    }
}

/// Apps a child may run while new-app approval is on; anything else is closed
/// on start and requested from the parents (unless denied).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppApprovalConfig {
    #[serde(default)]
    pub approved: Vec<String>,
    #[serde(default)]
    pub denied: Vec<String>,
    /// Apps the child asked for that the parents haven't decided on yet (also
    /// in `approved`, kept closed by the Blocked group). `None` from servers
    /// that don't tell; older agents ignore the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<Vec<String>>,
}

/// An app group as the agent needs it: who's in it and today's limits.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppGroupConfig {
    pub id: String,
    pub name: String,
    /// `games` / `browsers` for the predefined groups (the agent localizes those names).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin: Option<String>,
    pub rules: Vec<crate::apps::GroupRule>,
    /// Empty = no limit; 0 minutes = blocked that day.
    #[serde(default)]
    pub daily_limits: Vec<DailyLimit>,
    /// Extra (or fewer, if negative) minutes for today, granted by a parent.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub adjustment_today: i32,
    /// Its apps open without asking the parents, even with "block new apps" on
    /// (the predefined System and Tools groups). Older agents ignore it; the
    /// server then allows such an app as soon as it is asked for.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_approval: bool,
}

fn is_zero(v: &i32) -> bool {
    *v == 0
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn default_lang() -> String { "en".to_string() }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalUser {
    pub local_uid: u32,
    pub username: String,
    pub display_name: String,
    /// Can become administrator (wheel/sudo/admin group or a sudoers rule) and so
    /// install software system-wide. `None` from agents that don't check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_admin: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeartbeatEntry {
    pub local_uid: u32,
    pub active_seconds_since_last: u32,
    pub idle: bool,
    pub session_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageEntry {
    pub local_uid: u32,
    pub date: NaiveDate,
    pub used_seconds: u64,
    /// How much of `used_seconds` passed under a parent pass (not counted
    /// against the day).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub pass_seconds: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemainingEntry {
    pub local_uid: u32,
    pub remaining_minutes: i32,
    pub limit_today_minutes: Option<u32>,
    pub used_today_minutes: u32,
    pub adjustments_today_minutes: i32,
    pub current_window_ends_at: Option<NaiveTime>,
    pub next_window_starts_at: Option<NaiveTime>,
    pub enforce: EnforceAction,
    /// Today's time per app group on the profile's *other* computers (#27); the
    /// agent adds its own live count and checks the limit itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group_usage_elsewhere: Vec<GroupUsage>,
    /// Time left of a parent pass: no limits, nothing counted. `None` = no pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pass_remaining_seconds: Option<u64>,
    /// Today's latest request for more time from this child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_request: Option<TimeRequestState>,
}

/// A child's request for more time, as the parent left it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeRequestState {
    pub id: String,
    pub minutes: u32,
    /// `None` = time on the computer, else an app group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    /// `pending` / `approved` / `declined`.
    pub status: String,
    /// How it was approved: `extra` time or a `pass`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted_minutes: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupUsage {
    pub group_id: String,
    pub used_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EnforceAction {
    Allow,
    Warn,
    Lock,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UserStatus {
    Managed,
    Unmanaged,
}

#[cfg(test)]
mod parent_lock_tests {
    use super::ParentLock;

    #[test]
    fn active_until_its_end() {
        assert!(ParentLock { until: None }.active_at(i64::MAX));
        let today = ParentLock { until: Some(1_000) };
        assert!(today.active_at(999));
        assert!(!today.active_at(1_000));
    }

    #[test]
    fn wire_shape_is_minimal() {
        assert_eq!(serde_json::to_string(&ParentLock { until: None }).unwrap(), "{}");
        assert_eq!(serde_json::to_string(&ParentLock { until: Some(5) }).unwrap(), r#"{"until":5}"#);
        let p: ParentLock = serde_json::from_str("{}").unwrap();
        assert_eq!(p.until, None);
    }
}

#[cfg(test)]
mod tests {
    /// Old agents (no `pending` field) read the new server's config, and new
    /// agents read an old server's (no `pending`: `None`).
    #[test]
    fn approval_config_pending_is_compatible_both_ways() {
        #[derive(serde::Deserialize)]
        struct OldAgent {
            approved: Vec<String>,
        }
        use super::AppApprovalConfig;
        let new = AppApprovalConfig { approved: vec!["a".into()], denied: vec![], pending: Some(vec!["a".into()]) };
        let json = serde_json::to_string(&new).unwrap();
        assert_eq!(serde_json::from_str::<OldAgent>(&json).unwrap().approved, vec!["a"]);
        let from_old: AppApprovalConfig = serde_json::from_str(r#"{"approved":["a"],"denied":[]}"#).unwrap();
        assert_eq!(from_old.pending, None);
    }

    #[test]
    fn group_no_approval_is_compatible_both_ways() {
        use super::AppGroupConfig;
        let old_server = r#"{"id":"g","name":"Games","rules":[]}"#;
        assert!(!serde_json::from_str::<AppGroupConfig>(old_server).unwrap().no_approval);
        let mut g: AppGroupConfig = serde_json::from_str(old_server).unwrap();
        assert!(!serde_json::to_string(&g).unwrap().contains("no_approval")); // omitted when false
        g.no_approval = true;
        let json = serde_json::to_string(&g).unwrap();
        assert!(serde_json::from_str::<AppGroupConfig>(&json).unwrap().no_approval);
        // an older agent's struct (no such field, no deny_unknown_fields) still parses it
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        struct OldAgent {
            id: String,
            rules: Vec<crate::apps::GroupRule>,
        }
        assert_eq!(serde_json::from_str::<OldAgent>(&json).unwrap().id, "g");
    }

    use super::UserConfig;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct LegacyUserConfig {
        local_uid: u32,
    }

    #[test]
    fn user_config_missing_preserve_tasks_defaults_to_false() {
        let json = r#"{
            "local_uid": 1000,
            "profile_id": "00000000-0000-0000-0000-000000000001",
            "status": "managed",
            "schedules": [],
            "daily_limits": [],
            "adjustments_today": 0,
            "adjustment_message": null,
            "lockout_grace_minutes": 5,
            "warning_thresholds_minutes": [15, 5, 1]
        }"#;

        let config: UserConfig = serde_json::from_str(json).unwrap();

        assert!(!config.preserve_tasks_on_lock);
    }

    #[test]
    fn user_config_without_warnings_gets_an_empty_list() {
        let json = r#"{
            "local_uid": 1000,
            "profile_id": "00000000-0000-0000-0000-000000000001",
            "status": "managed",
            "schedules": [],
            "daily_limits": [],
            "adjustments_today": 0,
            "adjustment_message": null,
            "lockout_grace_minutes": 5,
            "warning_thresholds_minutes": [15, 5, 1]
        }"#;

        let config: UserConfig = serde_json::from_str(json).unwrap();

        assert!(config.warnings.is_empty());
    }

    #[test]
    fn user_config_serializes_preserve_tasks_setting() {
        let mut value = serde_json::json!({
            "local_uid": 1000,
            "profile_id": "00000000-0000-0000-0000-000000000001",
            "status": "managed",
            "schedules": [],
            "daily_limits": [],
            "adjustments_today": 0,
            "adjustment_message": null,
            "lockout_grace_minutes": 5,
            "warning_thresholds_minutes": [15, 5, 1]
        });
        let config: UserConfig = serde_json::from_value(value.clone()).unwrap();
        value["preserve_tasks_on_lock"] = serde_json::Value::Bool(false);
        value["language"] = serde_json::Value::String("en".to_string());
        value["blocked_domains"] = serde_json::json!([]);
        value["warnings"] = serde_json::json!([]);

        assert_eq!(serde_json::to_value(config).unwrap(), value);
    }

    #[test]
    fn legacy_agent_ignores_preserve_tasks_field() {
        let config: LegacyUserConfig = serde_json::from_value(serde_json::json!({
            "local_uid": 1000,
            "preserve_tasks_on_lock": true
        })).unwrap();

        assert_eq!(config.local_uid, 1000);
    }
}

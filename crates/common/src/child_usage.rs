//! What the agent tells the child's dashboard (#48): today's total, every app
//! group and the apps used on this computer. Sent as JSON over the agent's
//! `Usage` D-Bus method so new fields never need a new method signature:
//! readers ignore what they don't know, and every field added later must be
//! `#[serde(default)]`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ChildUsage {
    /// `allow` / `warn` / `lock`, as in `Status`.
    pub enforce: String,
    /// Unix seconds of the last update from the server; 0 = never.
    pub updated_at: u64,
    pub language: String,
    pub total: TotalUsage,
    /// Every group of the child's profile, with or without a limit today.
    #[serde(default)]
    pub groups: Vec<GroupUsageView>,
    /// Apps used today on this computer only, most used first.
    #[serde(default)]
    pub apps: Vec<AppUsageView>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TotalUsage {
    pub used_seconds: u64,
    /// Today's limit including extra time from a parent; `None` = no daily limit.
    pub limit_seconds: Option<u64>,
    pub remaining_seconds: i64,
    /// False when neither a daily limit nor a schedule window caps today.
    pub limited: bool,
    /// End of the current allowed window, `HH:MM`, if a schedule applies.
    pub window_ends_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupUsageView {
    pub id: String,
    /// Display name in the child's language.
    pub name: String,
    /// `games` / `browsers` for the predefined groups.
    pub builtin: Option<String>,
    /// Today's limit including extra time; `None` = no limit, `Some(0)` = blocked.
    pub limit_seconds: Option<u64>,
    /// On all the child's computers.
    pub used_seconds: u64,
}

impl GroupUsageView {
    pub fn remaining_seconds(&self) -> Option<i64> {
        self.limit_seconds.map(|l| l as i64 - self.used_seconds as i64)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppUsageView {
    pub id: String,
    pub name: String,
    pub used_seconds: u64,
    /// The group the app counts towards, if any.
    #[serde(default)]
    pub group_id: Option<String>,
}

/// A parent pass and the child's request for more time, sent as JSON over the
/// agent's `Extra` D-Bus method. Kept apart from `ChildUsage`; the same rule
/// applies: every field added later must be `#[serde(default)]`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ChildExtra {
    /// Time left of a parent pass; `None` = no pass.
    #[serde(default)]
    pub pass_remaining_seconds: Option<u64>,
    /// Today's latest request and the parent's answer.
    #[serde(default)]
    pub request: Option<crate::models::TimeRequestState>,
    /// The agent reaches the server, so a request can go out. Agents from
    /// before this field are taken as online: the button then just tries.
    #[serde(default = "yes")]
    pub online: bool,
    /// Apps closed today that still can't open, most recent first.
    #[serde(default)]
    pub closed_apps: Vec<ClosedApp>,
}

fn yes() -> bool {
    true
}

/// An app that was closed today and still may not open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClosedApp {
    /// `common::apps::AppId` as a string, for `RequestApp`.
    pub id: String,
    pub name: String,
    /// `new` (not allowed yet), `blocked` (the parents' Blocked group) or
    /// `limit` (its group has no time left: ask for time instead).
    pub reason: String,
    /// The group whose time ran out (`limit`).
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub group_name: Option<String>,
    /// Unix seconds of the last close.
    pub closed_at: i64,
    /// Unix seconds of the child's request, if one was sent today.
    #[serde(default)]
    pub asked_at: Option<i64>,
    /// The parents have the request and haven't answered yet (only servers
    /// with new-app approval on say so).
    #[serde(default)]
    pub waiting: bool,
    /// The parents kept it closed after today's request.
    #[serde(default)]
    pub declined: bool,
}

/// Why the agent refused `RequestTime` or `RequestApp`: the D-Bus error's
/// message, so the window can say it in the child's language.
pub mod refusal {
    /// No connection to the server.
    pub const OFFLINE: &str = "offline";
    /// A request for more time already waits for an answer.
    pub const WAITING: &str = "waiting";
    /// Asked a moment ago.
    pub const TOO_SOON: &str = "too_soon";
    /// This account has no limits.
    pub const NOT_MANAGED: &str = "not_managed";
    pub const BAD_MINUTES: &str = "bad_minutes";
    pub const UNKNOWN_GROUP: &str = "unknown_group";
    /// The app isn't closed today (anymore), or its group is only out of time.
    pub const NOT_CLOSED: &str = "not_closed";
    /// Already asked for this app today.
    pub const ALREADY_ASKED: &str = "already_asked";
    pub const SEND_FAILED: &str = "send_failed";
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_tolerates_missing_and_unknown_fields() {
        let u = ChildUsage {
            enforce: "allow".into(),
            updated_at: 5,
            language: "pl".into(),
            total: TotalUsage { used_seconds: 60, limit_seconds: Some(3600), remaining_seconds: 3540, limited: true, window_ends_at: Some("20:00".into()) },
            groups: vec![GroupUsageView { id: "g".into(), name: "Gry".into(), builtin: Some("games".into()), limit_seconds: None, used_seconds: 0 }],
            apps: vec![AppUsageView { id: "desktop:x".into(), name: "X".into(), used_seconds: 9, group_id: None }],
        };
        let json = serde_json::to_string(&u).unwrap();
        assert_eq!(serde_json::from_str::<ChildUsage>(&json).unwrap(), u);

        // an older agent's reply without groups/apps, plus a field from a newer one
        let old = r#"{"enforce":"lock","updated_at":1,"language":"en","future":1,
            "total":{"used_seconds":0,"limit_seconds":null,"remaining_seconds":0,"limited":false,"window_ends_at":null}}"#;
        let parsed: ChildUsage = serde_json::from_str(old).unwrap();
        assert!(parsed.groups.is_empty() && parsed.apps.is_empty());
    }

    #[test]
    fn extra_from_an_older_agent_counts_as_online() {
        let e: ChildExtra = serde_json::from_str(r#"{"pass_remaining_seconds":null}"#).unwrap();
        assert!(e.online && e.closed_apps.is_empty());
    }

    #[test]
    fn group_remaining_goes_negative_and_is_none_without_limit() {
        let mut g = GroupUsageView { id: "g".into(), name: "G".into(), builtin: None, limit_seconds: Some(600), used_seconds: 900 };
        assert_eq!(g.remaining_seconds(), Some(-300));
        g.limit_seconds = None;
        assert_eq!(g.remaining_seconds(), None);
    }
}

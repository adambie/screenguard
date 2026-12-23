//! Asking the parents, on purpose, from the window: for more time (on the
//! computer or for one app group) and to allow an app that was closed today.
//! Plain Rust, no UI types, so it's unit tested.

use common::child_usage::{refusal, ChildExtra, ChildUsage, ClosedApp};
use common::tray_settings::is_block_list;

use crate::i18n::{fill, tr, K};
use crate::view::{fmt_dur, Tone};

/// The amounts offered, in minutes (the agent takes 1–240).
pub const AMOUNTS: [u32; 4] = [15, 30, 45, 60];

/// "Ask for more time" under the ring.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AskButton {
    pub visible: bool,
    pub enabled: bool,
    /// Blue: little time left, or a group out of time.
    pub primary: bool,
    pub label: String,
}

/// The answer, or the wait for it, under the ring.
#[derive(Debug, Clone, PartialEq)]
pub struct Banner {
    pub tone: Tone,
    pub title: String,
    pub body: String,
}

/// One "more time for" choice: `""` = the computer, else a group id.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub key: String,
    pub name: String,
    pub left: String,
}

/// One app in "Closed today".
#[derive(Debug, Clone, PartialEq)]
pub struct ClosedRow {
    pub id: String,
    pub name: String,
    pub status: String,
    /// 0 none, 1 ask to allow, 2 ask for time (its group is out of time).
    pub action: i32,
    pub action_label: String,
    /// The group to ask time for (`action` 2).
    pub group_id: String,
    pub waiting: bool,
}

fn lang(u: &ChildUsage) -> &str {
    if u.language.is_empty() { "en" } else { u.language.as_str() }
}

/// Groups time can be asked for: those with a limit today, not the parents'
/// Blocked group.
fn limited_groups(u: &ChildUsage) -> impl Iterator<Item = &common::child_usage::GroupUsageView> {
    u.groups.iter().filter(|g| g.limit_seconds.is_some() && !is_block_list(g))
}

fn pending(e: &ChildExtra) -> bool {
    e.request.as_ref().is_some_and(|r| r.status == "pending")
}

pub fn ask_button(u: &ChildUsage, e: Option<&ChildExtra>) -> AskButton {
    let Some(e) = e else { return AskButton::default() };
    let lang = lang(u);
    let something = u.total.limited || limited_groups(u).next().is_some();
    if !something || e.pass_remaining_seconds.is_some() || u.enforce == "lock" {
        return AskButton::default();
    }
    let low = u.total.limited && u.total.remaining_seconds <= 15 * 60;
    let group_out = limited_groups(u).any(|g| g.remaining_seconds().is_some_and(|r| r <= 0));
    let (enabled, label) = if !e.online {
        (false, tr(lang, K::NoConnection))
    } else if pending(e) {
        (false, tr(lang, K::OneAtATime))
    } else {
        (true, tr(lang, K::AskMoreTime))
    };
    AskButton { visible: true, enabled, primary: enabled && (low || group_out), label: label.into() }
}

fn context(u: &ChildUsage, group_id: Option<&str>) -> String {
    let lang = lang(u);
    match group_id {
        None => tr(lang, K::ThisComputer).into(),
        Some(id) => {
            let name = u.groups.iter().find(|g| g.id == id).map_or(id, |g| g.name.as_str());
            fill(lang, K::InGroup, &[("g", name)])
        }
    }
}

pub fn banner(u: &ChildUsage, e: Option<&ChildExtra>) -> Option<Banner> {
    let e = e?;
    let lang = lang(u);
    if let Some(left) = e.pass_remaining_seconds {
        return Some(Banner { tone: Tone::Accent, title: fill(lang, K::PassTitle, &[("t", &fmt_dur(left as i64))]), body: tr(lang, K::PassBody).into() });
    }
    let r = e.request.as_ref()?;
    let asked = fmt_dur(r.minutes as i64 * 60);
    let ctx = context(u, r.group_id.as_deref());
    match r.status.as_str() {
        "pending" => Some(Banner {
            tone: Tone::Warn,
            title: tr(lang, K::WaitingTitle).into(),
            body: format!("{} · {ctx}. {}", fill(lang, K::AskedFor, &[("t", &asked)]), tr(lang, K::AnswerHint)),
        }),
        "approved" if r.answer.as_deref() == Some("pass") => Some(Banner { tone: Tone::Accent, title: tr(lang, K::PassGiven).into(), body: String::new() }),
        "approved" => {
            let granted = fmt_dur(r.granted_minutes.unwrap_or(r.minutes) as i64 * 60);
            Some(Banner { tone: Tone::Ok, title: fill(lang, K::AddedTitle, &[("t", &granted)]), body: ctx })
        }
        "declined" => Some(Banner {
            tone: Tone::Muted,
            title: tr(lang, K::DeclinedTitle).into(),
            body: format!("{} {} · {ctx}.", tr(lang, K::DeclinedBody), fill(lang, K::AskedFor, &[("t", &asked)])),
        }),
        _ => None,
    }
}

/// What time can be asked for, the computer first.
pub fn targets(u: &ChildUsage) -> Vec<Target> {
    let lang = lang(u);
    let mut out = Vec::new();
    if u.total.limited {
        let left = u.total.remaining_seconds.max(0);
        out.push(Target {
            key: String::new(),
            name: tr(lang, K::Computer).into(),
            left: if left == 0 { tr(lang, K::NoTimeLeft).into() } else { fill(lang, K::Left, &[("t", &fmt_dur(left))]) },
        });
    }
    for g in limited_groups(u) {
        let left = g.remaining_seconds().unwrap_or(0);
        let left = match g.limit_seconds {
            Some(0) => tr(lang, K::BlockedToday).into(),
            _ if left <= 0 => tr(lang, K::NoTimeLeft).into(),
            _ => fill(lang, K::Left, &[("t", &fmt_dur(left))]),
        };
        out.push(Target { key: g.id.clone(), name: g.name.clone(), left });
    }
    out
}

pub fn amount_labels(lang: &str) -> Vec<String> {
    AMOUNTS.iter().map(|m| fill(lang, K::Minutes, &[("n", &m.to_string())])).collect()
}

pub fn send_label(lang: &str, minutes: u32) -> String {
    fill(lang, K::AskSend, &[("t", &fmt_dur(minutes as i64 * 60))])
}

fn clock(ts: i64) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(ts, 0).single().map(|t| t.format("%H:%M").to_string()).unwrap_or_default()
}

pub fn closed_rows(u: &ChildUsage, e: Option<&ChildExtra>) -> Vec<ClosedRow> {
    let Some(e) = e else { return Vec::new() };
    let lang = lang(u);
    e.closed_apps
        .iter()
        .map(|c: &ClosedApp| {
            let status = if c.declined {
                tr(lang, K::DeclinedBody).into()
            } else if let Some(at) = c.asked_at {
                fill(lang, K::YouAsked, &[("t", &clock(at))])
            } else if c.waiting {
                tr(lang, K::WaitingTitle).into()
            } else {
                match c.reason.as_str() {
                    "new" => fill(lang, K::NewClosedAt, &[("t", &clock(c.closed_at))]),
                    "limit" => fill(lang, K::GroupTimeUp, &[("g", c.group_name.as_deref().unwrap_or(""))]),
                    _ => tr(lang, K::BlockedByParents).into(),
                }
            };
            let (action, label) = if c.reason == "limit" {
                (2, tr(lang, K::AskTime))
            } else if c.asked_at.is_none() && !c.waiting && !c.declined {
                (1, tr(lang, K::AskAllow))
            } else if c.waiting {
                (0, tr(lang, K::WaitingShort))
            } else if c.declined {
                (0, "")
            } else {
                (0, tr(lang, K::AskedShort))
            };
            ClosedRow {
                id: c.id.clone(),
                name: c.name.clone(),
                status,
                action,
                action_label: label.into(),
                group_id: c.group_id.clone().unwrap_or_default(),
                waiting: c.waiting,
            }
        })
        .collect()
}

/// "Apps closed today: 2" and their names, for the main view's row.
pub fn closed_summary(u: &ChildUsage, e: Option<&ChildExtra>) -> Option<(String, String)> {
    let e = e?;
    if e.closed_apps.is_empty() {
        return None;
    }
    let lang = lang(u);
    let names: Vec<&str> = e.closed_apps.iter().map(|c| c.name.as_str()).collect();
    Some((fill(lang, K::ClosedCount, &[("n", &names.len().to_string())]), names.join(", ")))
}

/// What to tell the child when the agent refused (the D-Bus error's message).
pub fn refusal_text(lang: &str, code: &str) -> String {
    match code {
        refusal::OFFLINE => tr(lang, K::NoConnection),
        refusal::WAITING => tr(lang, K::OneAtATime),
        refusal::TOO_SOON => tr(lang, K::RefTooSoon),
        refusal::ALREADY_ASKED => tr(lang, K::RefAlready),
        refusal::NOT_CLOSED => tr(lang, K::RefNotClosed),
        _ => tr(lang, K::RefFailed),
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::child_usage::{GroupUsageView, TotalUsage};
    use common::models::TimeRequestState;

    fn usage(remaining: i64) -> ChildUsage {
        ChildUsage {
            enforce: "allow".into(),
            updated_at: 1,
            language: "en".into(),
            total: TotalUsage { used_seconds: 6480, limit_seconds: Some(7200), remaining_seconds: remaining, limited: true, window_ends_at: None },
            groups: vec![
                GroupUsageView { id: "g".into(), name: "Games".into(), builtin: Some("games".into()), limit_seconds: Some(4500), used_seconds: 4500 },
                GroupUsageView { id: "b".into(), name: "Blocked".into(), builtin: Some("blocked".into()), limit_seconds: Some(0), used_seconds: 0 },
                GroupUsageView { id: "w".into(), name: "Web".into(), builtin: None, limit_seconds: None, used_seconds: 60 },
            ],
            apps: vec![],
        }
    }

    fn extra() -> ChildExtra {
        ChildExtra { online: true, ..Default::default() }
    }

    fn request(status: &str, answer: Option<&str>) -> TimeRequestState {
        TimeRequestState { id: "r".into(), minutes: 30, group_id: None, status: status.into(), answer: answer.map(str::to_string), granted_minutes: None }
    }

    #[test]
    fn the_button_turns_blue_when_time_runs_low_and_waits_for_the_answer() {
        let u = usage(720);
        assert_eq!(ask_button(&u, None), AskButton::default()); // agent without Extra
        let b = ask_button(&u, Some(&extra()));
        assert!(b.visible && b.enabled && b.primary);
        assert_eq!(b.label, "Ask for more time");
        let mut e = extra();
        e.request = Some(request("pending", None));
        let b = ask_button(&u, Some(&e));
        assert!(b.visible && !b.enabled && !b.primary);
        assert_eq!(b.label, "One request at a time");
        e.online = false;
        e.request = None;
        assert_eq!(ask_button(&u, Some(&e)).label, "No connection to your parents");
        // a pass: nothing to ask for
        e.online = true;
        e.pass_remaining_seconds = Some(600);
        assert!(!ask_button(&u, Some(&e)).visible);
    }

    #[test]
    fn plenty_of_time_and_no_group_out_is_a_quiet_button() {
        let mut u = usage(5000);
        u.groups[0].used_seconds = 100;
        let b = ask_button(&u, Some(&extra()));
        assert!(b.visible && !b.primary);
        // no limit at all today: no button
        u.total.limited = false;
        u.groups.retain(|g| g.limit_seconds.is_none());
        assert!(!ask_button(&u, Some(&extra())).visible);
    }

    #[test]
    fn banners_follow_the_request() {
        let u = usage(720);
        let mut e = extra();
        assert_eq!(banner(&u, Some(&e)), None);
        e.request = Some(request("pending", None));
        let b = banner(&u, Some(&e)).unwrap();
        assert_eq!(b.title, "Waiting for your parents");
        assert!(b.body.starts_with("You asked for 30m more · On this computer."), "{}", b.body);
        e.request = Some(TimeRequestState { granted_minutes: Some(45), group_id: Some("g".into()), ..request("approved", Some("extra")) });
        let b = banner(&u, Some(&e)).unwrap();
        assert_eq!((b.title.as_str(), b.body.as_str()), ("Your parents added 45m", "In group: Games"));
        e.request = Some(request("declined", None));
        assert_eq!(banner(&u, Some(&e)).unwrap().title, "Not this time");
        e.pass_remaining_seconds = Some(2700);
        assert_eq!(banner(&u, Some(&e)).unwrap().title, "Parent pass: 45m left");
    }

    #[test]
    fn time_can_be_asked_for_the_computer_and_limited_groups() {
        let t = targets(&usage(720));
        let got: Vec<(&str, &str)> = t.iter().map(|t| (t.key.as_str(), t.left.as_str())).collect();
        assert_eq!(got, [("", "12m left"), ("g", "No time left")]); // not Blocked, not unlimited Web
        assert_eq!(send_label("en", 30), "Ask for 30m more");
        assert_eq!(amount_labels("de")[0], "15 Min.");
    }

    #[test]
    fn closed_apps_offer_the_right_ask() {
        let u = usage(720);
        let app = |id: &str, reason: &str| ClosedApp { id: id.into(), name: id.into(), reason: reason.into(), group_id: None, group_name: None, closed_at: 0, asked_at: None, waiting: false, declined: false };
        let mut e = extra();
        e.closed_apps = vec![
            app("steam", "new"),
            ClosedApp { group_id: Some("g".into()), group_name: Some("Games".into()), ..app("mc", "limit") },
            app("discord", "blocked"),
            ClosedApp { asked_at: Some(0), ..app("tux", "new") },
            ClosedApp { waiting: true, ..app("x", "blocked") },
            ClosedApp { asked_at: Some(0), declined: true, ..app("y", "blocked") },
            ClosedApp { asked_at: Some(0), waiting: true, ..app("z", "new") },
        ];
        let rows = closed_rows(&u, Some(&e));
        let got: Vec<(i32, &str)> = rows.iter().map(|r| (r.action, r.action_label.as_str())).collect();
        assert_eq!(got, [(1, "Ask to allow"), (2, "Ask for time"), (1, "Ask to allow"), (0, "Asked"), (0, "Waiting"), (0, ""), (0, "Waiting")]);
        assert_eq!(rows[1].status, "Games: time is up");
        assert_eq!(rows[2].status, "Blocked by your parents");
        assert_eq!(rows[4].status, "Waiting for your parents"); // asked on another computer, or before
        assert!(rows[3].status.starts_with("You asked at "));
        assert_eq!(rows[5].status, "Your parents said no.");
        assert_eq!(closed_summary(&u, Some(&e)).unwrap().0, "Apps closed today: 7");
        assert_eq!(refusal_text("pl", "offline"), "Brak połączenia z rodzicami");
        assert_eq!(refusal_text("en", "whatever"), "The request couldn't be sent. Try again later.");
    }
}

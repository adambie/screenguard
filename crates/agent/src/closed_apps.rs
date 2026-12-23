//! Apps closed today that the child can ask the parents about, on purpose, from
//! the window. Starting a new or blocked app only closes it and notes it here;
//! nothing reaches the parents until the child presses "Ask".

use common::child_usage::{ClosedApp, GroupUsageView};
use common::models::{AppApprovalConfig, AppGroupConfig};

use crate::db::ClosedAppRow;

/// What `app_enforce::Reason` a close is kept as: `None` = not kept.
pub fn reason_kept(reason: crate::app_enforce::Reason) -> Option<&'static str> {
    use crate::app_enforce::Reason::*;
    match reason {
        NeedsApproval | Waiting => Some("new"),
        BlockList | Denied => Some("blocked"),
        Limit | Blocked => Some("limit"),
    }
}

/// The rows of apps that still can't open, as the window shows them.
/// During a parent pass only the parents' Blocked group still closes apps.
pub fn views(rows: &[ClosedAppRow], groups: &[AppGroupConfig], approval: Option<&AppApprovalConfig>, group_views: &[GroupUsageView], pass: bool) -> Vec<ClosedApp> {
    let order: Vec<(&str, &[common::apps::GroupRule])> = groups.iter().map(|g| (g.id.as_str(), g.rules.as_slice())).collect();
    let mut out = Vec::new();
    for r in rows {
        let group = common::apps::assign_group(&order, &r.app_id, &r.categories).and_then(|id| groups.iter().find(|g| g.id == id));
        let in_blocked = group.is_some_and(|g| g.builtin.as_deref() == Some("blocked"));
        let needs_approval = !pass && approval.is_some_and(|a| !a.approved.contains(&r.app_id)) && !group.is_some_and(|g| g.no_approval);
        let exhausted = if pass {
            None
        } else {
            group.and_then(|g| group_views.iter().find(|v| v.id == g.id)).filter(|v| v.limit_seconds.is_some_and(|l| v.used_seconds >= l))
        };
        let reason = if (needs_approval || in_blocked) && r.reason == "new" {
            "new"
        } else if in_blocked {
            "blocked"
        } else if needs_approval {
            "new"
        } else if exhausted.is_some() {
            "limit"
        } else {
            continue; // it may open now
        };
        let limit = (reason == "limit").then_some(exhausted).flatten();
        let waiting = approval.and_then(|a| a.pending.as_ref()).is_some_and(|p| p.contains(&r.app_id));
        out.push(ClosedApp {
            id: r.app_id.clone(),
            name: r.name.clone(),
            reason: reason.into(),
            group_id: limit.map(|g| g.id.clone()),
            group_name: limit.map(|g| g.name.clone()),
            closed_at: r.closed_at,
            asked_at: r.asked_at,
            waiting,
            declined: !waiting && r.answer.as_deref() == Some("no"),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::apps::{GroupRule, RuleKind};

    fn group(id: &str, builtin: Option<&str>, apps: &[&str]) -> AppGroupConfig {
        AppGroupConfig {
            id: id.into(),
            name: id.into(),
            builtin: builtin.map(str::to_string),
            rules: apps.iter().map(|a| GroupRule { kind: RuleKind::AppId, value: a.to_string(), exclude: false }).collect(),
            daily_limits: vec![],
            adjustment_today: 0,
            no_approval: false,
        }
    }

    fn row(app: &str, reason: &str) -> ClosedAppRow {
        ClosedAppRow { app_id: app.into(), name: app.into(), icon: None, categories: vec![], reason: reason.into(), group_id: None, group_name: None, closed_at: 5, asked_at: None, answer: None }
    }

    fn view(id: &str, limit: Option<u64>, used: u64) -> GroupUsageView {
        GroupUsageView { id: id.into(), name: id.into(), builtin: None, limit_seconds: limit, used_seconds: used }
    }

    #[test]
    fn keeps_apps_that_still_cant_open() {
        let groups = vec![group("b", Some("blocked"), &["desktop:discord"]), group("games", None, &["desktop:mc"])];
        let approval = AppApprovalConfig { approved: vec!["desktop:discord".into(), "desktop:mc".into(), "desktop:ok".into()], denied: vec![], pending: Some(vec![]) };
        let rows = [row("desktop:steam", "new"), row("desktop:discord", "blocked"), row("desktop:mc", "limit"), row("desktop:ok", "new")];
        let v = views(&rows, &groups, Some(&approval), &[view("games", Some(3600), 3600)], false);
        let got: Vec<(&str, &str)> = v.iter().map(|c| (c.id.as_str(), c.reason.as_str())).collect();
        // desktop:ok was allowed since: gone
        assert_eq!(got, [("desktop:steam", "new"), ("desktop:discord", "blocked"), ("desktop:mc", "limit")]);
        assert_eq!(v[2].group_id.as_deref(), Some("games"));
    }

    #[test]
    fn an_asked_new_app_stays_new_while_the_parents_decide() {
        // the server put it into Blocked and marks it pending
        let groups = vec![group("b", Some("blocked"), &["desktop:steam"])];
        let approval = AppApprovalConfig { approved: vec!["desktop:steam".into()], denied: vec![], pending: Some(vec!["desktop:steam".into()]) };
        let v = views(&[row("desktop:steam", "new")], &groups, Some(&approval), &[], false);
        assert_eq!((v[0].reason.as_str(), v[0].waiting), ("new", true));
        // the parents kept it blocked
        let no = ClosedAppRow { asked_at: Some(9), answer: Some("no".into()), ..row("desktop:steam", "new") };
        let decided = AppApprovalConfig { pending: Some(vec![]), ..approval };
        assert!(views(&[no], &groups, Some(&decided), &[], false)[0].declined);
    }

    #[test]
    fn group_with_time_again_or_a_pass_lets_apps_open() {
        let groups = vec![group("b", Some("blocked"), &["desktop:discord"]), group("games", None, &["desktop:mc"])];
        let rows = [row("desktop:mc", "limit"), row("desktop:steam", "new"), row("desktop:discord", "blocked")];
        let approval = AppApprovalConfig::default();
        assert_eq!(views(&rows[..1], &groups, None, &[view("games", Some(3600), 100)], false), vec![]);
        // a pass: only the parents' Blocked group still closes
        let v = views(&rows, &groups, Some(&approval), &[view("games", Some(3600), 3600)], true);
        assert_eq!(v.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["desktop:discord"]);
    }
}

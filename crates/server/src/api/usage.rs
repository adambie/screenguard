use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use chrono::{Datelike, Local};
use serde::Deserialize;
use std::sync::Arc;
use uuid::Uuid;

use crate::api::auth::{internal, not_found};
use crate::app_usage;
use crate::db;
use crate::remaining;
use crate::state::AppState;

#[derive(Deserialize)]
pub struct UsageQuery {
    pub from: Option<String>,
    pub to: Option<String>,
}

pub async fn get_usage(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Query(q): Query<UsageQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    db::get_profile(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)?;

    let today = Local::now().date_naive();
    let to = q.to.unwrap_or_else(|| today.to_string());
    let from = q.from.unwrap_or_else(|| {
        (today - chrono::Duration::days(30)).to_string()
    });

    let daily = db::get_daily_usage_for_profile(&state.db, id, &from, &to).await.map_err(internal)?;
    let by_agent_raw = db::get_usage_by_agent_for_profile(&state.db, id, &from, &to).await.map_err(internal)?;
    let limits = db::get_daily_limits(&state.db, id).await.map_err(internal)?;
    let adj = db::get_adjustments(&state.db, id, Some(&from), Some(&to)).await.map_err(internal)?;

    let usage: Vec<serde_json::Value> = daily.iter().map(|(date, secs)| {
        let dow = db::weekday_for_date(date);
        let limit_min = limits.iter().find(|l| l.day_of_week == dow).map(|l| l.allowed_minutes);
        let adj_min: i32 = adj.iter().filter(|a| a.target_date == *date).map(|a| a.adjustment_minutes).sum();
        serde_json::json!({
            "date": date,
            "used_minutes": secs / 60,
            "limit_minutes": limit_min,
            "adjustments_minutes": adj_min,
        })
    }).collect();

    // Group by agent.
    let agents = db::list_agents(&state.db).await.map_err(internal)?;
    let mut by_agent: std::collections::HashMap<Uuid, Vec<serde_json::Value>> = std::collections::HashMap::new();
    for (agent_id, _agent_user_id, date, secs) in &by_agent_raw {
        by_agent.entry(*agent_id).or_default().push(serde_json::json!({
            "date": date,
            "used_minutes": secs / 60,
        }));
    }
    let by_agent_out: Vec<serde_json::Value> = by_agent.iter().map(|(aid, daily)| {
        let name = agents.iter().find(|a| a.id == *aid).map(|a| a.display_name.as_str()).unwrap_or("unknown");
        serde_json::json!({ "agent_name": name, "daily": daily })
    }).collect();

    Ok(Json(serde_json::json!({ "usage": usage, "by_agent": by_agent_out })))
}

#[derive(Deserialize)]
pub struct AppUsageQuery {
    /// `day` (default), `week` (Monday–Sunday containing `date`) or `total`.
    pub range: Option<String>,
    /// YYYY-MM-DD, default today (server's local date).
    pub date: Option<String>,
}

/// Per-app usage of a profile (#27), summed over all its agents.
pub async fn get_app_usage(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Query(q): Query<AppUsageQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    db::get_profile(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)?;
    let bad = |msg: &str| (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": msg })));

    let date = match q.date.as_deref() {
        Some(d) => d.parse::<chrono::NaiveDate>().map_err(|_| bad("date must be YYYY-MM-DD"))?,
        None => Local::now().date_naive(),
    };
    let range = q.range.as_deref().unwrap_or("day");
    let (from, to) = match range {
        "day" => (Some(date), Some(date)),
        "week" => {
            let monday = date - chrono::Duration::days(date.weekday().num_days_from_monday() as i64);
            (Some(monday), Some(monday + chrono::Duration::days(6)))
        }
        "total" => (None, None),
        _ => return Err(bad("range must be day, week or total")),
    };

    let apps = app_usage::totals(&state.db, id, from, to).await.map_err(internal)?;
    let total_seconds: i64 = apps.iter().map(|a| a.seconds).sum();
    let days = match (range, from, to) {
        ("week", Some(f), Some(t)) => {
            let rows = app_usage::daily(&state.db, id, f, t).await.map_err(internal)?;
            f.iter_days()
                .take_while(|d| *d <= t)
                .map(|d| {
                    let ds = d.to_string();
                    let apps: Vec<_> = rows
                        .iter()
                        .filter(|(rd, _, _)| *rd == ds)
                        .map(|(_, app, s)| serde_json::json!({ "app_id": app, "seconds": s }))
                        .collect();
                    let seconds: i64 = rows.iter().filter(|(rd, _, _)| *rd == ds).map(|(_, _, s)| s).sum();
                    serde_json::json!({ "date": ds, "seconds": seconds, "apps": apps })
                })
                .collect()
        }
        _ => Vec::new(),
    };
    let available = app_usage::profile_has_capability(&state.db, id).await.map_err(internal)?;

    // per group: the agents' group time (counted once while any member ran);
    // for days before agents reported groups, the sum of the member apps
    let groups = crate::app_groups::list_groups(&state.db, id).await.map_err(internal)?;
    let reported = app_usage::group_totals(&state.db, id, from, to).await.map_err(internal)?;
    let limits = crate::app_groups::limits(&state.db, &id.to_string()).await.map_err(internal)?;
    let adjustments = crate::app_groups::adjustments(&state.db, &id.to_string(), &date.to_string()).await.map_err(internal)?;
    let dow = date.weekday().num_days_from_monday() as u8;
    let groups_out: Vec<serde_json::Value> = groups
        .iter()
        .map(|g| {
            let seconds: i64 = reported.get(&g.id).copied().unwrap_or_else(|| {
                apps.iter()
                    .filter(|a| crate::app_groups::group_of(&groups, &a.app_id, &a.categories) == Some(g.id.as_str()))
                    .map(|a| a.seconds)
                    .sum()
            });
            let limit = (range == "day")
                .then(|| limits.get(&g.id).and_then(|l| l.iter().find(|(d, _)| *d == dow)).map(|(_, m)| *m))
                .flatten();
            // a blocked day stays blocked; otherwise extra time raises the limit
            let limit = limit.map(|m| if m == 0 { 0 } else { (m + adjustments.get(&g.id).copied().unwrap_or(0)).max(0) });
            serde_json::json!({ "id": g.id, "name": g.name, "builtin": g.builtin, "seconds": seconds, "limit_minutes": limit })
        })
        .collect();

    Ok(Json(serde_json::json!({
        "range": range,
        "from": from,
        "to": to,
        "apps": apps,
        "total_seconds": total_seconds,
        "days": days,
        "app_usage_available": available,
        "groups": groups_out,
    })))
}

pub async fn get_status(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let profile = db::get_profile(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)?;

    let today = Local::now().date_naive();
    let today_str = today.to_string();
    let dow = today.weekday().num_days_from_monday() as u8;
    let used_secs = db::get_used_seconds_for_profile_today(&state.db, id, &today_str).await.map_err(internal)?;
    let limits = db::get_daily_limits(&state.db, id).await.map_err(internal)?;
    let adj = db::sum_adjustments_for_date(&state.db, id, &today_str).await.map_err(internal)?;
    let limit_min = limits.iter().find(|l| l.day_of_week == dow).map(|l| l.allowed_minutes);
    let used_min = (used_secs / 60) as i32;
    let effective_limit = limit_min.unwrap_or(1440);
    let remaining = (effective_limit + adj - used_min).max(0);

    // Per-agent breakdown.
    let agent_users = db::get_agent_users_for_profile(&state.db, id).await.map_err(internal)?;
    let online = state.online.read().await;
    let mut agents_out = Vec::new();
    for au in &agent_users {
        let agent = db::get_agent_by_id(&state.db, au.agent_id).await.map_err(internal)?;
        let Some(agent) = agent else { continue; };
        let agent_used: i64 = db::get_usage_by_agent_for_profile(&state.db, id, &today_str, &today_str)
            .await.map_err(internal)?
            .iter()
            .filter(|(aid, _, _, _)| *aid == au.agent_id)
            .map(|(_, _, _, s)| s)
            .sum();
        agents_out.push(serde_json::json!({
            "agent_id": au.agent_id,
            "agent_name": agent.display_name,
            "local_username": au.local_username,
            "online": online.values().any(|h| h.agent_id == au.agent_id),
            "last_seen_at": agent.last_seen_at,
            "used_today_minutes": agent_used / 60,
        }));
    }

    let parent_lock = db::active_parent_lock(&state.db, id, chrono::Utc::now().timestamp()).await.map_err(internal)?;
    let enforce = if remaining <= 0 || parent_lock.is_some() { "lock" } else { "allow" };

    Ok(Json(serde_json::json!({
        "profile": {
            "id": profile.id,
            "display_name": profile.display_name,
            "today": {
                "date": today_str,
                "day_of_week": dow,
                "limit_minutes": limit_min,
                "used_minutes": used_min,
                "adjustments_minutes": adj,
                "remaining_minutes": remaining,
                "enforce": enforce,
                // #28: set while a parent's lock is in force; `until` null = until unlocked.
                // Always an explicit object (never `{}`, which templates treat as false).
                "parent_lock": parent_lock.map(|l| serde_json::json!({ "until": l.until })),
            },
            "agents": agents_out,
        }
    })))
}

pub async fn dashboard(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let profiles = db::list_profiles(&state.db).await.map_err(internal)?;
    let today = Local::now().date_naive();
    let today_str = today.to_string();
    let dow = today.weekday().num_days_from_monday() as u8;
    let pending = db::pending_agent_count(&state.db).await.map_err(internal)?;
    let online = state.online.read().await;

    let now = chrono::Utc::now().timestamp();
    let mut out = Vec::new();
    for p in &profiles {
        let used_secs = db::get_used_seconds_for_profile_today(&state.db, p.id, &today_str)
            .await.map_err(internal)?;
        let limits = db::get_daily_limits(&state.db, p.id).await.map_err(internal)?;
        let adj = db::sum_adjustments_for_date(&state.db, p.id, &today_str).await.map_err(internal)?;
        let limit_min = limits.iter().find(|l| l.day_of_week == dow).map(|l| l.allowed_minutes);
        let used_min = (used_secs / 60) as i32;
        let remaining = limit_min.map(|l| (l + adj - used_min).max(0));
        // #28: a parent's lock locks regardless of time, same as /status
        let parent_lock = db::active_parent_lock(&state.db, p.id, now).await.map_err(internal)?;
        let enforce = if remaining.map(|r| r <= 0).unwrap_or(false) || parent_lock.is_some() { "lock" } else { "allow" };

        let agent_users = db::get_agent_users_for_profile(&state.db, p.id).await.map_err(internal)?;
        let agents_total = agent_users.iter().map(|u| u.agent_id).collect::<std::collections::HashSet<_>>().len();
        let agents_online = agent_users.iter()
            .map(|u| u.agent_id)
            .collect::<std::collections::HashSet<_>>()
            .iter()
            .filter(|aid| online.values().any(|h| h.agent_id == **aid))
            .count();

        out.push(serde_json::json!({
            "id": p.id,
            "display_name": p.display_name,
            "remaining_minutes": remaining,
            "limit_minutes": limit_min,
            "used_minutes": used_min,
            "enforce": enforce,
            "parent_lock": parent_lock.map(|l| serde_json::json!({ "until": l.until })),
            "agents_online": agents_online,
            "agents_total": agents_total,
        }));
    }

    let _ = remaining::build_config_push;

    Ok(Json(serde_json::json!({ "profiles": out, "pending_agents": pending })))
}

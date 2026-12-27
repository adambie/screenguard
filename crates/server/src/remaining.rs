use anyhow::Result;
use chrono::{DateTime, NaiveTime, TimeZone, Utc};
use common::messages::ConfigPush;
use common::models::{
    DailyLimit as ModelDailyLimit, EnforceAction, RemainingEntry, Schedule as ModelSchedule,
    UserConfig, UserStatus,
};
use uuid::Uuid;

use crate::db::{self, DbPool};
use crate::extra;

pub async fn calculate_remaining_for_agent(
    pool: &DbPool,
    agent_id: Uuid,
    agent_timezone: &str,
    admin_timezone: &str,
    heartbeat_users: &[(u32, u32)], // (local_uid, active_seconds_since_last)
) -> Result<Vec<RemainingEntry>> {
    calculate_at(pool, agent_id, agent_timezone, admin_timezone, heartbeat_users, Utc::now()).await
}

pub(crate) async fn calculate_at(
    pool: &DbPool,
    agent_id: Uuid,
    agent_timezone: &str,
    admin_timezone: &str,
    heartbeat_users: &[(u32, u32)],
    now: DateTime<Utc>,
) -> Result<Vec<RemainingEntry>> {
    let tz: chrono_tz::Tz = agent_timezone.parse().unwrap_or(chrono_tz::UTC);
    let today_str = now.with_timezone(&tz).date_naive().to_string();

    let mut entries = Vec::new();

    for (local_uid, active_secs) in heartbeat_users {
        let Some(au) = db::get_agent_user(pool, agent_id, *local_uid).await? else {
            continue;
        };
        let Some(profile_id) = au.profile_id else {
            // Unmanaged user — always allow.
            entries.push(RemainingEntry {
                local_uid: *local_uid,
                remaining_minutes: 1440,
                limit_today_minutes: None,
                used_today_minutes: 0,
                adjustments_today_minutes: 0,
                current_window_ends_at: None,
                next_window_starts_at: None,
                enforce: EnforceAction::Allow,
                group_usage_elsewhere: Vec::new(),
                pass_remaining_seconds: None,
                time_request: None,
            });
            continue;
        };

        // 1. Persist new active seconds; what a parent pass covers is noted as
        // such and doesn't count against the day.
        if *active_secs > 0 {
            db::add_usage_seconds(pool, au.id, &today_str, *active_secs as i64).await?;
            extra::use_pass(pool, profile_id, au.id, &today_str, *active_secs as i64).await?;
        }

        // 2. The child's day: limit, extra time, allowed hours, lock and pass.
        let day = extra::Day::load(pool, profile_id, tz, admin_timezone, now).await?;
        let (normal_remaining, locked) = day.normal();

        // Group time on the profile's other computers (the agent adds its own).
        let group_usage_elsewhere = crate::app_usage::group_usage_elsewhere(pool, profile_id, agent_id, &today_str).await?;

        // 3. A running pass lifts everything; what is left is the pass plus
        // whatever the normal rules allow after it.
        let pass = day.pass_remaining_seconds;
        let remaining = if pass > 0 {
            let after = if locked { 0 } else { normal_remaining };
            (((pass + 59) / 60) as i32 + after).min(1440)
        } else {
            normal_remaining
        };

        let enforce = if pass <= 0 && locked {
            EnforceAction::Lock
        } else if db::get_enforcement_settings(pool, profile_id).await?.warning_thresholds.iter().any(|&t| remaining <= t) {
            EnforceAction::Warn
        } else {
            EnforceAction::Allow
        };

        // A parent's lock and a pass have no window to speak of.
        let hours_apply = pass <= 0 && day.parent_lock.is_none();

        entries.push(RemainingEntry {
            local_uid: *local_uid,
            remaining_minutes: remaining,
            limit_today_minutes: day.limit_minutes.map(|l| l as u32),
            used_today_minutes: day.used_minutes as u32,
            adjustments_today_minutes: day.adjustments_minutes,
            current_window_ends_at: hours_apply.then(|| day.open_until().map(|t| day.time_of(t))).flatten(),
            next_window_starts_at: hours_apply.then(|| day.next_start().map(|t| day.time_of(t))).flatten(),
            enforce,
            group_usage_elsewhere,
            pass_remaining_seconds: (pass > 0).then_some(pass as u64),
            time_request: extra::request_state(pool, profile_id, &today_str).await?,
        });
    }

    Ok(entries)
}

pub async fn build_config_push(pool: &DbPool, agent_id: Uuid, config_version: i64) -> Result<ConfigPush> {
    let agent_users = db::list_agent_users(pool, agent_id).await?;
    let mut user_configs = Vec::new();
    // "today" is the day on the child's computer, not the server's
    let tz: chrono_tz::Tz = match db::get_agent_by_id(pool, agent_id).await? {
        Some(a) => a.timezone.parse().unwrap_or(chrono_tz::UTC),
        None => chrono_tz::UTC,
    };
    let admin_tz = db::get_timezone(pool).await?;

    for au in &agent_users {
        if au.status != "managed" {
            continue;
        }
        let Some(profile_id) = au.profile_id else { continue; };

        let schedules = db::get_schedules(pool, profile_id)
            .await?
            .into_iter()
            .map(|s| ModelSchedule {
                day_of_week: s.day_of_week,
                start_time: db::parse_time(&s.start_time)
                    .unwrap_or(NaiveTime::from_hms_opt(0, 0, 0).unwrap()),
                end_time: db::parse_time(&s.end_time)
                    .unwrap_or(NaiveTime::from_hms_opt(23, 59, 0).unwrap()),
            })
            .collect();

        let daily_limits = db::get_daily_limits(pool, profile_id)
            .await?
            .into_iter()
            .map(|l| ModelDailyLimit {
                day_of_week: l.day_of_week,
                allowed_minutes: l.allowed_minutes as u32,
            })
            .collect();

        let enforcement = db::get_enforcement_settings(pool, profile_id).await?;
        let day = extra::Day::load(pool, profile_id, tz, &admin_tz, Utc::now()).await?;
        let today = day.date.clone();
        let today_adj = db::sum_adjustments_for_date(pool, profile_id, &today).await?;
        let adjustment_message =
            db::latest_adjustment_reason_for_date(pool, profile_id, &today).await?;
        let language = db::get_profile(pool, profile_id)
            .await?
            .map(|p| p.language)
            .unwrap_or_else(|| "en".to_string());
        let blocked_domains = db::get_enabled_blocked_domains(pool, profile_id).await?;
        let groups = crate::app_groups::list_groups(pool, profile_id).await?;
        let group_limits = crate::app_groups::limits(pool, &profile_id.to_string()).await?;
        let group_adjustments = crate::app_groups::adjustments(pool, &profile_id.to_string(), &today).await?;
        let app_groups = groups
            .iter()
            .map(|g| common::models::AppGroupConfig {
                id: g.id.clone(),
                name: g.name.clone(),
                builtin: g.builtin.clone(),
                rules: g.rules(),
                daily_limits: group_limits
                    .get(&g.id)
                    .into_iter()
                    .flatten()
                    .map(|&(day_of_week, mins)| ModelDailyLimit { day_of_week, allowed_minutes: mins as u32 })
                    .collect(),
                adjustment_today: group_adjustments.get(&g.id).copied().unwrap_or(0),
                no_approval: crate::app_groups::no_approval(g.builtin.as_deref()),
            })
            .collect();

        user_configs.push(UserConfig {
            local_uid: au.local_uid as u32,
            profile_id,
            status: UserStatus::Managed,
            schedules,
            daily_limits,
            adjustments_today: today_adj,
            adjustment_message,
            lockout_grace_minutes: enforcement.lockout_grace_minutes as u32,
            preserve_tasks_on_lock: enforcement.preserve_tasks_on_lock,
            warnings: enforcement.warnings.clone(),
            warning_thresholds_minutes: enforcement
                .warning_thresholds
                .iter()
                .map(|&t| t as u32)
                .collect(),
            language,
            blocked_domains,
            app_groups,
            app_approval: crate::app_approvals::config(pool, profile_id).await?,
            parent_lock: db::active_parent_lock(pool, profile_id, chrono::Utc::now().timestamp()).await?,
            extra_windows: day.extensions.iter().map(|(_, s)| *s).filter(|s| s.end > day.now).collect(),
        });
    }

    Ok(ConfigPush { config_version, users: user_configs })
}

// ── helpers ───────────────────────────────────────────────────────────────────

/// Unix seconds of the next midnight in `tz` (an IANA name; UTC if unknown) —
/// when a parent's "lock for today" (#28) ends by itself. If that midnight does
/// not exist (a DST jump at 00:00), the first moment after it.
pub fn next_midnight_ts(tz: &str) -> i64 {
    let tz: chrono_tz::Tz = tz.parse().unwrap_or(chrono_tz::UTC);
    let now = chrono::Utc::now().with_timezone(&tz);
    let next_day = now.date_naive().succ_opt().unwrap_or(now.date_naive());
    (0..=3)
        .find_map(|h| tz.from_local_datetime(&next_day.and_hms_opt(h, 0, 0)?).earliest())
        .map(|t| t.timestamp())
        .unwrap_or(now.timestamp() + 86_400)
}

pub(crate) fn schedule_time_in_agent_tz(naive: NaiveTime, admin_tz: &str, agent_tz: &str) -> NaiveTime {
    if admin_tz == agent_tz {
        return naive;
    }
    let a_tz: chrono_tz::Tz = admin_tz.parse().unwrap_or(chrono_tz::UTC);
    let b_tz: chrono_tz::Tz = agent_tz.parse().unwrap_or(chrono_tz::UTC);
    let today = chrono::Utc::now().date_naive();
    let dt_in_admin = a_tz.from_local_datetime(&today.and_time(naive)).single();
    match dt_in_admin {
        Some(dt) => dt.with_timezone(&b_tz).time(),
        None => naive, // ambiguous time (DST gap) — use as-is
    }
}

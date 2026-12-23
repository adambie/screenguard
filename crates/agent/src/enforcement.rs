use anyhow::Result;
use chrono::{Datelike, Local, NaiveTime};
use common::models::EnforceAction;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use tokio::sync::Mutex;

use crate::db::Db;

pub async fn evaluate_enforcement(
    uid: u32,
    db: &Arc<Mutex<Db>>,
    online: bool,
) -> Result<EnforceAction> {
    let db = db.lock().await;

    if online {
        if let Some(remaining) = db.get_server_remaining(uid)? {
            return Ok(match remaining.enforce.as_str() {
                "warn" => EnforceAction::Warn,
                "lock" => EnforceAction::Lock,
                _ => EnforceAction::Allow,
            });
        }
        // Server hasn't sent remaining yet — allow (benefit of the doubt on startup).
        return Ok(EnforceAction::Allow);
    }

    // Offline: calculate locally.
    offline_evaluate(uid, &db)
}

fn offline_evaluate(uid: u32, db: &Db) -> Result<EnforceAction> {
    let now = Local::now();
    let today = now.date_naive();
    let weekday = today.weekday().num_days_from_monday() as u8;

    // 0. A parent's lock (#28) wins over time and schedules — and a "for today"
    // lock ends by itself at its `until`, even while offline.
    if db.get_cached_enforcement(uid)?.parent_locked_now() {
        tracing::info!("uid={uid}: locked by a parent (offline evaluation)");
        return Ok(EnforceAction::Lock);
    }

    // 1. Check schedule windows.
    let schedules = db.get_cached_schedules(uid)?;
    let (in_window, window_remaining_minutes) = if schedules.is_empty() {
        (true, i32::MAX)
    } else {
        let current_time = now.time();
        let matching = schedules.iter().find(|s| {
            s.day_of_week == weekday
                && parse_time(&s.start_time)
                    .zip(parse_time(&s.end_time))
                    .map(|(start, end)| current_time >= start && current_time <= end)
                    .unwrap_or(false)
        });
        match matching {
            None => (false, 0),
            Some(s) => {
                let end = parse_time(&s.end_time).unwrap_or(NaiveTime::from_hms_opt(23, 59, 0).unwrap());
                let secs = (end - current_time).num_seconds().max(0);
                (true, (secs / 60) as i32)
            }
        }
    };

    if !in_window {
        tracing::info!("uid={uid}: outside allowed schedule window (offline evaluation)");
        return Ok(EnforceAction::Lock);
    }

    // 2. Check daily limit.
    let limits = db.get_cached_daily_limits(uid)?;
    let today_str = today.to_string();
    let time_remaining_minutes = if let Some(limit) = limits.iter().find(|l| l.day_of_week == weekday) {
        let used_secs = db.get_usage_seconds(uid, &today_str)?;
        let adjustment = db.get_cached_adjustment(uid, &today_str)?;
        let used_minutes = (used_secs / 60) as i32;
        limit.allowed_minutes as i32 + adjustment - used_minutes
    } else {
        i32::MAX // no limit for this day
    };

    // 3. Effective remaining.
    let remaining = time_remaining_minutes.min(window_remaining_minutes);

    if remaining <= 0 {
        tracing::info!("uid={uid}: daily time limit reached (offline evaluation)");
        return Ok(EnforceAction::Lock);
    }

    // 4. Warning thresholds — warn if remaining is at or below any configured threshold.
    let enforcement = db.get_cached_enforcement(uid)?;
    if enforcement.warning_thresholds.iter().any(|&t| remaining <= t as i32) {
        return Ok(EnforceAction::Warn);
    }

    Ok(EnforceAction::Allow)
}

fn parse_time(s: &str) -> Option<NaiveTime> {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() < 2 {
        return None;
    }
    let h: u32 = parts[0].parse().ok()?;
    let m: u32 = parts[1].parse().ok()?;
    NaiveTime::from_hms_opt(h, m, 0)
}

#[derive(Debug, PartialEq, Eq)]
enum LockBehavior {
    TerminateAfterGrace,
    PreserveAndRelock,
}

fn lock_behavior(preserve_tasks_on_lock: bool) -> LockBehavior {
    if preserve_tasks_on_lock {
        LockBehavior::PreserveAndRelock
    } else {
        LockBehavior::TerminateAfterGrace
    }
}

/// Whether to show the "screen locks in 4 seconds" courtesy notification
/// before actually locking the session.
///
/// Skipped when the admin has configured a zero grace period: that setting
/// is documented as "immediate logout" and signals no leniency at all, so
/// the unconditional 4s notify-then-wait window would otherwise hand back
/// exactly the few seconds of unrestricted access a zero grace period was
/// meant to prevent (#19).
fn should_warn_before_lock(grace_minutes: u32) -> bool {
    grace_minutes > 0
}

/// Execute a lock for a UID, preserving or terminating the session according to cached config.
///
/// The latest lock flow started for each user. A lifted lock leaves its grace timer
/// sleeping; if the user is locked again before it wakes, only the newer flow may end
/// the session.
static LATEST_LOCK_FLOW: std::sync::Mutex<BTreeMap<u32, u64>> = std::sync::Mutex::new(BTreeMap::new());

fn start_lock_flow(uid: u32) -> u64 {
    let mut flows = LATEST_LOCK_FLOW.lock().expect("not poisoned");
    let flow = flows.entry(uid).or_default();
    *flow += 1;
    *flow
}

/// What a lock flow does when its grace period is over.
#[derive(Debug, PartialEq)]
enum AfterGrace {
    /// The user was locked again since: the newer flow owns the lock now.
    Superseded,
    /// The lock was lifted in the meantime.
    Lifted,
    Terminate,
}

fn after_grace(uid: u32, flow: u64, armed: bool) -> AfterGrace {
    if LATEST_LOCK_FLOW.lock().expect("not poisoned").get(&uid) != Some(&flow) {
        AfterGrace::Superseded
    } else if armed {
        AfterGrace::Terminate
    } else {
        AfterGrace::Lifted
    }
}

/// `locked_uids` is the same set the caller inserted `uid` into to arm this lock. It is
/// re-checked after the grace-period sleep: if the block was lifted in the meantime (admin
/// granted time, schedule window opened, midnight usage reset, preserve re-enabled, ...) the
/// heartbeat/RemainingUpdate handler already removed `uid` from it, and this call must not
/// blindly kill a session the user is now legitimately using just because one still exists.
pub async fn execute_lock(
    uid: u32,
    db: &Arc<Mutex<Db>>,
    locked_uids: &Arc<Mutex<HashSet<u32>>>,
) -> Result<bool> {
    let flow = start_lock_flow(uid);
    let (session_ids, grace_minutes, language, preserve_tasks, parent_locked) = {
        let db = db.lock().await;
        let sessions = db.get_all_session_ids(uid)?;
        let enforcement = db.get_cached_enforcement(uid)?;
        let parent_locked = enforcement.parent_locked_now();
        (sessions, enforcement.lockout_grace_minutes, enforcement.language, enforcement.preserve_tasks_on_lock, parent_locked)
    };
    // A parent's lock (#28) is a pause, not "time is up": the session is never
    // ended, whatever "keep apps and tasks running" says.
    let preserve_tasks = preserve_tasks || parent_locked;

    if session_ids.is_empty() {
        return Ok(true);
    }

    // Final warning before the screen locks.
    if should_warn_before_lock(grace_minutes) {
        let title = if parent_locked {
            crate::i18n::notif_parent_lock_title(&language)
        } else {
            crate::i18n::notif_lock_title(&language)
        };
        // critical (#48), and in place of the last warning so it isn't queued behind it
        crate::dbus::send_time_notice(
            uid,
            crate::dbus::TIME_CHANNEL,
            title,
            crate::i18n::notif_lock_body(&language),
            crate::dbus::warning_style(0),
        ).await;
        tokio::time::sleep(std::time::Duration::from_secs(4)).await;
    }

    tracing::info!("Locking sessions for uid={uid}: {:?}", session_ids);
    crate::dbus::lock_sessions(&session_ids).await?;

    if lock_behavior(preserve_tasks) == LockBehavior::PreserveAndRelock {
        if parent_locked {
            tracing::info!("Locked by a parent: keeping sessions of uid={uid} running until unlocked");
        } else {
            tracing::info!("Keeping sessions running while uid={uid} remains locked");
        }
        return Ok(false);
    }

    // Wait grace period, then terminate any still-active sessions — but only if the
    // block is still in effect.
    tokio::time::sleep(std::time::Duration::from_secs(grace_minutes as u64 * 60)).await;

    let armed = locked_uids.lock().await.contains(&uid);
    match after_grace(uid, flow, armed) {
        // `false`: the caller must not forget the newer flow's lock.
        AfterGrace::Superseded => {
            tracing::info!("uid={uid}: grace period elapsed but a newer lock is running — leaving it to that one");
            return Ok(false);
        }
        AfterGrace::Lifted => {
            tracing::info!(
                "uid={uid}: grace period elapsed but enforcement was lifted in the meantime \
                 — not terminating"
            );
            return Ok(true);
        }
        AfterGrace::Terminate => {}
    }

    let still_active = {
        let db = db.lock().await;
        db.get_all_session_ids(uid)?
    };

    if !still_active.is_empty() {
        tracing::warn!("Sessions still active after grace period for uid={uid}, terminating");
        crate::dbus::terminate_sessions(&still_active).await?;
    }

    Ok(true)
}

#[cfg(test)]
mod parent_lock_tests {
    use super::offline_evaluate;
    use crate::db::Db;
    use common::models::{EnforceAction, ParentLock, UserConfig, UserStatus};

    fn cfg(lock: Option<ParentLock>) -> UserConfig {
        UserConfig {
            local_uid: 1000,
            profile_id: uuid::Uuid::new_v4(),
            status: UserStatus::Managed,
            schedules: Vec::new(),
            daily_limits: Vec::new(), // no limit: time alone would allow
            adjustments_today: 0,
            adjustment_message: None,
            lockout_grace_minutes: 5,
            preserve_tasks_on_lock: false,
            warning_thresholds_minutes: vec![15, 5, 1],
            language: "en".to_string(),
            blocked_domains: Vec::new(),
            app_groups: Vec::new(),
            app_approval: None,
            parent_lock: lock,
        }
    }

    // #28: offline, a parent's lock locks even with time to spare, and a lock
    // "for today" lets go by itself once its end has passed.
    #[test]
    fn offline_parent_lock_locks_and_expires() {
        let db = Db::open(Some(":memory:")).unwrap();
        let now = chrono::Utc::now().timestamp();
        for (lock, expected) in [
            (None, EnforceAction::Allow),
            (Some(ParentLock { until: None }), EnforceAction::Lock),
            (Some(ParentLock { until: Some(now + 600) }), EnforceAction::Lock),
            (Some(ParentLock { until: Some(now - 1) }), EnforceAction::Allow),
        ] {
            db.apply_config_push(&[cfg(lock)]).unwrap();
            assert_eq!(offline_evaluate(1000, &db).unwrap(), expected, "{lock:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{after_grace, lock_behavior, should_warn_before_lock, start_lock_flow, AfterGrace, LockBehavior};

    // Time runs out, the parent gives a few minutes, they run out too: the first
    // lock's timer must not cut the second grace period short.
    #[test]
    fn only_the_newest_lock_may_end_the_session() {
        let (uid, other) = (42_001, 42_002);
        let first = start_lock_flow(uid);
        assert_eq!(after_grace(uid, first, true), AfterGrace::Terminate);
        assert_eq!(after_grace(uid, first, false), AfterGrace::Lifted);
        let unrelated = start_lock_flow(other);
        let second = start_lock_flow(uid);
        assert_eq!(after_grace(uid, first, true), AfterGrace::Superseded);
        assert_eq!(after_grace(uid, second, true), AfterGrace::Terminate);
        assert_eq!(after_grace(other, unrelated, true), AfterGrace::Terminate);
    }

    #[test]
    fn preserve_off_terminates_after_grace() {
        assert_eq!(lock_behavior(false), LockBehavior::TerminateAfterGrace);
    }

    #[test]
    fn preserve_on_keeps_session_armed_for_relocking() {
        assert_eq!(lock_behavior(true), LockBehavior::PreserveAndRelock);
    }

    // Regression test for #19: a zero grace period must skip the unconditional
    // 4s "screen locks in 4 seconds" notification too, not just the
    // post-lock termination wait — otherwise "immediate logout" still hands
    // back a few seconds of unrestricted access.
    #[test]
    fn zero_grace_skips_the_pre_lock_warning() {
        assert!(!should_warn_before_lock(0));
    }

    #[test]
    fn positive_grace_still_shows_the_pre_lock_warning() {
        assert!(should_warn_before_lock(1));
        assert!(should_warn_before_lock(5));
    }
}

/// Midnight handler: called when the calendar date changes.
/// Resets daily usage and locks any sessions that fall outside the new day's schedule.
pub async fn handle_midnight(
    db: &Arc<Mutex<Db>>,
    locked_uids: &Arc<Mutex<HashSet<u32>>>,
) -> Result<()> {
    let yesterday = (Local::now() - chrono::Duration::days(1)).date_naive();
    let uids = {
        let db = db.lock().await;
        db.get_managed_uids()?
    };

    for uid in &uids {
        let db_guard = db.lock().await;
        let _ = db_guard.reset_usage_for_date(*uid, &yesterday);
    }
    tracing::info!("Midnight: reset daily usage counters for {} users", uids.len());

    // Lock any sessions that fall outside the new day's allowed schedule window.
    for uid in uids {
        let action = evaluate_enforcement(uid, db, false).await?;
        if action == EnforceAction::Lock {
            let is_new = locked_uids.lock().await.insert(uid);
            if is_new {
                tracing::info!("Midnight: locking uid={uid} (outside schedule for new day)");
                let db = db.clone();
                let locked_uids = locked_uids.clone();
                tokio::spawn(async move {
                    let rearm = match execute_lock(uid, &db, &locked_uids).await {
                        Ok(rearm) => rearm,
                        Err(e) => {
                            tracing::error!("Midnight lock failed for uid={uid}: {e}");
                            true
                        }
                    };
                    if rearm {
                        locked_uids.lock().await.remove(&uid);
                    }
                });
            }
        }
    }

    Ok(())
}

use anyhow::Result;
use chrono::{Datelike, Local, NaiveTime};
use common::models::EnforceAction;
use common::windows::{local_timestamp, TimeSpan};
use std::collections::{BTreeMap, BTreeSet, HashSet};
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

    // A parent pass (#43) lifts everything, a parent's lock included.
    let today_str = today.to_string();
    if db.pass_remaining(uid, &today_str)? > 0 {
        return Ok(EnforceAction::Allow);
    }

    // 0. A parent's lock (#28) wins over time and schedules — and a "for today"
    // lock ends by itself at its `until`, even while offline.
    if db.get_cached_enforcement(uid)?.parent_locked_now() {
        tracing::info!("uid={uid}: locked by a parent (offline evaluation)");
        return Ok(EnforceAction::Lock);
    }

    // 1. Check schedule windows, with the hours a parent added today.
    let schedules = db.get_cached_schedules(uid)?;
    let window_remaining_minutes = if schedules.is_empty() {
        i32::MAX
    } else {
        let mut spans: Vec<TimeSpan> = schedules
            .iter()
            .filter(|s| s.day_of_week == weekday)
            .filter_map(|s| {
                Some(TimeSpan {
                    start: local_timestamp(today, parse_time(&s.start_time)?),
                    end: local_timestamp(today, parse_time(&s.end_time)?),
                })
            })
            .collect();
        spans.extend(db.get_extra_windows(uid)?);
        let Some(end) = common::windows::open_until(&spans, now.timestamp()) else {
            tracing::info!("uid={uid}: outside allowed schedule window (offline evaluation)");
            return Ok(EnforceAction::Lock);
        };
        ((end - now.timestamp()) / 60) as i32
    };

    // 2. Check daily limit.
    let limits = db.get_cached_daily_limits(uid)?;
    let time_remaining_minutes = if let Some(limit) = limits.iter().find(|l| l.day_of_week == weekday) {
        // time under a pass doesn't count against the day
        let used_secs = db.counted_usage_seconds(uid, &today_str)?;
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

/// What locking a user comes to.
#[derive(Debug, PartialEq)]
enum LockPlan {
    Lock,
    /// No password: a locked screen opens with one click, or (GNOME) never
    /// locks at all, so the session is ended after this long instead. A
    /// parent's lock and "keep apps running" can't be honoured either.
    SignOut { after: std::time::Duration },
}

/// How long a user without a password gets when they log straight back in
/// after being signed out: they had the full grace period already.
const REPEAT_SIGN_OUT: std::time::Duration = std::time::Duration::from_secs(30);

fn lock_plan(passwordless: bool, signed_out_before: bool, grace_minutes: u32) -> LockPlan {
    if !passwordless {
        return LockPlan::Lock;
    }
    let grace = std::time::Duration::from_secs(grace_minutes as u64 * 60);
    LockPlan::SignOut { after: if signed_out_before { grace.min(REPEAT_SIGN_OUT) } else { grace } }
}

/// How long the sign-out warning waits for other notices of the same moment.
const NOTICE_SETTLE: std::time::Duration = std::time::Duration::from_secs(3);

/// Users without a password who were signed out and are not allowed again yet.
static SIGNED_OUT: std::sync::Mutex<BTreeSet<u32>> = std::sync::Mutex::new(BTreeSet::new());

/// The user may use the computer again: the next sign-out gets the full grace period.
pub fn forget_sign_out(uid: u32) {
    SIGNED_OUT.lock().expect("not poisoned").remove(&uid);
}

/// Locks the sessions again, for someone who got past the lock screen. Not for
/// a user without a password: they are on their way to being signed out, and
/// need the screen to save their work.
pub async fn relock(uid: u32, db: &Arc<Mutex<Db>>) -> Result<()> {
    if crate::users::is_passwordless(uid) {
        return Ok(());
    }
    let session_ids = db.lock().await.get_all_session_ids(uid)?;
    if !session_ids.is_empty() {
        crate::dbus::lock_sessions(&session_ids).await?;
    }
    Ok(())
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

/// Where a lock flow stands after it has slept (the warning before locking, the
/// grace period before ending the session).
#[derive(Debug, PartialEq)]
enum LockFlow {
    /// The user was locked again since: the newer flow owns the lock now.
    Superseded,
    /// The lock was lifted in the meantime.
    Lifted,
    Current,
}

fn lock_flow_state(uid: u32, flow: u64, armed: bool) -> LockFlow {
    if LATEST_LOCK_FLOW.lock().expect("not poisoned").get(&uid) != Some(&flow) {
        LockFlow::Superseded
    } else if armed {
        LockFlow::Current
    } else {
        LockFlow::Lifted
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

    let signed_out_before = SIGNED_OUT.lock().expect("not poisoned").contains(&uid);
    if let LockPlan::SignOut { after } = lock_plan(crate::users::is_passwordless(uid), signed_out_before, grace_minutes) {
        return sign_out(uid, db, locked_uids, flow, after, &language, parent_locked).await;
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
        // Unlock, extra time or a pass during the warning: don't lock after all,
        // nothing would unlock the screen again.
        let armed = locked_uids.lock().await.contains(&uid);
        match lock_flow_state(uid, flow, armed) {
            LockFlow::Superseded => return Ok(false),
            LockFlow::Lifted => {
                tracing::info!("uid={uid}: lock lifted during the warning — not locking");
                return Ok(true);
            }
            LockFlow::Current => {}
        }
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
    match lock_flow_state(uid, flow, armed) {
        // `false`: the caller must not forget the newer flow's lock.
        LockFlow::Superseded => {
            tracing::info!("uid={uid}: grace period elapsed but a newer lock is running — leaving it to that one");
            return Ok(false);
        }
        LockFlow::Lifted => {
            tracing::info!(
                "uid={uid}: grace period elapsed but enforcement was lifted in the meantime \
                 — not terminating"
            );
            return Ok(true);
        }
        LockFlow::Current => {}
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

/// `execute_lock` for a user without a password: say so, wait, end the sessions.
async fn sign_out(
    uid: u32,
    db: &Arc<Mutex<Db>>,
    locked_uids: &Arc<Mutex<HashSet<u32>>>,
    flow: u64,
    after: std::time::Duration,
    language: &str,
    parent_locked: bool,
) -> Result<bool> {
    tracing::info!("uid={uid} has no password: signing out in {}s instead of locking", after.as_secs());
    if !after.is_zero() {
        // Whatever caused this (less time, a parent's lock) announces itself now,
        // in the same notification slot: come after it, or this warning is replaced.
        let settle = after.min(NOTICE_SETTLE);
        tokio::time::sleep(settle).await;
        if lock_flow_state(uid, flow, locked_uids.lock().await.contains(&uid)) == LockFlow::Current {
            let title = if parent_locked {
                crate::i18n::notif_parent_lock_title(language)
            } else {
                crate::i18n::notif_lock_title(language)
            };
            crate::dbus::send_time_notice(
                uid,
                crate::dbus::TIME_CHANNEL,
                title,
                &crate::i18n::notif_sign_out_body(language, after.as_secs()),
                crate::dbus::warning_style(0),
            ).await;
        }
        tokio::time::sleep(after - settle).await;
    }

    let armed = locked_uids.lock().await.contains(&uid);
    match lock_flow_state(uid, flow, armed) {
        LockFlow::Superseded => return Ok(false),
        LockFlow::Lifted => {
            tracing::info!("uid={uid}: enforcement was lifted in the meantime — not signing out");
            return Ok(true);
        }
        LockFlow::Current => {}
    }

    let sessions = db.lock().await.get_all_session_ids(uid)?;
    if !sessions.is_empty() {
        crate::dbus::terminate_sessions(&sessions).await?;
        SIGNED_OUT.lock().expect("not poisoned").insert(uid);
    }
    Ok(true)
}

/// A managed child with no limits of any kind, for tests.
#[cfg(test)]
pub(crate) fn test_config(uid: u32) -> common::models::UserConfig {
    common::models::UserConfig {
        local_uid: uid,
        profile_id: uuid::Uuid::new_v4(),
        status: common::models::UserStatus::Managed,
        schedules: Vec::new(),
        daily_limits: Vec::new(),
        adjustments_today: 0,
        adjustment_message: None,
        lockout_grace_minutes: 5,
        preserve_tasks_on_lock: false,
        warning_thresholds_minutes: vec![15, 5, 1],
        language: "en".to_string(),
        blocked_domains: Vec::new(),
        app_groups: Vec::new(),
        app_approval: None,
        parent_lock: None,
        extra_windows: Vec::new(),
    }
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
            extra_windows: Vec::new(),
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
    use super::{lock_behavior, lock_flow_state, lock_plan, should_warn_before_lock, start_lock_flow, LockBehavior, LockFlow, LockPlan};
    use std::time::Duration;

    // #40: a lock screen stops nobody who has no password.
    #[test]
    fn a_passwordless_user_is_signed_out_and_sooner_the_second_time() {
        assert_eq!(lock_plan(false, false, 5), LockPlan::Lock);
        assert_eq!(lock_plan(false, true, 5), LockPlan::Lock);
        assert_eq!(lock_plan(true, false, 5), LockPlan::SignOut { after: Duration::from_secs(300) });
        assert_eq!(lock_plan(true, true, 5), LockPlan::SignOut { after: Duration::from_secs(30) });
        // "immediate logout" stays immediate
        assert_eq!(lock_plan(true, false, 0), LockPlan::SignOut { after: Duration::ZERO });
        assert_eq!(lock_plan(true, true, 0), LockPlan::SignOut { after: Duration::ZERO });
    }

    // Time runs out, the parent gives a few minutes, they run out too: the first
    // lock's timer must not cut the second grace period short.
    #[test]
    fn only_the_newest_lock_may_end_the_session() {
        let (uid, other) = (42_001, 42_002);
        let first = start_lock_flow(uid);
        assert_eq!(lock_flow_state(uid, first, true), LockFlow::Current);
        assert_eq!(lock_flow_state(uid, first, false), LockFlow::Lifted);
        let unrelated = start_lock_flow(other);
        let second = start_lock_flow(uid);
        assert_eq!(lock_flow_state(uid, first, true), LockFlow::Superseded);
        assert_eq!(lock_flow_state(uid, second, true), LockFlow::Current);
        assert_eq!(lock_flow_state(other, unrelated, true), LockFlow::Current);
    }

    #[test]
    fn preserve_off_terminates_lock_flow_state() {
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
    SIGNED_OUT.lock().expect("not poisoned").clear();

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

#[cfg(test)]
mod extra_time_tests {
    use super::{offline_evaluate, test_config};
    use crate::db::Db;
    use chrono::{Datelike, Local, NaiveTime};
    use common::models::{DailyLimit, EnforceAction, ParentLock, Schedule, UserConfig};
    use common::windows::TimeSpan;

    fn today() -> String {
        Local::now().date_naive().to_string()
    }

    /// Two minutes a day, and three of them used.
    fn over_the_limit() -> (Db, UserConfig) {
        let db = Db::open(Some(":memory:")).unwrap();
        let mut cfg = test_config(1000);
        cfg.daily_limits = (0..7).map(|d| DailyLimit { day_of_week: d, allowed_minutes: 2 }).collect();
        db.apply_config_push(std::slice::from_ref(&cfg)).unwrap();
        db.add_usage_seconds(1000, &today(), 180).unwrap();
        (db, cfg)
    }

    #[test]
    fn a_pass_holds_offline_until_it_is_used_up() {
        let (db, mut cfg) = over_the_limit();
        cfg.parent_lock = Some(ParentLock { until: None });
        db.apply_config_push(&[cfg]).unwrap();
        assert_eq!(offline_evaluate(1000, &db).unwrap(), EnforceAction::Lock);
        db.set_pass(1000, &today(), Some(20)).unwrap();
        assert_eq!(offline_evaluate(1000, &db).unwrap(), EnforceAction::Allow);
        db.add_usage_seconds(1000, &today(), 15).unwrap();
        db.use_pass(1000, &today(), 15).unwrap();
        assert_eq!(offline_evaluate(1000, &db).unwrap(), EnforceAction::Allow);
        db.add_usage_seconds(1000, &today(), 15).unwrap();
        db.use_pass(1000, &today(), 15).unwrap();
        assert_eq!(offline_evaluate(1000, &db).unwrap(), EnforceAction::Lock);
        // only the pass's 20 s are left out of the day
        assert_eq!(db.pass_used(1000, &today()).unwrap(), 20);
        assert_eq!(db.counted_usage_seconds(1000, &today()).unwrap(), 190);
    }

    #[test]
    fn a_pass_from_another_day_is_over() {
        let (db, _) = over_the_limit();
        db.set_pass(1000, "2000-01-01", Some(600)).unwrap();
        assert_eq!(db.pass_remaining(1000, &today()).unwrap(), 0);
        assert_eq!(offline_evaluate(1000, &db).unwrap(), EnforceAction::Lock);
    }

    #[test]
    fn hours_added_by_a_parent_hold_offline() {
        let db = Db::open(Some(":memory:")).unwrap();
        let mut cfg = test_config(1000);
        // a window that is certainly over, or not yet begun, whenever this runs
        let weekday = Local::now().weekday().num_days_from_monday() as u8;
        let minute = NaiveTime::from_hms_opt(0, 1, 0).unwrap();
        cfg.schedules = vec![Schedule { day_of_week: weekday, start_time: NaiveTime::MIN, end_time: minute }];
        let now = chrono::Utc::now().timestamp();
        if Local::now().time() < minute {
            return; // inside the window in the first minute of a day
        }
        db.apply_config_push(std::slice::from_ref(&cfg)).unwrap();
        assert_eq!(offline_evaluate(1000, &db).unwrap(), EnforceAction::Lock);
        cfg.extra_windows = vec![TimeSpan { start: now - 60, end: now + 3600 }];
        db.apply_config_push(std::slice::from_ref(&cfg)).unwrap();
        assert_eq!(offline_evaluate(1000, &db).unwrap(), EnforceAction::Allow);
        cfg.extra_windows = vec![TimeSpan { start: now - 3600, end: now - 60 }];
        db.apply_config_push(&[cfg]).unwrap();
        assert_eq!(offline_evaluate(1000, &db).unwrap(), EnforceAction::Lock);
    }
}

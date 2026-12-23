//! Extra time, parent passes and children's requests for more time (#23, #43).
//!
//! Everything here belongs to one day: the child's, in their computer's
//! timezone. Midnight ends a pass, an extension of the allowed hours and an
//! unanswered request.

use anyhow::{bail, Result};
use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use common::models::{ParentLock, TimeRequestState};
use common::windows::{self, TimeSpan};
use serde::Serialize;
use sqlx::Row;
use uuid::Uuid;

use crate::db::{self, DbPool};

/// The most one pass or one request can ask for.
pub const MAX_REQUEST_MINUTES: u32 = 240;

fn parse_tz(tz: &str) -> Tz {
    tz.parse().unwrap_or(chrono_tz::UTC)
}

/// The child's timezone: that of their computer seen last, else the admin's.
pub async fn child_timezone(pool: &DbPool, profile_id: Uuid) -> Result<Tz> {
    let tz: Option<String> = sqlx::query_scalar(
        "SELECT a.timezone FROM agents a JOIN agent_users au ON au.agent_id = a.id
         WHERE au.profile_id = $1 AND au.status = 'managed'
         ORDER BY COALESCE(a.last_seen_at, 0) DESC, a.id LIMIT 1",
    )
    .bind(profile_id.to_string())
    .fetch_optional(pool)
    .await?;
    Ok(parse_tz(&match tz {
        Some(tz) => tz,
        None => db::get_timezone(pool).await?,
    }))
}

fn local_date(now: DateTime<Utc>, tz: Tz) -> NaiveDate {
    now.with_timezone(&tz).date_naive()
}

fn timestamp(tz: Tz, date: NaiveDate, time: NaiveTime) -> i64 {
    let naive = date.and_time(time);
    tz.from_local_datetime(&naive)
        .earliest()
        // skipped by a clock change: an hour later
        .or_else(|| tz.from_local_datetime(&(naive + chrono::Duration::hours(1))).earliest())
        .map_or_else(|| naive.and_utc().timestamp(), |t| t.timestamp())
}

/// The first moment of the day after `date`.
fn midnight_after(tz: Tz, date: NaiveDate) -> i64 {
    timestamp(tz, date.succ_opt().unwrap_or(date), NaiveTime::MIN)
}

/// `date`'s weekly windows as spans. Schedule times are in the admin's timezone.
fn window_spans(schedules: &[db::Schedule], admin_tz: &str, tz: Tz, date: NaiveDate) -> Vec<TimeSpan> {
    let weekday = date.weekday().num_days_from_monday() as u8;
    let convert = |s: &str, fallback: NaiveTime| {
        let t = db::parse_time(s).unwrap_or(fallback);
        crate::remaining::schedule_time_in_agent_tz(t, admin_tz, tz.name())
    };
    schedules
        .iter()
        .filter(|s| s.day_of_week == weekday)
        .map(|s| TimeSpan {
            start: timestamp(tz, date, convert(&s.start_time, NaiveTime::MIN)),
            end: timestamp(tz, date, convert(&s.end_time, NaiveTime::from_hms_opt(23, 59, 0).unwrap_or(NaiveTime::MIN))),
        })
        .collect()
}

/// The span to add to today's allowed hours so that `grant` more seconds can
/// really be used: the open window ends later, a coming one gets longer, or,
/// when today's hours are over, the computer opens from now. `None` if the
/// grant fits as things are. `day_left` is the allowance left before the grant;
/// nothing passes `midnight`.
pub fn plan_extension(spans: &[TimeSpan], now: i64, day_left: i64, grant: i64, midnight: i64) -> Option<TimeSpan> {
    let spans = windows::merge(spans);
    let longer = |start: i64, end: i64| {
        let len = end - start;
        let new_end = (start + len.max(len.min(day_left) + grant)).min(midnight);
        (new_end > end).then_some(TimeSpan { start: end, end: new_end })
    };
    if let Some(end) = windows::open_until(&spans, now) {
        return longer(now, end);
    }
    let hours_started = spans.iter().any(|s| s.end <= now);
    match windows::upcoming(&spans, now) {
        // before today's first window: that window is the one that grows
        Some(next) if !hours_started => longer(next.start, next.end),
        _ => {
            let end = (now + grant).min(midnight);
            (end > now).then_some(TimeSpan { start: now, end })
        }
    }
}

/// Takes `take` seconds back from the extensions, latest first. Returns each
/// changed one with its new end, `None` when nothing is left of it.
pub fn shrink_extensions(extensions: &[(String, TimeSpan)], take: i64) -> Vec<(String, Option<i64>)> {
    let mut latest: Vec<&(String, TimeSpan)> = extensions.iter().collect();
    latest.sort_by_key(|(_, s)| std::cmp::Reverse(s.end));
    let mut left = take;
    let mut changes = Vec::new();
    for (id, span) in latest {
        if left <= 0 {
            break;
        }
        let cut = left.min(span.end - span.start);
        left -= cut;
        changes.push((id.clone(), (span.end - cut > span.start).then_some(span.end - cut)));
    }
    changes
}

async fn extensions(pool: &DbPool, profile_id: Uuid, date_start: i64, midnight: i64) -> Result<Vec<(String, TimeSpan)>> {
    let rows = sqlx::query(
        "SELECT id, start_ts, end_ts FROM window_extensions
         WHERE profile_id = $1 AND end_ts > $2 AND start_ts < $3",
    )
    .bind(profile_id.to_string())
    .bind(date_start)
    .bind(midnight)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| (r.get::<String, _>("id"), TimeSpan { start: r.get("start_ts"), end: r.get("end_ts") }))
        .collect())
}

/// Forgets today's extensions, so the weekly hours apply again.
pub async fn clear_extensions(pool: &DbPool, profile_id: Uuid) -> Result<()> {
    sqlx::query("DELETE FROM window_extensions WHERE profile_id = $1")
        .bind(profile_id.to_string())
        .execute(pool)
        .await?;
    Ok(())
}

/// Everything that decides what a child may do at `now`.
#[derive(Debug, Clone)]
pub struct Day {
    pub now: i64,
    pub date: String,
    pub tz: Tz,
    pub midnight: i64,
    pub limit_minutes: Option<i32>,
    /// Counted against the day: time under a pass is left out.
    pub used_minutes: i32,
    pub adjustments_minutes: i32,
    /// The child has allowed hours at all (on any day of the week).
    pub scheduled: bool,
    /// Today's weekly windows.
    pub windows: Vec<TimeSpan>,
    /// Allowed hours a parent added today.
    pub extensions: Vec<(String, TimeSpan)>,
    pub parent_lock: Option<ParentLock>,
    pub pass_remaining_seconds: i64,
}

impl Day {
    pub async fn load(pool: &DbPool, profile_id: Uuid, tz: Tz, admin_tz: &str, now: DateTime<Utc>) -> Result<Day> {
        let today = local_date(now, tz);
        let date = today.to_string();
        let midnight = midnight_after(tz, today);
        let weekday = today.weekday().num_days_from_monday() as u8;
        let used = db::get_used_seconds_for_profile_today(pool, profile_id, &date).await?;
        let limit_minutes = db::get_daily_limits(pool, profile_id)
            .await?
            .iter()
            .find(|l| l.day_of_week == weekday)
            .map(|l| l.allowed_minutes);
        let schedules = db::get_schedules(pool, profile_id).await?;
        Ok(Day {
            now: now.timestamp(),
            midnight,
            tz,
            limit_minutes,
            used_minutes: (used / 60) as i32,
            adjustments_minutes: db::sum_adjustments_for_date(pool, profile_id, &date).await?,
            scheduled: !schedules.is_empty(),
            windows: window_spans(&schedules, admin_tz, tz, today),
            extensions: extensions(pool, profile_id, timestamp(tz, today, NaiveTime::MIN), midnight).await?,
            parent_lock: db::active_parent_lock(pool, profile_id, now.timestamp()).await?,
            pass_remaining_seconds: pass_remaining(pool, profile_id, &date).await?,
            date,
        })
    }

    /// Today's allowed hours, extensions included.
    pub fn spans(&self) -> Vec<TimeSpan> {
        self.windows.iter().copied().chain(self.extensions.iter().map(|(_, s)| *s)).collect()
    }

    /// Minutes of today's allowance left; a day without a limit has 24 hours.
    pub fn day_remaining(&self) -> i32 {
        (self.limit_minutes.unwrap_or(1440) + self.adjustments_minutes - self.used_minutes).max(0)
    }

    /// When the current stretch of allowed hours ends (`None`: outside them, or
    /// the child has no allowed hours set).
    pub fn open_until(&self) -> Option<i64> {
        self.scheduled.then(|| windows::open_until(&self.spans(), self.now)).flatten()
    }

    pub fn next_start(&self) -> Option<i64> {
        self.scheduled.then(|| windows::upcoming(&self.spans(), self.now).map(|s| s.start)).flatten()
    }

    /// `(minutes, locked)` under the normal rules, a pass aside.
    pub fn normal(&self) -> (i32, bool) {
        if self.parent_lock.is_some() {
            // the time is untouched, just not usable
            return (self.day_remaining(), true);
        }
        let mut remaining = self.day_remaining();
        if self.scheduled {
            let Some(end) = self.open_until() else { return (0, true) };
            remaining = remaining.min(((end - self.now).max(0) / 60) as i32);
        }
        (remaining, remaining <= 0)
    }

    /// Local wall-clock time of `ts`; midnight at the end of the day reads 23:59.
    pub fn time_of(&self, ts: i64) -> NaiveTime {
        let ts = ts.min(self.midnight - 60);
        self.tz.timestamp_opt(ts, 0).single().map_or(NaiveTime::MIN, |t| t.time())
    }
}

/// `date`'s day as it stands now, in the child's timezone.
pub async fn today(pool: &DbPool, profile_id: Uuid, now: DateTime<Utc>) -> Result<Day> {
    let tz = child_timezone(pool, profile_id).await?;
    let admin_tz = db::get_timezone(pool).await?;
    Day::load(pool, profile_id, tz, &admin_tz, now).await
}

/// What a change of time did to the allowed hours.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Granted {
    /// New end of the allowed hours (`HH:MM`), if they were moved.
    pub window_ends_at: Option<String>,
}

/// Adds (or takes, if negative) screen time for `date` (default: the child's
/// today). With `extend`, today's allowed hours move so that added time can be
/// used; time taken back shortens an earlier extension again.
pub async fn add_day_time(
    pool: &DbPool,
    profile_id: Uuid,
    date: Option<&str>,
    minutes: i32,
    reason: Option<&str>,
    extend: bool,
    now: DateTime<Utc>,
) -> Result<(Uuid, Granted)> {
    // the day as it was before this change
    let day = today(pool, profile_id, now).await?;
    let date = date.unwrap_or(&day.date);
    let id = db::create_adjustment(pool, profile_id, date, minutes, reason, None).await?;
    let mut granted = Granted::default();
    if date != day.date || !day.scheduled {
        return Ok((id, granted));
    }
    if minutes > 0 && extend {
        let plan = plan_extension(&day.spans(), day.now, day.day_remaining() as i64 * 60, minutes as i64 * 60, day.midnight);
        if let Some(span) = plan {
            sqlx::query("INSERT INTO window_extensions (id, profile_id, start_ts, end_ts) VALUES ($1,$2,$3,$4)")
                .bind(Uuid::new_v4().to_string())
                .bind(profile_id.to_string())
                .bind(span.start)
                .bind(span.end)
                .execute(pool)
                .await?;
            granted.window_ends_at = Some(day.time_of(span.end).format("%H:%M").to_string());
        }
    } else if minutes < 0 {
        for (ext, end) in shrink_extensions(&day.extensions, -(minutes as i64) * 60) {
            match end {
                Some(end) => sqlx::query("UPDATE window_extensions SET end_ts = $1 WHERE id = $2").bind(end).bind(ext),
                None => sqlx::query("DELETE FROM window_extensions WHERE id = $1").bind(ext),
            }
            .execute(pool)
            .await?;
        }
    }
    Ok((id, granted))
}

/// Extra time for an app group. The child also needs the computer for it, so it
/// adds to the day too; taking it back takes back the same. A reduction below
/// what the group normally has leaves the day alone.
pub async fn add_group_time(
    pool: &DbPool,
    profile_id: Uuid,
    group_id: &str,
    date: Option<&str>,
    minutes: i32,
    extend: bool,
    now: DateTime<Utc>,
) -> Result<Granted> {
    let day = today(pool, profile_id, now).await?;
    let date = date.unwrap_or(&day.date);
    let pid = profile_id.to_string();
    let before = crate::app_groups::adjustments(pool, &pid, date).await?.get(group_id).copied().unwrap_or(0);
    crate::app_groups::add_adjustment(pool, &pid, group_id, date, minutes).await?;
    let delta = (before + minutes).max(0) - before.max(0);
    if delta == 0 || !group_has_time(pool, profile_id, group_id, date).await? {
        return Ok(Granted::default());
    }
    Ok(add_day_time(pool, profile_id, Some(date), delta, None, extend, now).await?.1)
}

/// The group has a limit above zero on `date`: only then does extra time for it
/// mean anything (a blocked group stays blocked).
pub async fn group_has_time(pool: &DbPool, profile_id: Uuid, group_id: &str, date: &str) -> Result<bool> {
    let weekday = db::weekday_for_date(date);
    Ok(crate::app_groups::limits(pool, &profile_id.to_string())
        .await?
        .get(group_id)
        .is_some_and(|l| l.iter().any(|&(d, m)| d == weekday && m > 0)))
}

/// What giving `minutes` would do to today's allowed hours.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Preview {
    pub scheduled: bool,
    /// Outside allowed hours right now.
    pub closed_now: bool,
    /// End of the current or next window, `HH:MM`.
    pub ends_at: Option<String>,
    /// Where it would end with the time added; `None` = no change needed.
    pub new_ends_at: Option<String>,
    /// The computer would open right away (today's hours were over).
    pub opens_now: bool,
}

pub async fn preview(pool: &DbPool, profile_id: Uuid, minutes: i32, now: DateTime<Utc>) -> Result<Preview> {
    let day = today(pool, profile_id, now).await?;
    if !day.scheduled {
        return Ok(Preview::default());
    }
    let spans = day.spans();
    let hhmm = |ts: i64| day.time_of(ts).format("%H:%M").to_string();
    let open = day.open_until();
    let plan = (minutes > 0)
        .then(|| plan_extension(&spans, day.now, day.day_remaining() as i64 * 60, minutes as i64 * 60, day.midnight))
        .flatten();
    Ok(Preview {
        scheduled: true,
        closed_now: open.is_none(),
        ends_at: open.or_else(|| windows::upcoming(&spans, day.now).map(|s| s.end)).map(hhmm),
        new_ends_at: plan.map(|s| hhmm(s.end)),
        opens_now: open.is_none() && plan.is_some_and(|s| s.start == day.now),
    })
}

// ── parent pass ──────────────────────────────────────────────────────────────

/// Seconds left of the pass on `date`; 0 if there is none.
pub async fn pass_remaining(pool: &DbPool, profile_id: Uuid, date: &str) -> Result<i64> {
    let left: Option<i64> = sqlx::query_scalar(
        "SELECT CAST(granted_seconds - used_seconds AS BIGINT) FROM parent_passes
         WHERE profile_id = $1 AND date = $2",
    )
    .bind(profile_id.to_string())
    .bind(date)
    .fetch_optional(pool)
    .await?;
    Ok(left.unwrap_or(0).max(0))
}

/// Starts a pass of `minutes`, or adds them to the running one. Returns the
/// seconds it now has left.
pub async fn give_pass(pool: &DbPool, profile_id: Uuid, minutes: u32, now: DateTime<Utc>) -> Result<i64> {
    if !(1..=1440).contains(&minutes) {
        bail!("a pass is between 1 and 1440 minutes");
    }
    let date = local_date(now, child_timezone(pool, profile_id).await?).to_string();
    let running = pass_remaining(pool, profile_id, &date).await? > 0;
    let sql = if running {
        "UPDATE parent_passes SET granted_seconds = granted_seconds + $3 WHERE profile_id = $1 AND date = $2"
    } else {
        "INSERT INTO parent_passes (profile_id, date, granted_seconds, used_seconds) VALUES ($1,$2,$3,0)
         ON CONFLICT (profile_id) DO UPDATE SET date = excluded.date,
             granted_seconds = excluded.granted_seconds, used_seconds = 0"
    };
    sqlx::query(sql)
        .bind(profile_id.to_string())
        .bind(&date)
        .bind(minutes as i32 * 60)
        .execute(pool)
        .await?;
    pass_remaining(pool, profile_id, &date).await
}

/// Ends the pass now. True if one was still running.
pub async fn end_pass(pool: &DbPool, profile_id: Uuid, now: DateTime<Utc>) -> Result<bool> {
    let date = local_date(now, child_timezone(pool, profile_id).await?).to_string();
    let running = pass_remaining(pool, profile_id, &date).await? > 0;
    sqlx::query("DELETE FROM parent_passes WHERE profile_id = $1")
        .bind(profile_id.to_string())
        .execute(pool)
        .await?;
    Ok(running)
}

/// Books `seconds` of use on one computer against a running pass; what the pass
/// covers is not counted against the day.
pub async fn use_pass(pool: &DbPool, profile_id: Uuid, agent_user_id: Uuid, date: &str, seconds: i64) -> Result<()> {
    let take = seconds.min(pass_remaining(pool, profile_id, date).await?);
    if take <= 0 {
        return Ok(());
    }
    sqlx::query("UPDATE parent_passes SET used_seconds = used_seconds + $1 WHERE profile_id = $2 AND date = $3")
        .bind(take as i32)
        .bind(profile_id.to_string())
        .bind(date)
        .execute(pool)
        .await?;
    sqlx::query(
        "INSERT INTO pass_usage (agent_user_id, date, seconds) VALUES ($1,$2,$3)
         ON CONFLICT (agent_user_id, date) DO UPDATE SET seconds = pass_usage.seconds + excluded.seconds",
    )
    .bind(agent_user_id.to_string())
    .bind(date)
    .bind(take as i32)
    .execute(pool)
    .await?;
    Ok(())
}

/// An agent's own total of pass time for a day, sent after it was offline. Like
/// the usage total it is a snapshot, so only what is new gets booked. Call it
/// before the usage total of the same report is reconciled.
pub async fn reconcile_pass(pool: &DbPool, profile_id: Uuid, agent_user_id: Uuid, date: &str, total: i64) -> Result<()> {
    let booked: Option<i64> = sqlx::query_scalar("SELECT CAST(seconds AS BIGINT) FROM pass_usage WHERE agent_user_id = $1 AND date = $2")
        .bind(agent_user_id.to_string())
        .bind(date)
        .fetch_optional(pool)
        .await?;
    let new = total - booked.unwrap_or(0);
    if new <= 0 {
        return Ok(());
    }
    // This time is left out of the day, so it has to be in the usage total
    // first: the server's total can be ahead of the agent's, and then the
    // reconcile would not add it.
    db::add_usage_seconds(pool, agent_user_id, date, new).await?;
    sqlx::query(
        "INSERT INTO pass_usage (agent_user_id, date, seconds) VALUES ($1,$2,$3)
         ON CONFLICT (agent_user_id, date) DO UPDATE SET seconds = excluded.seconds",
    )
    .bind(agent_user_id.to_string())
    .bind(date)
    .bind(total as i32)
    .execute(pool)
    .await?;
    sqlx::query(
        "UPDATE parent_passes SET used_seconds = CASE WHEN used_seconds + $1 > granted_seconds
             THEN granted_seconds ELSE used_seconds + $1 END
         WHERE profile_id = $2 AND date = $3",
    )
    .bind(new as i32)
    .bind(profile_id.to_string())
    .bind(date)
    .execute(pool)
    .await?;
    Ok(())
}

// ── requests for more time ───────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct Request {
    pub id: String,
    pub profile_id: Uuid,
    pub profile_name: String,
    pub date: String,
    pub group_id: Option<String>,
    pub group_name: Option<String>,
    pub group_builtin: Option<String>,
    pub minutes: u32,
    pub status: String,
    pub created_at: i64,
}

/// A child's request. Ignored (`false`) when one is already waiting today, the
/// amount is out of range, or the group has no time to extend.
pub async fn create_request(
    pool: &DbPool,
    profile_id: Uuid,
    minutes: u32,
    group_id: Option<&str>,
    now: DateTime<Utc>,
) -> Result<bool> {
    if !(1..=MAX_REQUEST_MINUTES).contains(&minutes) {
        return Ok(false);
    }
    let date = local_date(now, child_timezone(pool, profile_id).await?).to_string();
    if let Some(group) = group_id {
        if !group_has_time(pool, profile_id, group, &date).await? {
            return Ok(false);
        }
    }
    // one statement, so two computers asking at once leave one request
    let n = sqlx::query(
        "INSERT INTO time_requests (id, profile_id, date, group_id, minutes, status, created_at)
         SELECT $1, $2, $3, $4, $5, 'pending', $6
         WHERE NOT EXISTS (SELECT 1 FROM time_requests
                           WHERE profile_id = $2 AND date = $3 AND status = 'pending')",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(profile_id.to_string())
    .bind(&date)
    .bind(group_id)
    .bind(minutes as i32)
    .bind(now.timestamp())
    .execute(pool)
    .await?
    .rows_affected();
    Ok(n > 0)
}

/// Today's latest request and its answer, for the child's computers.
pub async fn request_state(pool: &DbPool, profile_id: Uuid, date: &str) -> Result<Option<TimeRequestState>> {
    let row = sqlx::query(
        "SELECT id, group_id, minutes, status, answer, granted_minutes FROM time_requests
         WHERE profile_id = $1 AND date = $2
         ORDER BY CASE status WHEN 'pending' THEN 0 ELSE 1 END, COALESCE(decided_at, created_at) DESC, id LIMIT 1",
    )
    .bind(profile_id.to_string())
    .bind(date)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|r| TimeRequestState {
        id: r.get("id"),
        minutes: r.get::<i32, _>("minutes") as u32,
        group_id: r.get("group_id"),
        status: r.get("status"),
        answer: r.get("answer"),
        granted_minutes: r.get::<Option<i32>, _>("granted_minutes").map(|m| m as u32),
    }))
}

/// Requests still waiting for a parent: those of the child's today.
pub async fn pending_requests(pool: &DbPool, now: DateTime<Utc>) -> Result<Vec<Request>> {
    let rows = sqlx::query(
        "SELECT r.id, r.profile_id, p.display_name, r.date, r.group_id, g.name AS group_name,
                g.builtin AS group_builtin, r.minutes, r.status, r.created_at
         FROM time_requests r
         JOIN user_profiles p ON p.id = r.profile_id
         LEFT JOIN app_groups g ON g.id = r.group_id
         WHERE r.status = 'pending' ORDER BY r.created_at",
    )
    .fetch_all(pool)
    .await?;
    let mut out = Vec::new();
    for r in rows {
        let Ok(profile_id) = r.get::<String, _>("profile_id").parse::<Uuid>() else { continue };
        let date: String = r.get("date");
        if date != local_date(now, child_timezone(pool, profile_id).await?).to_string() {
            continue; // lapsed at midnight
        }
        out.push(Request {
            id: r.get("id"),
            profile_id,
            profile_name: r.get("display_name"),
            date,
            group_id: r.get("group_id"),
            group_name: r.get("group_name"),
            group_builtin: r.get("group_builtin"),
            minutes: r.get::<i32, _>("minutes") as u32,
            status: r.get("status"),
            created_at: r.get("created_at"),
        });
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Extra,
    Pass,
    Decline,
}

/// Why an answer was not applied.
#[derive(Debug, PartialEq, Eq)]
pub enum NotDecided {
    /// Unknown, already answered, or from an earlier day.
    NotWaiting,
    /// Extra time can't be given for that group today: no limit, or blocked.
    GroupHasNoTime,
}

/// Answers a waiting request, once. `minutes` defaults to what was asked for.
pub async fn decide_request(
    pool: &DbPool,
    id: &str,
    answer: Answer,
    minutes: Option<u32>,
    extend: bool,
    now: DateTime<Utc>,
) -> Result<std::result::Result<(Request, u32, Granted), NotDecided>> {
    let Some(request) = pending_requests(pool, now).await?.into_iter().find(|r| r.id == id) else {
        return Ok(Err(NotDecided::NotWaiting));
    };
    let minutes = minutes.unwrap_or(request.minutes);
    if !(1..=1440).contains(&minutes) {
        bail!("minutes must be between 1 and 1440");
    }
    if let (Answer::Extra, Some(group)) = (answer, &request.group_id) {
        if !group_has_time(pool, request.profile_id, group, &request.date).await? {
            return Ok(Err(NotDecided::GroupHasNoTime));
        }
    }
    let (status, how, granted_minutes) = match answer {
        Answer::Extra => ("approved", Some("extra"), Some(minutes as i32)),
        Answer::Pass => ("approved", Some("pass"), Some(minutes as i32)),
        Answer::Decline => ("declined", None, None),
    };
    let claimed = sqlx::query(
        "UPDATE time_requests SET status = $1, answer = $2, granted_minutes = $3, decided_at = $4
         WHERE id = $5 AND status = 'pending'",
    )
    .bind(status)
    .bind(how)
    .bind(granted_minutes)
    .bind(now.timestamp())
    .bind(id)
    .execute(pool)
    .await?
    .rows_affected();
    if claimed == 0 {
        return Ok(Err(NotDecided::NotWaiting));
    }
    let granted = match (answer, &request.group_id) {
        (Answer::Extra, Some(group)) => {
            add_group_time(pool, request.profile_id, group, Some(&request.date), minutes as i32, extend, now).await?
        }
        (Answer::Extra, None) => {
            add_day_time(pool, request.profile_id, Some(&request.date), minutes as i32, None, extend, now).await?.1
        }
        (Answer::Pass, _) => {
            give_pass(pool, request.profile_id, minutes, now).await?;
            Granted::default()
        }
        (Answer::Decline, _) => Granted::default(),
    };
    Ok(Ok((request, minutes, granted)))
}

#[cfg(test)]
mod tests;

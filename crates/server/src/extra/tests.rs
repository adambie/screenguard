use super::*;
use common::models::{EnforceAction, LocalUser, RemainingEntry};

const H: i64 = 3600;
const M: i64 = 60;

fn span(start: i64, end: i64) -> TimeSpan {
    TimeSpan { start, end }
}

// ── the rule for moving the allowed hours ────────────────────────────────────

/// Windows as seconds of a day; `day_left` and `grant` in minutes.
fn plan(spans: &[TimeSpan], now: i64, day_left: i64, grant: i64) -> Option<TimeSpan> {
    plan_extension(spans, now, day_left * M, grant * M, 24 * H)
}

#[test]
fn an_hour_given_half_an_hour_before_the_end_moves_the_end_an_hour() {
    let window = [span(14 * H, 20 * H)];
    assert_eq!(plan(&window, 19 * H + 30 * M, 120, 60), Some(span(20 * H, 21 * H)));
}

#[test]
fn the_end_moves_only_as_far_as_the_added_time_needs() {
    let window = [span(14 * H, 20 * H)];
    // 10 min of allowance, 60 left in the window: +30 still fits
    assert_eq!(plan(&window, 19 * H, 10, 30), None);
    // 10 min of allowance, 30 left: 10 + 60 = 70 needed, 40 more than the window
    assert_eq!(plan(&window, 19 * H + 30 * M, 10, 60), Some(span(20 * H, 20 * H + 40 * M)));
    // allowance used up: +30 fits in the two hours that are left
    assert_eq!(plan(&window, 18 * H, 0, 30), None);
    // exactly fits
    assert_eq!(plan(&window, 19 * H, 30, 30), None);
}

#[test]
fn after_todays_hours_the_computer_opens_from_now() {
    let window = [span(14 * H, 20 * H)];
    assert_eq!(plan(&window, 21 * H, 60, 30), Some(span(21 * H, 21 * H + 30 * M)));
    // the very second it closed
    assert_eq!(plan(&window, 20 * H, 60, 30), Some(span(20 * H, 20 * H + 30 * M)));
    // between two windows
    let two = [span(8 * H, 9 * H), span(14 * H, 20 * H)];
    assert_eq!(plan(&two, 10 * H, 60, 30), Some(span(10 * H, 10 * H + 30 * M)));
    // a day with no window at all
    assert_eq!(plan(&[], 10 * H, 60, 30), Some(span(10 * H, 10 * H + 30 * M)));
}

#[test]
fn before_todays_first_window_that_window_grows_instead() {
    let window = [span(14 * H, 15 * H)];
    // the morning's +30 is for the afternoon: one hour becomes an hour and a half
    assert_eq!(plan(&window, 7 * H, 120, 30), Some(span(15 * H, 15 * H + 30 * M)));
    // the allowance is the smaller one: the window already has room
    assert_eq!(plan(&window, 7 * H, 20, 30), None);
}

#[test]
fn nothing_passes_midnight() {
    let window = [span(14 * H, 23 * H + 30 * M)];
    assert_eq!(plan(&window, 23 * H, 120, 60), Some(span(23 * H + 30 * M, 24 * H)));
    assert_eq!(plan(&[span(14 * H, 24 * H)], 23 * H, 120, 60), None);
    assert_eq!(plan(&[], 23 * H + 50 * M, 60, 30), Some(span(23 * H + 50 * M, 24 * H)));
}

#[test]
fn a_second_grant_goes_on_top_of_the_first() {
    let mut spans = vec![span(14 * H, 20 * H)];
    let now = 19 * H + 30 * M;
    spans.push(plan(&spans, now, 120, 30).unwrap());
    // 120 + 30 of allowance, 60 left in the window: another 30
    spans.push(plan(&spans, now, 150, 30).unwrap());
    assert_eq!(windows::open_until(&spans, now), Some(21 * H));
}

#[test]
fn time_taken_back_shortens_the_latest_extension_first() {
    let ext = vec![("a".to_string(), span(20 * H, 20 * H + 30 * M)), ("b".to_string(), span(20 * H + 30 * M, 21 * H))];
    assert_eq!(shrink_extensions(&ext, 10 * M), vec![("b".to_string(), Some(21 * H - 10 * M))]);
    assert_eq!(shrink_extensions(&ext, 45 * M), vec![("b".to_string(), None), ("a".to_string(), Some(20 * H + 15 * M))]);
    assert_eq!(shrink_extensions(&ext, 500 * M), vec![("b".to_string(), None), ("a".to_string(), None)]);
    assert!(shrink_extensions(&[], 10 * M).is_empty());
}

// ── with a database ──────────────────────────────────────────────────────────

/// 2026-12-23 in Warsaw (UTC+1), a Wednesday.
fn at(h: u32, m: u32) -> DateTime<Utc> {
    chrono_tz::Europe::Warsaw.with_ymd_and_hms(2026, 12, 23, h, m, 0).unwrap().with_timezone(&Utc)
}

fn next_day(h: u32) -> DateTime<Utc> {
    at(h, 0) + chrono::Duration::days(1)
}

const TODAY: &str = "2026-12-23";

struct Child {
    pool: DbPool,
    profile: Uuid,
    agent: Uuid,
    agent_user: Uuid,
    games: String,
}

/// A child with 2 h a day, allowed hours 14:00–20:00 (if `hours`), and a Games
/// group limited to 1 h.
async fn child(hours: bool) -> Child {
    let pool = db::open_in_memory().await;
    db::set_timezone(&pool, "Europe/Warsaw").await.unwrap();
    let profile = db::create_profile(&pool, "Kid").await.unwrap().id;
    let agent = db::upsert_agent_pending(&pool, "m1", "pc", "Europe/Warsaw", "").await.unwrap().id;
    let user = LocalUser { local_uid: 1001, username: "kid".into(), display_name: "Kid".into(), can_admin: None, has_password: None };
    db::upsert_agent_users(&pool, agent, &[user]).await.unwrap();
    let au = db::get_agent_user(&pool, agent, 1001).await.unwrap().unwrap();
    db::update_agent_user(&pool, au.id, Some(profile), Some("managed")).await.unwrap();
    let week: Vec<(u8, i32)> = (0..7).map(|d| (d, 120)).collect();
    db::replace_daily_limits(&pool, profile, &week).await.unwrap();
    if hours {
        let windows: Vec<(u8, &str, &str)> = (0..7).map(|d| (d, "14:00", "20:00")).collect();
        db::replace_schedules(&pool, profile, &windows).await.unwrap();
    }
    let games = crate::app_groups::create_group(&pool, profile, "Toys").await.unwrap();
    let limits: Vec<(u8, i32)> = (0..7).map(|d| (d, 60)).collect();
    crate::app_groups::replace_limits(&pool, &profile.to_string(), &games, &limits).await.unwrap();
    Child { pool, profile, agent, agent_user: au.id, games }
}

impl Child {
    async fn day(&self, now: DateTime<Utc>) -> Day {
        today(&self.pool, self.profile, now).await.unwrap()
    }

    async fn add(&self, minutes: i32, now: DateTime<Utc>) -> Option<String> {
        add_day_time(&self.pool, self.profile, None, minutes, None, true, now).await.unwrap().1.window_ends_at
    }

    async fn add_games(&self, minutes: i32, now: DateTime<Utc>) -> Option<String> {
        add_group_time(&self.pool, self.profile, &self.games, None, minutes, true, now).await.unwrap().window_ends_at
    }

    async fn games_extra(&self) -> i32 {
        let all = crate::app_groups::adjustments(&self.pool, &self.profile.to_string(), TODAY).await.unwrap();
        all.get(&self.games).copied().unwrap_or(0)
    }

    /// `(day extra, minutes usable now, end of the allowed hours)`
    async fn state(&self, now: DateTime<Utc>) -> (i32, i32, Option<String>) {
        let d = self.day(now).await;
        let end = d.open_until().map(|t| d.time_of(t).format("%H:%M").to_string());
        (d.adjustments_minutes, d.normal().0, end)
    }

    async fn use_minutes(&self, minutes: i64) {
        db::add_usage_seconds(&self.pool, self.agent_user, TODAY, minutes * 60).await.unwrap();
    }

    async fn heartbeat(&self, active: u32, now: DateTime<Utc>) -> RemainingEntry {
        crate::remaining::calculate_at(&self.pool, self.agent, "Europe/Warsaw", "Europe/Warsaw", &[(1001, active)], now)
            .await
            .unwrap()
            .remove(0)
    }
}

fn end(s: &str) -> Option<String> {
    Some(s.to_string())
}

#[tokio::test]
async fn extra_time_near_the_end_of_the_hours_is_usable() {
    let c = child(true).await;
    let now = at(19, 30);
    assert_eq!(c.state(now).await, (0, 30, end("20:00")));
    assert_eq!(c.add(60, now).await, end("21:00"));
    assert_eq!(c.state(now).await, (60, 90, end("21:00")));
    // the weekly hours themselves are untouched
    assert_eq!(db::get_schedules(&c.pool, c.profile).await.unwrap()[0].end_time, "20:00");
}

#[tokio::test]
async fn the_parent_can_keep_the_old_end() {
    let c = child(true).await;
    let now = at(19, 30);
    let (_, g) = add_day_time(&c.pool, c.profile, None, 60, None, false, now).await.unwrap();
    assert_eq!(g.window_ends_at, None);
    assert_eq!(c.state(now).await, (60, 30, end("20:00")));
}

#[tokio::test]
async fn many_additions_and_subtractions_keep_time_and_hours_in_step() {
    let c = child(true).await;
    let now = at(19, 30);
    assert_eq!(c.add(30, now).await, end("20:30"));
    assert_eq!(c.add(30, now).await, end("21:00"));
    assert_eq!(c.state(now).await, (60, 90, end("21:00")));
    c.add(-15, now).await;
    assert_eq!(c.state(now).await, (45, 75, end("20:45")));
    // more than was added: hours back to the weekly end, allowance below the limit
    c.add(-120, now).await;
    assert_eq!(c.state(now).await, (-75, 30, end("20:00")));
    assert!(c.day(now).await.extensions.is_empty());
    // and up again: 45 of allowance, 30 in the window
    c.add(60, now).await;
    assert_eq!(c.state(now).await, (-15, 90, end("21:00")));
    c.add(-15, now).await;
    c.add(15, now).await;
    assert_eq!(c.state(now).await.0, -15);
}

#[tokio::test]
async fn extra_time_after_the_hours_opens_the_computer_now() {
    let c = child(true).await;
    let now = at(21, 0);
    assert_eq!(c.state(now).await, (0, 0, None));
    assert_eq!(c.add(30, now).await, end("21:30"));
    assert_eq!(c.state(now).await, (30, 30, end("21:30")));
    // closes again by itself
    assert_eq!(c.state(at(21, 31)).await.2, None);
}

#[tokio::test]
async fn without_allowed_hours_only_the_allowance_changes() {
    let c = child(false).await;
    c.use_minutes(120).await;
    let now = at(22, 0);
    assert_eq!(c.add(30, now).await, None);
    assert_eq!(c.state(now).await, (30, 30, None));
}

#[tokio::test]
async fn extra_time_for_another_day_moves_no_hours() {
    let c = child(true).await;
    let (_, g) = add_day_time(&c.pool, c.profile, Some("2026-12-30"), 60, None, true, at(19, 30)).await.unwrap();
    assert_eq!(g.window_ends_at, None);
    assert_eq!(c.state(at(19, 30)).await, (0, 30, end("20:00")));
}

#[tokio::test]
async fn group_time_adds_to_the_day_and_comes_back_with_it() {
    let c = child(true).await;
    let now = at(19, 30);
    assert_eq!(c.add_games(30, now).await, end("20:30"));
    assert_eq!((c.games_extra().await, c.state(now).await), (30, (30, 60, end("20:30"))));
    c.add_games(-15, now).await;
    assert_eq!((c.games_extra().await, c.state(now).await), (15, (15, 45, end("20:15"))));
    // taking more from the group than was added leaves the normal day alone
    c.add_games(-45, now).await;
    assert_eq!((c.games_extra().await, c.state(now).await), (-30, (0, 30, end("20:00"))));
    // giving that back is not extra time either
    c.add_games(30, now).await;
    assert_eq!((c.games_extra().await, c.state(now).await.0), (0, 0));
    c.add_games(15, now).await;
    assert_eq!((c.games_extra().await, c.state(now).await.0), (15, 15));
}

#[tokio::test]
async fn day_time_never_changes_a_group_and_both_add_up() {
    let c = child(true).await;
    let now = at(15, 0);
    c.add(30, now).await;
    assert_eq!(c.games_extra().await, 0);
    c.add_games(15, now).await;
    c.add(-10, now).await;
    c.add_games(15, now).await;
    assert_eq!((c.games_extra().await, c.state(now).await.0), (30, 30 - 10 + 30));
}

#[tokio::test]
async fn a_blocked_group_adds_nothing_to_the_day() {
    let c = child(true).await;
    let blocked: Vec<(u8, i32)> = (0..7).map(|d| (d, 0)).collect();
    crate::app_groups::replace_limits(&c.pool, &c.profile.to_string(), &c.games, &blocked).await.unwrap();
    c.add_games(30, at(15, 0)).await;
    assert_eq!(c.state(at(15, 0)).await.0, 0);
}

#[tokio::test]
async fn midnight_ends_extra_time_and_extended_hours() {
    let c = child(true).await;
    assert_eq!(c.add(600, at(19, 30)).await, end("23:59"));
    let tomorrow = c.day(next_day(0) + chrono::Duration::minutes(30)).await;
    assert_eq!((tomorrow.adjustments_minutes, tomorrow.extensions.len(), tomorrow.open_until()), (0, 0, None));
}

// ── parent pass ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_pass_runs_while_the_computer_is_used_and_costs_nothing() {
    let c = child(true).await;
    c.use_minutes(120).await;
    let now = at(21, 0); // over the limit and outside the hours
    let locked = c.heartbeat(0, now).await;
    assert_eq!((locked.enforce, locked.pass_remaining_seconds), (EnforceAction::Lock, None));

    assert_eq!(give_pass(&c.pool, c.profile, 15, now).await.unwrap(), 900);
    let e = c.heartbeat(0, now).await;
    assert_eq!((e.enforce, e.remaining_minutes, e.pass_remaining_seconds), (EnforceAction::Warn, 15, Some(900)));
    assert_eq!(e.current_window_ends_at, None);

    // used: counts down, the day does not
    let e = c.heartbeat(300, now).await;
    assert_eq!((e.pass_remaining_seconds, e.used_today_minutes), (Some(600), 120));
    // computer off for an hour: nothing was used, nothing is gone
    let e = c.heartbeat(0, at(22, 0)).await;
    assert_eq!(e.pass_remaining_seconds, Some(600));
}

#[tokio::test]
async fn a_second_pass_goes_on_top_and_what_outlasts_a_pass_counts() {
    let c = child(false).await;
    let now = at(15, 0);
    give_pass(&c.pool, c.profile, 1, now).await.unwrap();
    assert_eq!(give_pass(&c.pool, c.profile, 1, now).await.unwrap(), 120);
    c.heartbeat(100, now).await;
    // 20 s of pass left, 80 s of use: the other 60 s are ordinary screen time
    let e = c.heartbeat(80, now).await;
    assert_eq!((e.pass_remaining_seconds, e.used_today_minutes), (None, 1));
    // a new pass after a used-up one starts from nothing
    assert_eq!(give_pass(&c.pool, c.profile, 5, now).await.unwrap(), 300);
    assert_eq!(c.day(now).await.used_minutes, 1);
}

#[tokio::test]
async fn midnight_erases_a_pass() {
    let c = child(false).await;
    give_pass(&c.pool, c.profile, 60, at(23, 50)).await.unwrap();
    assert_eq!(c.day(at(23, 59)).await.pass_remaining_seconds, 3600);
    assert_eq!(c.day(next_day(1)).await.pass_remaining_seconds, 0);
    assert_eq!(give_pass(&c.pool, c.profile, 5, next_day(1)).await.unwrap(), 300);
}

#[tokio::test]
async fn a_pass_covers_a_parent_lock_and_leaves_it_in_place() {
    let c = child(true).await;
    let now = at(15, 0);
    db::set_parent_lock(&c.pool, c.profile, None).await.unwrap();
    give_pass(&c.pool, c.profile, 10, now).await.unwrap();
    let e = c.heartbeat(0, now).await;
    assert_ne!(e.enforce, EnforceAction::Lock);
    assert_eq!(e.remaining_minutes, 10);
    assert!(end_pass(&c.pool, c.profile, now).await.unwrap());
    assert!(!end_pass(&c.pool, c.profile, now).await.unwrap());
    assert_eq!(c.heartbeat(0, now).await.enforce, EnforceAction::Lock);
}

#[tokio::test]
async fn remaining_during_a_pass_includes_what_is_allowed_after_it() {
    let c = child(true).await;
    let now = at(15, 0);
    give_pass(&c.pool, c.profile, 10, now).await.unwrap();
    let e = c.heartbeat(0, now).await;
    assert_eq!((e.enforce, e.remaining_minutes), (EnforceAction::Allow, 130));
}

#[tokio::test]
async fn pass_time_used_offline_is_booked_once() {
    let c = child(false).await;
    let now = at(15, 0);
    give_pass(&c.pool, c.profile, 10, now).await.unwrap();
    c.heartbeat(60, now).await;
    // the agent reports its totals after being offline: 400 s used, 300 s of them on the pass
    for _ in 0..2 {
        reconcile_pass(&c.pool, c.profile, c.agent_user, TODAY, 300).await.unwrap();
        db::reconcile_usage_seconds(&c.pool, c.agent_user, TODAY, 400).await.unwrap();
    }
    let d = c.day(now).await;
    assert_eq!((d.pass_remaining_seconds, d.used_minutes), (300, 1));
}

/// The server's total can be ahead of the agent's (a reinstalled agent starts
/// from zero). Pass time reported then must not give the child time back.
#[tokio::test]
async fn offline_pass_time_never_lowers_what_was_used() {
    let c = child(false).await;
    let now = at(15, 0);
    c.use_minutes(100).await;
    give_pass(&c.pool, c.profile, 10, now).await.unwrap();
    reconcile_pass(&c.pool, c.profile, c.agent_user, TODAY, 300).await.unwrap();
    db::reconcile_usage_seconds(&c.pool, c.agent_user, TODAY, 300).await.unwrap();
    let d = c.day(now).await;
    assert_eq!((d.pass_remaining_seconds, d.used_minutes), (300, 100));
}

// ── requests ─────────────────────────────────────────────────────────────────

async fn ask(c: &Child, minutes: u32, group: Option<&str>, now: DateTime<Utc>) -> bool {
    create_request(&c.pool, c.profile, minutes, group, now).await.unwrap()
}

async fn only_request(c: &Child, now: DateTime<Utc>) -> Request {
    let mut all = pending_requests(&c.pool, now).await.unwrap();
    assert_eq!(all.len(), 1);
    all.remove(0)
}

#[tokio::test]
async fn one_request_waits_at_a_time_and_is_answered_once() {
    let c = child(true).await;
    let now = at(19, 30);
    assert!(!ask(&c, 0, None, now).await);
    assert!(!ask(&c, MAX_REQUEST_MINUTES + 1, None, now).await);
    assert!(!ask(&c, 30, Some("no-such-group"), now).await);
    assert!(ask(&c, 30, None, now).await);
    assert!(!ask(&c, 60, None, now).await);
    let r = only_request(&c, now).await;
    assert_eq!((r.minutes, r.profile_name.as_str()), (30, "Kid"));
    assert_eq!(c.heartbeat(0, now).await.time_request.unwrap().status, "pending");

    let (_, minutes, granted) = decide_request(&c.pool, &r.id, Answer::Extra, None, true, now).await.unwrap().unwrap();
    assert_eq!((minutes, granted.window_ends_at), (30, end("20:30")));
    assert_eq!(c.state(now).await, (30, 60, end("20:30")));
    let again = decide_request(&c.pool, &r.id, Answer::Extra, None, true, now).await.unwrap();
    assert_eq!(again.unwrap_err(), NotDecided::NotWaiting);
    assert_eq!(c.state(now).await.0, 30);

    let state = c.heartbeat(0, now).await.time_request.unwrap();
    assert_eq!((state.status.as_str(), state.answer.as_deref(), state.granted_minutes), ("approved", Some("extra"), Some(30)));
    // answered, so the child may ask again
    assert!(ask(&c, 15, None, now).await);
}

#[tokio::test]
async fn the_parent_can_grant_another_amount_a_pass_or_nothing() {
    let c = child(true).await;
    let now = at(15, 0);
    ask(&c, 60, Some(&c.games.clone()), now).await;
    let r = only_request(&c, now).await;
    assert_eq!(r.group_name.as_deref(), Some("Toys"));
    decide_request(&c.pool, &r.id, Answer::Extra, Some(20), true, now).await.unwrap().unwrap();
    assert_eq!((c.games_extra().await, c.state(now).await.0), (20, 20));

    ask(&c, 30, None, now).await;
    let r = only_request(&c, now).await;
    decide_request(&c.pool, &r.id, Answer::Pass, None, true, now).await.unwrap().unwrap();
    assert_eq!(c.day(now).await.pass_remaining_seconds, 1800);
    assert_eq!(c.state(now).await.0, 20);

    ask(&c, 45, None, now).await;
    let r = only_request(&c, now).await;
    decide_request(&c.pool, &r.id, Answer::Decline, None, true, now).await.unwrap().unwrap();
    assert!(pending_requests(&c.pool, now).await.unwrap().is_empty());
    assert_eq!((c.state(now).await.0, c.day(now).await.pass_remaining_seconds), (20, 1800));
}

#[tokio::test]
async fn an_unanswered_request_lapses_at_midnight() {
    let c = child(true).await;
    ask(&c, 30, None, at(23, 50)).await;
    let r = only_request(&c, at(23, 59)).await;
    assert!(pending_requests(&c.pool, next_day(1)).await.unwrap().is_empty());
    let late = decide_request(&c.pool, &r.id, Answer::Extra, None, true, next_day(1)).await.unwrap();
    assert_eq!(late.unwrap_err(), NotDecided::NotWaiting);
    assert_eq!(c.day(next_day(1)).await.adjustments_minutes, 0);
    assert!(ask(&c, 30, None, next_day(8)).await);
}

#[tokio::test]
async fn group_time_is_not_granted_once_the_group_lost_its_limit() {
    let c = child(true).await;
    let now = at(15, 0);
    ask(&c, 30, Some(&c.games.clone()), now).await;
    let r = only_request(&c, now).await;
    crate::app_groups::replace_limits(&c.pool, &c.profile.to_string(), &c.games, &[]).await.unwrap();
    let out = decide_request(&c.pool, &r.id, Answer::Extra, None, true, now).await.unwrap();
    assert_eq!(out.unwrap_err(), NotDecided::GroupHasNoTime);
    // still waiting: a pass or "no" are still possible
    assert_eq!(pending_requests(&c.pool, now).await.unwrap().len(), 1);
}

use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use chrono::Local;
use common::messages::{MSG_CONFIG_PUSH, MSG_NOTIFY_USER, MSG_REMAINING_UPDATE, NotifyUser, RemainingUpdate};
use common::models::Warning;
use common::protocol::WssMessage;
use serde::Deserialize;
use std::sync::Arc;
use uuid::Uuid;

use crate::api::auth::{internal, not_found};
use crate::db;
use crate::remaining;
use crate::extra;
use crate::state::{AppState, DEFAULT_TENANT};

// ── profiles ──────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct CreateProfileBody {
    pub display_name: String,
}

pub async fn list_profiles(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let profiles = db::list_profiles(&state.db).await.map_err(internal)?;
    Ok(Json(serde_json::json!({ "profiles": profiles })))
}

pub async fn create_profile(
    State(state): State<Arc<AppState>>,
    Json(body): Json<CreateProfileBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, Json<serde_json::Value>)> {
    let profile = db::create_profile(&state.db, &body.display_name).await.map_err(internal)?;
    Ok((StatusCode::CREATED, Json(serde_json::json!(profile))))
}

pub async fn get_profile(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let profile = db::get_profile(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)?;
    let schedules = db::get_schedules(&state.db, id).await.map_err(internal)?;
    let limits = db::get_daily_limits(&state.db, id).await.map_err(internal)?;
    let users = db::get_agent_users_for_profile(&state.db, id).await.map_err(internal)?;
    let enforcement = db::get_enforcement_settings(&state.db, id).await.map_err(internal)?;
    Ok(Json(serde_json::json!({
        "profile": profile,
        "schedules": schedules,
        "daily_limits": limits,
        "agent_users": users,
        "preserve_tasks_on_lock": enforcement.preserve_tasks_on_lock,
        "lockout_grace_minutes": enforcement.lockout_grace_minutes,
        "warnings": enforcement.warnings,
    })))
}

#[derive(Deserialize)]
pub struct PatchProfileBody {
    pub display_name: Option<String>,
    pub language: Option<String>,
    pub preserve_tasks_on_lock: Option<bool>,
    pub lockout_grace_minutes: Option<u32>,
    pub warnings: Option<Vec<Warning>>,
}

const MAX_WARNINGS: usize = 10;
const MAX_WARNING_MINUTES: u32 = 120;
const MAX_WARNING_MESSAGE_CHARS: usize = 200;

/// Checks a parent's warning list and tidies it: longest time first, messages
/// on one trimmed line, and no tick without a message.
fn validate_warnings(warnings: Vec<Warning>) -> Result<Vec<Warning>, &'static str> {
    if warnings.len() > MAX_WARNINGS {
        return Err("at most 10 warnings");
    }
    let mut cleaned = Vec::with_capacity(warnings.len());
    for w in warnings {
        if !(1..=MAX_WARNING_MINUTES).contains(&w.minutes) {
            return Err("warning minutes must be between 1 and 120");
        }
        let message: String = w.message.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        let message = message.trim().to_string();
        if message.chars().count() > MAX_WARNING_MESSAGE_CHARS {
            return Err("warning messages are at most 200 characters");
        }
        cleaned.push(Warning { minutes: w.minutes, enabled: w.enabled && !message.is_empty(), message });
    }
    cleaned.sort_by_key(|w| std::cmp::Reverse(w.minutes));
    if cleaned.windows(2).any(|pair| pair[0].minutes == pair[1].minutes) {
        return Err("each warning needs its own time");
    }
    Ok(cleaned)
}

// ── parent lock (#28) ─────────────────────────────────────────────────────────
//
// Lock / unlock a profile independently of its time: nothing is written to
// time_adjustments, so extra time and deductions survive a lock. While locked
// the server answers every heartbeat with Lock (time untouched) and the config
// carries the lock, so agents keep it offline and never end the session.
// `/lock-now` (time-based, above) stays as it was for the mobile app.

#[derive(Deserialize)]
pub struct LockBody {
    /// `today` (ends at the admin's next midnight) or `until_unlocked`.
    pub mode: String,
}

pub async fn lock_profile(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(body): Json<LockBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    db::get_profile(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)?;
    let until = match body.mode.as_str() {
        "today" => {
            let tz = db::get_timezone(&state.db).await.unwrap_or_else(|_| "UTC".to_string());
            Some(remaining::next_midnight_ts(&tz))
        }
        "until_unlocked" => None,
        _ => {
            return Err((StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "mode must be today or until_unlocked" }))));
        }
    };
    // pressing Lock ends a running pass
    extra::end_pass(&state.db, id, chrono::Utc::now()).await.map_err(internal)?;
    db::set_parent_lock(&state.db, id, until).await.map_err(internal)?;
    bump_and_propagate(&state, id).await.map_err(internal)?;
    Ok(Json(serde_json::json!({ "parent_lock": { "until": until } })))
}

pub async fn unlock_profile(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    db::get_profile(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)?;
    let was_locked = db::clear_parent_lock(&state.db, id).await.map_err(internal)?;
    bump_and_propagate(&state, id).await.map_err(internal)?;
    Ok(Json(serde_json::json!({ "unlocked": was_locked })))
}

/// The adjustment that takes away exactly what is left today. Earlier extra time
/// or deductions are part of `remaining` already.
fn lock_now_adjustment(limit: i32, adjustments: i32, used_minutes: i32) -> i32 {
    -(limit + adjustments - used_minutes).max(0)
}

pub async fn patch_profile(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(body): Json<PatchProfileBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    db::get_profile(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)?;
    // checked before any write, so a refused list changes nothing
    let warnings = body.warnings.map(validate_warnings).transpose().map_err(|e| {
        (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e })))
    })?;
    if let Some(name) = &body.display_name {
        db::update_profile(&state.db, id, name).await.map_err(internal)?;
    }
    if let Some(lang) = &body.language {
        db::update_profile_language(&state.db, id, lang).await.map_err(internal)?;
        bump_and_propagate(&state, id).await.map_err(internal)?;
    }
    if let Some(preserve) = body.preserve_tasks_on_lock {
        db::set_preserve_tasks_on_lock(&state.db, id, preserve).await.map_err(internal)?;
        bump_and_propagate(&state, id).await.map_err(internal)?;
    }
    if let Some(grace) = body.lockout_grace_minutes {
        db::set_lockout_grace_minutes(&state.db, id, grace).await.map_err(internal)?;
        bump_and_propagate(&state, id).await.map_err(internal)?;
    }
    if let Some(warnings) = warnings {
        db::set_warnings(&state.db, id, &warnings).await.map_err(internal)?;
        bump_and_propagate(&state, id).await.map_err(internal)?;
    }
    Ok(Json(serde_json::json!({ "message": "Profile updated" })))
}

pub async fn delete_profile(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    db::get_profile(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)?;
    db::delete_profile(&state.db, id).await.map_err(internal)?;
    Ok(Json(serde_json::json!({ "message": "Profile deleted" })))
}

// ── schedules ─────────────────────────────────────────────────────────────────

pub async fn get_schedules(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    db::get_profile(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)?;
    let schedules = db::get_schedules(&state.db, id).await.map_err(internal)?;
    Ok(Json(serde_json::json!({ "schedules": schedules })))
}

#[derive(Deserialize)]
pub struct ScheduleEntry {
    pub day_of_week: u8,
    pub start_time: String,
    pub end_time: String,
}

#[derive(Deserialize)]
pub struct ReplaceSchedulesBody {
    pub schedules: Vec<ScheduleEntry>,
}

pub async fn replace_schedules(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(body): Json<ReplaceSchedulesBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    db::get_profile(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)?;

    let entries: Vec<(u8, &str, &str)> = body.schedules
        .iter()
        .map(|s| (s.day_of_week, s.start_time.as_str(), s.end_time.as_str()))
        .collect();
    db::replace_schedules(&state.db, id, &entries).await.map_err(internal)?;

    let version = bump_and_propagate(&state, id).await.map_err(internal)?;
    Ok(Json(serde_json::json!({ "message": "Schedules updated", "config_version": version })))
}

// ── daily limits ──────────────────────────────────────────────────────────────

pub async fn get_daily_limits(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    db::get_profile(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)?;
    let limits = db::get_daily_limits(&state.db, id).await.map_err(internal)?;
    Ok(Json(serde_json::json!({ "limits": limits })))
}

#[derive(Deserialize)]
pub struct LimitEntry {
    pub day_of_week: u8,
    pub allowed_minutes: i32,
}

#[derive(Deserialize)]
pub struct ReplaceLimitsBody {
    pub limits: Vec<LimitEntry>,
}

pub async fn replace_daily_limits(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(body): Json<ReplaceLimitsBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    db::get_profile(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)?;

    let entries: Vec<(u8, i32)> = body.limits.iter().map(|l| (l.day_of_week, l.allowed_minutes)).collect();
    db::replace_daily_limits(&state.db, id, &entries).await.map_err(internal)?;

    let version = bump_and_propagate(&state, id).await.map_err(internal)?;
    Ok(Json(serde_json::json!({ "message": "Daily limits updated", "config_version": version })))
}

// ── adjustments ───────────────────────────────────────────────────────────────

pub async fn list_adjustments(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    db::get_profile(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)?;
    let adj = db::get_adjustments(&state.db, id, None, None).await.map_err(internal)?;
    Ok(Json(serde_json::json!({ "adjustments": adj })))
}

#[derive(Deserialize)]
pub struct CreateAdjustmentBody {
    /// Default: the child's today.
    pub target_date: Option<String>,
    pub adjustment_minutes: i32,
    pub reason: Option<String>,
    /// Move today's allowed hours so added time can be used (default yes).
    pub extend_window: Option<bool>,
}

pub async fn create_adjustment(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(body): Json<CreateAdjustmentBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, Json<serde_json::Value>)> {
    db::get_profile(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)?;

    let (adj_id, granted) = extra::add_day_time(
        &state.db, id, body.target_date.as_deref(), body.adjustment_minutes,
        body.reason.as_deref(), body.extend_window.unwrap_or(true), chrono::Utc::now(),
    ).await.map_err(internal)?;

    bump_and_propagate(&state, id).await.map_err(internal)?;

    Ok((StatusCode::CREATED, Json(serde_json::json!({ "id": adj_id, "window_ends_at": granted.window_ends_at }))))
}

pub async fn lock_now(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    db::get_profile(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)?;

    // a lock ends a pass and any extended hours
    extra::end_pass(&state.db, id, chrono::Utc::now()).await.map_err(internal)?;
    extra::clear_extensions(&state.db, id).await.map_err(internal)?;
    let day = extra::today(&state.db, id, chrono::Utc::now()).await.map_err(internal)?;
    let today = day.date.clone();
    let needed = lock_now_adjustment(day.limit_minutes.unwrap_or(1440), day.adjustments_minutes, day.used_minutes);
    let adj_id = db::create_adjustment(&state.db, id, &today, needed, Some("lock_now"), None)
        .await.map_err(internal)?;

    let agent_users = db::get_agent_users_for_profile(&state.db, id).await.map_err(internal)?;
    let agent_ids: Vec<Uuid> = agent_users.iter().map(|u| u.agent_id).collect();

    for au in &agent_users {
        let msg = WssMessage::new(
            common::messages::MSG_LOCK_NOW,
            &common::messages::LockNow { local_uid: au.local_uid as u32 },
        ).map_err(internal)?;
        state.send_to_agent_id(DEFAULT_TENANT, au.agent_id, msg).await;
    }

    let _ = agent_ids;
    Ok(Json(serde_json::json!({ "message": "Today's allowance zeroed out", "adjustment_id": adj_id })))
}

// ── notify ────────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct NotifyBody {
    pub summary: Option<String>,
    pub body: String,
}

pub async fn notify_profile(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(body): Json<NotifyBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    db::get_profile(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)?;
    let agent_users = db::get_agent_users_for_profile(&state.db, id).await.map_err(internal)?;

    let summary = body.summary.as_deref().unwrap_or("Message from administrator");
    let mut sent = 0usize;

    for au in &agent_users {
        if !state.is_online(DEFAULT_TENANT, au.agent_id).await {
            continue;
        }
        let msg = WssMessage::new(MSG_NOTIFY_USER, &NotifyUser {
            local_uid: au.local_uid as u32,
            summary: summary.to_string(),
            body: body.body.clone(),
        }).map_err(internal)?;
        state.send_to_agent_id(DEFAULT_TENANT, au.agent_id, msg).await;
        sent += 1;
    }

    Ok(Json(serde_json::json!({
        "message": format!("Notification sent to {sent}/{} online agent(s)", agent_users.len()),
        "sent": sent,
        "total": agent_users.len(),
    })))
}

// ── agent-users ───────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct PatchAgentUserBody {
    pub profile_id: Option<Uuid>,
    pub status: Option<String>,
}

pub async fn patch_agent_user(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(body): Json<PatchAgentUserBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let au = db::get_agent_user_by_id(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)?;
    db::update_agent_user(&state.db, id, body.profile_id, body.status.as_deref())
        .await.map_err(internal)?;

    if let Some(profile_id) = body.profile_id {
        bump_and_propagate(&state, profile_id).await.map_err(internal)?;
    } else if let Some(profile_id) = au.profile_id {
        bump_and_propagate(&state, profile_id).await.map_err(internal)?;
    }

    Ok(Json(serde_json::json!({ "message": "User linked to profile" })))
}

// ── blocked domains ───────────────────────────────────────────────────────────

pub async fn get_blocked_domains(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    db::get_profile(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)?;
    let domains = db::get_blocked_domains(&state.db, id).await.map_err(internal)?;
    Ok(Json(serde_json::json!({ "blocked_domains": domains })))
}

#[derive(Deserialize)]
pub struct BlockedDomainEntry {
    pub domain: String,
    pub enabled: bool,
}

#[derive(Deserialize)]
pub struct SetBlockedDomainsBody {
    pub blocked_domains: Vec<BlockedDomainEntry>,
}

pub async fn set_blocked_domains(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(body): Json<SetBlockedDomainsBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    db::get_profile(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)?;
    let entries: Vec<(String, bool)> = body.blocked_domains
        .into_iter()
        .map(|e| (e.domain, e.enabled))
        .collect();
    db::set_blocked_domains(&state.db, id, &entries).await.map_err(internal)?;
    let version = bump_and_propagate(&state, id).await.map_err(internal)?;
    Ok(Json(serde_json::json!({ "message": "Blocked domains updated", "config_version": version })))
}

#[derive(Deserialize)]
pub struct AddBlockedDomainBody {
    pub domain: String,
    #[serde(default)]
    pub enabled: bool,
}

pub async fn add_blocked_domain(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
    Json(body): Json<AddBlockedDomainBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, Json<serde_json::Value>)> {
    db::get_profile(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)?;
    let domain = db::add_blocked_domain(&state.db, id, &body.domain, body.enabled)
        .await.map_err(internal)?;
    if body.enabled {
        bump_and_propagate(&state, id).await.map_err(internal)?;
    }
    Ok((StatusCode::CREATED, Json(serde_json::json!(domain))))
}

#[derive(Deserialize)]
pub struct PatchBlockedDomainBody {
    pub enabled: bool,
}

pub async fn patch_blocked_domain(
    State(state): State<Arc<AppState>>,
    Path((profile_id, domain_id)): Path<(Uuid, Uuid)>,
    Json(body): Json<PatchBlockedDomainBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    db::get_profile(&state.db, profile_id).await.map_err(internal)?.ok_or_else(not_found)?;
    let found = db::patch_blocked_domain(&state.db, domain_id, body.enabled).await.map_err(internal)?;
    if !found {
        return Err(not_found());
    }
    bump_and_propagate(&state, profile_id).await.map_err(internal)?;
    Ok(Json(serde_json::json!({ "message": "Domain updated" })))
}

pub async fn delete_blocked_domain(
    State(state): State<Arc<AppState>>,
    Path((profile_id, domain_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    db::get_profile(&state.db, profile_id).await.map_err(internal)?.ok_or_else(not_found)?;
    let found = db::delete_blocked_domain(&state.db, domain_id).await.map_err(internal)?;
    if !found {
        return Err(not_found());
    }
    bump_and_propagate(&state, profile_id).await.map_err(internal)?;
    Ok(Json(serde_json::json!({ "message": "Domain deleted" })))
}

// ── config propagation ────────────────────────────────────────────────────────

pub async fn bump_and_propagate(state: &AppState, profile_id: Uuid) -> anyhow::Result<i64> {
    let version = db::bump_config_version(&state.db, profile_id).await?;

    let agent_users = db::get_agent_users_for_profile(&state.db, profile_id).await?;
    let mut seen = std::collections::HashSet::new();
    for au in &agent_users {
        if !seen.insert(au.agent_id) { continue; }
        if !state.is_online(DEFAULT_TENANT, au.agent_id).await { continue; }

        let push = remaining::build_config_push(&state.db, au.agent_id, version).await?;
        let msg = WssMessage::new(MSG_CONFIG_PUSH, &push)?;
        state.send_to_agent_id(DEFAULT_TENANT, au.agent_id, msg).await;

        let today = Local::now().date_naive().to_string();
        let managed: Vec<(u32, u32)> = db::list_agent_users(&state.db, au.agent_id)
            .await?
            .iter()
            .filter(|u| u.profile_id == Some(profile_id) && u.status == "managed")
            .map(|u| (u.local_uid as u32, 0))
            .collect();

        if !managed.is_empty() {
            let agent = db::get_agent_by_id(&state.db, au.agent_id).await?;
            let tz = agent.as_ref().map(|a| a.timezone.as_str()).unwrap_or("UTC").to_string();
            let admin_tz = db::get_timezone(&state.db).await.unwrap_or_else(|_| "UTC".to_string());
            let entries = remaining::calculate_remaining_for_agent(&state.db, au.agent_id, &tz, &admin_tz, &managed).await?;
            let msg = WssMessage::new(MSG_REMAINING_UPDATE, &RemainingUpdate { users: entries })?;
            state.send_to_agent_id(DEFAULT_TENANT, au.agent_id, msg).await;
        }
        let _ = today;
    }

    Ok(version)
}

#[cfg(test)]
mod tests {
    use super::{lock_now_adjustment, validate_warnings, PatchProfileBody};
    use common::models::Warning;

    #[test]
    fn older_patch_body_leaves_preserve_tasks_unchanged() {
        let body: PatchProfileBody = serde_json::from_str(r#"{"display_name":"Renamed"}"#).unwrap();
        assert!(body.preserve_tasks_on_lock.is_none());
    }

    fn warning(minutes: u32, enabled: bool, message: &str) -> Warning {
        Warning { minutes, enabled, message: message.to_string() }
    }

    #[test]
    fn warnings_are_trimmed_sorted_and_cleaned() {
        let cleaned = validate_warnings(vec![
            warning(1, true, "  Now!\n"),
            warning(15, true, "   "),
            warning(5, false, "kept"),
        ]);
        assert_eq!(
            cleaned,
            Ok(vec![warning(15, false, ""), warning(5, false, "kept"), warning(1, true, "Now!")])
        );
    }

    #[test]
    fn warnings_outside_the_limits_are_refused() {
        let many = |n: u32| (1..=n).map(|m| warning(m, false, "")).collect::<Vec<_>>();
        let long = |n: usize| vec![warning(5, true, &"é".repeat(n))];
        assert!(validate_warnings(many(11)).is_err());
        assert!(validate_warnings(vec![warning(0, false, "")]).is_err());
        assert!(validate_warnings(vec![warning(121, false, "")]).is_err());
        assert!(validate_warnings(vec![warning(5, false, ""), warning(5, true, "x")]).is_err());
        assert!(validate_warnings(long(201)).is_err());
        assert!(validate_warnings(many(10)).is_ok());
        assert!(validate_warnings(vec![warning(120, false, "")]).is_ok());
        assert!(validate_warnings(long(200)).is_ok());
    }

    #[test]
    fn older_patch_body_leaves_warnings_unchanged() {
        let body: PatchProfileBody = serde_json::from_str(r#"{"display_name":"Renamed"}"#).unwrap();
        assert!(body.warnings.is_none());
    }

    #[test]
    fn lock_now_takes_exactly_what_is_left() {
        let (limit, used) = (120, 30);
        for earlier in [0, 20, -20] {
            let total = earlier + lock_now_adjustment(limit, earlier, used);
            assert_eq!(limit + total - used, 0, "nothing left after {earlier}");
            assert_eq!(limit + total + 30 - used, 30, "a later +30 gives 30 after {earlier}");
        }
        // already over the limit: nothing to take, and nothing is given back
        assert_eq!(lock_now_adjustment(limit, -100, used), 0);
    }
}

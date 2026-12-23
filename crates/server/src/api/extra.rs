//! Parent pass, the preview of extra time and children's requests (#23, #43).

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use chrono::Utc;
use common::messages::{NotifyUser, RemainingUpdate, MSG_NOTIFY_USER, MSG_REMAINING_UPDATE};
use common::protocol::WssMessage;
use serde::Deserialize;
use std::sync::Arc;
use uuid::Uuid;

use crate::api::auth::{internal, not_found};
use crate::api::profiles::bump_and_propagate;
use crate::state::{AppState, DEFAULT_TENANT};
use crate::{db, extra, notices, remaining};

type ApiError = (StatusCode, Json<serde_json::Value>);
type ApiResult = Result<Json<serde_json::Value>, ApiError>;

fn refused(status: StatusCode, message: &str, code: &str) -> ApiError {
    (status, Json(serde_json::json!({ "error": message, "code": code })))
}

async fn profile(state: &AppState, id: Uuid) -> Result<db::UserProfile, ApiError> {
    db::get_profile(&state.db, id).await.map_err(internal)?.ok_or_else(not_found)
}

/// Tells the child's computers what they may do now, without a config push:
/// agents before 0.10.34 kept the screen locked after one.
pub async fn push_remaining(state: &AppState, profile_id: Uuid) -> anyhow::Result<()> {
    let admin_tz = db::get_timezone(&state.db).await?;
    let users = db::get_agent_users_for_profile(&state.db, profile_id).await?;
    for au in &users {
        if !state.is_online(DEFAULT_TENANT, au.agent_id).await {
            continue;
        }
        let Some(agent) = db::get_agent_by_id(&state.db, au.agent_id).await? else { continue };
        let entries = remaining::calculate_remaining_for_agent(
            &state.db,
            au.agent_id,
            &agent.timezone,
            &admin_tz,
            &[(au.local_uid as u32, 0)],
        )
        .await?;
        let msg = WssMessage::new(MSG_REMAINING_UPDATE, &RemainingUpdate { users: entries })?;
        state.send_to_agent_id(DEFAULT_TENANT, au.agent_id, msg).await;
    }
    Ok(())
}

/// Shows a message on the child's screen, in the profile's language.
async fn tell_child(state: &AppState, profile: &db::UserProfile, text: impl Fn(&str) -> (String, String)) -> anyhow::Result<()> {
    let (summary, body) = text(&profile.language);
    for au in db::get_agent_users_for_profile(&state.db, profile.id).await? {
        let msg = WssMessage::new(MSG_NOTIFY_USER, &NotifyUser {
            local_uid: au.local_uid as u32,
            summary: summary.clone(),
            body: body.clone(),
        })?;
        state.send_to_agent_id(DEFAULT_TENANT, au.agent_id, msg).await;
    }
    Ok(())
}

// ── parent pass ──────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct PassBody {
    pub minutes: u32,
}

/// `POST /profiles/{id}/pass` — no limits for `minutes` of use, from now; added
/// to a pass that is already running.
pub async fn give_pass(State(state): State<Arc<AppState>>, Path(id): Path<Uuid>, Json(body): Json<PassBody>) -> ApiResult {
    let p = profile(&state, id).await?;
    if !(1..=1440).contains(&body.minutes) {
        return Err(refused(StatusCode::BAD_REQUEST, "minutes must be between 1 and 1440", "bad_minutes"));
    }
    let left = extra::give_pass(&state.db, id, body.minutes, Utc::now()).await.map_err(internal)?;
    // the message first, so it is on screen when the lock goes away
    tell_child(&state, &p, |lang| notices::pass_given(lang, body.minutes)).await.map_err(internal)?;
    push_remaining(&state, id).await.map_err(internal)?;
    Ok(Json(serde_json::json!({ "pass": { "remaining_seconds": left } })))
}

/// `DELETE /profiles/{id}/pass` — the usual rules apply again.
pub async fn end_pass(State(state): State<Arc<AppState>>, Path(id): Path<Uuid>) -> ApiResult {
    let p = profile(&state, id).await?;
    let ended = extra::end_pass(&state.db, id, Utc::now()).await.map_err(internal)?;
    if ended {
        tell_child(&state, &p, notices::pass_ended).await.map_err(internal)?;
        push_remaining(&state, id).await.map_err(internal)?;
    }
    Ok(Json(serde_json::json!({ "ended": ended })))
}

// ── preview ──────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct PreviewQuery {
    pub minutes: i32,
}

/// `GET /profiles/{id}/extra-preview?minutes=N` — where today's allowed hours
/// would end if this much time were added.
pub async fn preview(State(state): State<Arc<AppState>>, Path(id): Path<Uuid>, Query(q): Query<PreviewQuery>) -> ApiResult {
    profile(&state, id).await?;
    let preview = extra::preview(&state.db, id, q.minutes.clamp(-1440, 1440), Utc::now()).await.map_err(internal)?;
    Ok(Json(serde_json::json!(preview)))
}

// ── requests ─────────────────────────────────────────────────────────────────

/// `GET /time-requests` — what children asked for today and nobody answered yet.
pub async fn list_requests(State(state): State<Arc<AppState>>) -> ApiResult {
    let requests = extra::pending_requests(&state.db, Utc::now()).await.map_err(internal)?;
    Ok(Json(serde_json::json!({ "requests": requests })))
}

#[derive(Deserialize)]
pub struct DecideBody {
    /// `extra`, `pass` or `decline`.
    pub action: String,
    /// Default: what the child asked for.
    pub minutes: Option<u32>,
    /// Move today's allowed hours so the extra time can be used (default yes).
    pub extend_window: Option<bool>,
}

/// `POST /time-requests/{id}/decide`
pub async fn decide(State(state): State<Arc<AppState>>, Path(id): Path<String>, Json(body): Json<DecideBody>) -> ApiResult {
    let answer = match body.action.as_str() {
        "extra" => extra::Answer::Extra,
        "pass" => extra::Answer::Pass,
        "decline" => extra::Answer::Decline,
        _ => return Err(refused(StatusCode::BAD_REQUEST, "action must be extra, pass or decline", "bad_action")),
    };
    if body.minutes.is_some_and(|m| !(1..=1440).contains(&m)) {
        return Err(refused(StatusCode::BAD_REQUEST, "minutes must be between 1 and 1440", "bad_minutes"));
    }
    let outcome = extra::decide_request(&state.db, &id, answer, body.minutes, body.extend_window.unwrap_or(true), Utc::now())
        .await
        .map_err(internal)?;
    let (request, minutes, granted) = match outcome {
        Ok(done) => done,
        Err(extra::NotDecided::NotWaiting) => {
            return Err(refused(StatusCode::CONFLICT, "this request is not waiting any more", "not_waiting"));
        }
        Err(extra::NotDecided::GroupHasNoTime) => {
            return Err(refused(StatusCode::CONFLICT, "this group has no time limit to extend today", "group_no_time"));
        }
    };
    let p = profile(&state, request.profile_id).await?;
    match answer {
        // the agent announces the added time itself
        extra::Answer::Extra => {
            bump_and_propagate(&state, p.id).await.map_err(internal)?;
        }
        extra::Answer::Pass => {
            tell_child(&state, &p, |lang| notices::pass_given(lang, minutes)).await.map_err(internal)?;
            push_remaining(&state, p.id).await.map_err(internal)?;
        }
        extra::Answer::Decline => {
            tell_child(&state, &p, notices::request_declined).await.map_err(internal)?;
            push_remaining(&state, p.id).await.map_err(internal)?;
        }
    }
    Ok(Json(serde_json::json!({ "minutes": minutes, "window_ends_at": granted.window_ends_at })))
}

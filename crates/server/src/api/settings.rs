//! Settings of the whole installation (#60): on the community server one set for
//! the family, on the cloud one set per family (its own schema). Any admin may
//! read and change them.

use axum::{extract::State, http::StatusCode, Json};
use serde::Deserialize;
use std::sync::Arc;

use crate::db;
use crate::state::AppState;

use super::auth::internal;

type ApiError = (StatusCode, Json<serde_json::Value>);

async fn current(state: &AppState) -> Result<serde_json::Value, ApiError> {
    Ok(serde_json::json!({
        "timezone": db::get_timezone(&state.db).await.map_err(internal)?,
        "auto_update_agents": db::get_auto_update_agents(&state.db).await.map_err(internal)?,
    }))
}

pub async fn get_settings(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Ok(Json(current(&state).await?))
}

/// Fields left out are not changed.
#[derive(Deserialize)]
pub struct PatchSettingsBody {
    pub timezone: Option<String>,
    pub auto_update_agents: Option<bool>,
}

pub async fn patch_settings(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PatchSettingsBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if let Some(tz) = &body.timezone {
        if tz.parse::<chrono_tz::Tz>().is_err() {
            return Err((
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({ "error": "Invalid timezone" })),
            ));
        }
        db::set_timezone(&state.db, tz).await.map_err(internal)?;
    }
    if let Some(on) = body.auto_update_agents {
        db::set_auto_update_agents(&state.db, on).await.map_err(internal)?;
        if on {
            // Agents already connected don't wait for the next periodic pass.
            crate::auto_update::sweep(&state).await;
        }
    }
    Ok(Json(current(&state).await?))
}

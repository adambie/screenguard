use crate::release_check::{server_outdated, SERVER_VERSION};
use axum::{extract::{Extension, State}, http::StatusCode, Json};
use chrono::Utc;
use jsonwebtoken::{encode, EncodingKey, Header};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::db;
use crate::state::{AppState, DEFAULT_TENANT};

#[derive(Deserialize)]
pub struct AuthRequest {
    pub username: String,
    pub password: String,
}

#[derive(Deserialize)]
pub struct SetupBody {
    pub username: String,
    pub password: String,
    pub timezone: Option<String>,
    /// The administrator's choice at setup (#60); absent from older clients ⇒ off.
    #[serde(default)]
    pub auto_update_agents: Option<bool>,
}

#[derive(Serialize)]
pub struct LoginResponse {
    pub token: String,
    pub expires_at: String,
    /// The password was set by another admin; it must be changed before anything else.
    pub must_change_password: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Claims {
    pub sub: String,        // admin user id
    pub exp: usize,
    pub tenant_id: String,  // "default" for homelab; cloud sets per-tenant value
}

/// The server's version, the latest release it knows of (checked hourly, null
/// until then) and whether that is newer than the server.
pub async fn version(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    let latest = state.latest_agent_release.read().await.clone();
    Json(serde_json::json!({
        "version": SERVER_VERSION,
        "update_available": server_outdated(SERVER_VERSION, latest.as_deref()),
        "latest": latest,
    }))
}

pub async fn status(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let count = db::admin_count(&state.db).await.map_err(internal)?;
    Ok(Json(serde_json::json!({ "setup_needed": count == 0 })))
}

pub async fn setup(
    State(state): State<Arc<AppState>>,
    Json(body): Json<SetupBody>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, Json<serde_json::Value>)> {
    let count = db::admin_count(&state.db).await.map_err(internal)?;
    if count > 0 {
        return Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": "Admin account already exists" })),
        ));
    }
    if body.username.is_empty() || body.password.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Username and password are required" })),
        ));
    }

    let hash = hash_password(&body.password).map_err(internal)?;
    db::create_admin(&state.db, &body.username, &hash, false).await.map_err(internal)?;

    if let Some(tz) = &body.timezone {
        if tz.parse::<chrono_tz::Tz>().is_ok() {
            let _ = db::set_timezone(&state.db, tz).await;
        }
    }
    if let Some(on) = body.auto_update_agents {
        db::set_auto_update_agents(&state.db, on).await.map_err(internal)?;
    }

    Ok((StatusCode::CREATED, Json(serde_json::json!({ "message": "Admin account created" }))))
}

pub async fn login(
    State(state): State<Arc<AppState>>,
    Json(body): Json<AuthRequest>,
) -> Result<Json<LoginResponse>, (StatusCode, Json<serde_json::Value>)> {
    let admin = db::get_admin_by_username(&state.db, &body.username)
        .await.map_err(internal)?
        .ok_or_else(|| (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "error": "Invalid credentials" }))))?;

    let valid = verify_password(&body.password, &admin.password_hash).map_err(internal)?;
    if !valid {
        return Err((StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "error": "Invalid credentials" }))));
    }

    let expiry_secs = state.jwt_expiry_hours * 3600;
    let exp = (Utc::now().timestamp() as usize) + expiry_secs as usize;
    let expires_at = chrono::DateTime::<Utc>::from_timestamp(exp as i64, 0)
        .unwrap_or_default()
        .to_rfc3339();

    let claims = Claims { sub: admin.id.to_string(), exp, tenant_id: DEFAULT_TENANT.to_string() };
    let token = encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(state.jwt_secret.as_bytes()),
    ).map_err(internal)?;

    Ok(Json(LoginResponse { token, expires_at, must_change_password: admin.must_change_password }))
}

pub fn hash_password(password: &str) -> anyhow::Result<String> {
    use argon2::{password_hash::{rand_core::OsRng, PasswordHasher, SaltString}, Argon2};
    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("Hash error: {e}"))?
        .to_string();
    Ok(hash)
}

pub fn verify_password(password: &str, hash: &str) -> anyhow::Result<bool> {
    use argon2::{password_hash::{PasswordHash, PasswordVerifier}, Argon2};
    let parsed = PasswordHash::new(hash).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(Argon2::default().verify_password(password.as_bytes(), &parsed).is_ok())
}

pub fn internal<E: std::fmt::Display>(e: E) -> (StatusCode, Json<serde_json::Value>) {
    tracing::error!("Internal error: {e}");
    (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": "Internal server error" })))
}

pub fn not_found() -> (StatusCode, Json<serde_json::Value>) {
    (StatusCode::NOT_FOUND, Json(serde_json::json!({ "error": "Not found" })))
}

pub async fn get_me(
    State(state): State<Arc<AppState>>,
    Extension(claims): Extension<Claims>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let id: uuid::Uuid = claims.sub.parse()
        .map_err(|_| (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "error": "Invalid token" }))))?;
    let admin = db::get_admin_user_by_id(&state.db, id)
        .await.map_err(internal)?
        .ok_or_else(not_found)?;
    // The timezone belongs to the installation (settings); it stays in this
    // response because released mobile apps read it from here.
    let timezone = db::get_timezone(&state.db).await.map_err(internal)?;
    Ok(Json(serde_json::json!({
        "id": admin.id,
        "username": admin.username,
        "timezone": timezone,
        "must_change_password": admin.must_change_password,
    })))
}

#[derive(Deserialize)]
pub struct PatchMeBody {
    pub timezone: Option<String>,
}

pub async fn patch_me(
    State(state): State<Arc<AppState>>,
    Json(body): Json<PatchMeBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    // The timezone is installation-wide, not per admin. New clients use PATCH
    // /settings; this stays for released mobile apps.
    if let Some(tz) = &body.timezone {
        if tz.parse::<chrono_tz::Tz>().is_err() {
            return Err((StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({ "error": "Invalid timezone" }))));
        }
        db::set_timezone(&state.db, tz).await.map_err(internal)?;
    }
    Ok(Json(serde_json::json!({ "message": "Profile updated" })))
}

#[derive(Deserialize)]
pub struct ChangePasswordBody {
    /// Always required, including the forced change after a reset: otherwise any
    /// session still open on the account (e.g. a kid on a parent's logged-in
    /// browser) could pick the new password instead of the holder.
    pub current_password: String,
    pub new_password: String,
}

pub async fn change_password(
    State(state): State<Arc<AppState>>,
    Extension(claims): Extension<Claims>,
    Json(body): Json<ChangePasswordBody>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let id: uuid::Uuid = claims.sub.parse()
        .map_err(|_| (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "error": "Invalid token" }))))?;
    let admin = db::get_admin_user_by_id(&state.db, id)
        .await.map_err(internal)?
        .ok_or_else(not_found)?;

    if body.new_password.is_empty() {
        return Err((StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "New password is required" }))));
    }
    if !verify_password(&body.current_password, &admin.password_hash).map_err(internal)? {
        return Err((StatusCode::FORBIDDEN, Json(serde_json::json!({
            "error": "Current password is incorrect",
            "code": "wrong_password",
        }))));
    }

    let hash = hash_password(&body.new_password).map_err(internal)?;
    db::update_admin_password(&state.db, id, &hash, false).await.map_err(internal)?;
    Ok(Json(serde_json::json!({ "message": "Password changed" })))
}

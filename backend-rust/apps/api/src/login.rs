//! `POST /api/admin/auth/verify`: the call the frontend's NextAuth
//! `authorize()` makes, `pre-login` and the 2FA step `verify-2fa`. Same answers
//! as the legacy routes.

use std::{net::SocketAddr, sync::Arc};

use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use salfanet_domain::audit::{self, Entry};
use salfanet_platform::time::now_utc_ms;
use serde_json::{Value, json};
use sqlx::Row;

use crate::{
    AppState,
    body::{Body, text},
    rate_limit::{self, Preset},
    totp,
};

/// `RateLimitPresets.auth`: 10 per 15 minutes.
const AUTH: Preset = Preset {
    max: 10,
    window_ms: 900_000,
};

fn reply(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn invalid() -> Response {
    reply(
        StatusCode::UNAUTHORIZED,
        json!({ "error": "Invalid username or password" }),
    )
}

pub async fn verify(
    state: State<Arc<AppState>>,
    peer: ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    bytes: Bytes,
) -> Response {
    handle(state, peer, headers, uri, bytes, false).await
}

/// `POST /api/admin/auth/pre-login`: the login page checks the credentials
/// here before it calls NextAuth. An account with 2FA gets a token that is
/// good for ten minutes and is spent by `verify-2fa`.
pub async fn pre_login(
    state: State<Arc<AppState>>,
    peer: ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    bytes: Bytes,
) -> Response {
    handle(state, peer, headers, uri, bytes, true).await
}

async fn handle(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    bytes: Bytes,
    pre: bool,
) -> Response {
    if state.limiter.limited(
        &headers,
        Some(peer.ip()),
        uri.path(),
        AUTH,
        rate_limit::now_ms(),
    ) {
        return reply(
            StatusCode::TOO_MANY_REQUESTS,
            json!({ "success": false, "error": "Too many requests. Please try again later." }),
        );
    }
    let failure = || {
        reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": "Authentication error" }),
        )
    };
    let Some(body) = Body::parse(&bytes) else {
        return failure();
    };
    let (Ok(username), Ok(password)) = (text(&body, "username"), text(&body, "password")) else {
        return failure();
    };
    let (Some(username), Some(password)) = (username, password) else {
        return reply(
            StatusCode::BAD_REQUEST,
            json!({ "error": "Username and password are required" }),
        );
    };

    let row = sqlx::query(
        "SELECT id, username, email, name, CAST(role AS CHAR) AS role, password, isActive,
                twoFactorEnabled, twoFactorSecret
           FROM admin_users WHERE username = ?",
    )
    .bind(&username)
    .fetch_optional(&state.pool)
    .await;
    let row = match row {
        Ok(Some(row)) => row,
        Ok(None) => return invalid(),
        Err(error) => {
            tracing::error!(%error, "login lookup failed");
            return failure();
        }
    };
    let get = |name: &str| row.try_get::<Option<String>, _>(name).ok().flatten();
    let (Some(id), Some(user), Some(hash)) = (get("id"), get("username"), get("password")) else {
        return failure();
    };
    if !row.try_get::<bool, _>("isActive").unwrap_or(false) {
        return reply(
            StatusCode::UNAUTHORIZED,
            json!({ "error": "Account is inactive" }),
        );
    }
    // bcrypt is slow on purpose; keep it off the async workers.
    let valid = tokio::task::spawn_blocking(move || bcrypt::verify(password, &hash))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(false);
    if !valid {
        return invalid();
    }
    let two_factor = row.try_get::<bool, _>("twoFactorEnabled").unwrap_or(false)
        && get("twoFactorSecret").is_some_and(|s| !s.is_empty());
    if two_factor && pre {
        let token = uuid::Uuid::new_v4().simple().to_string();
        let created = now_utc_ms();
        let inserted = sqlx::query(
            "INSERT INTO admin_two_factor_pending (id, token, userId, expiresAt, createdAt)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(uuid::Uuid::new_v4().simple().to_string())
        .bind(&token)
        .bind(&id)
        .bind(created + chrono::Duration::minutes(10))
        .bind(created)
        .execute(&state.pool)
        .await;
        if let Err(error) = inserted {
            tracing::error!(%error, "cannot save the 2FA token");
            return failure();
        }
        return Json(json!({ "requires2FA": true, "token": token })).into_response();
    }
    if two_factor {
        return reply(
            StatusCode::FORBIDDEN,
            json!({ "error": "2FA required", "requires2FA": true }),
        );
    }

    if pre {
        return Json(json!({ "requires2FA": false })).into_response();
    }
    if let Err(error) = sqlx::query("UPDATE admin_users SET lastLogin = ? WHERE id = ?")
        .bind(now_utc_ms())
        .bind(&id)
        .execute(&state.pool)
        .await
    {
        tracing::error!(%error, "cannot save lastLogin");
        return failure();
    }
    let role = get("role");
    audit::record(
        &state.pool,
        Entry {
            username: &user,
            role: role.as_deref(),
            action: "LOGIN",
            description: format!("User logged in: {user} ({})", role.as_deref().unwrap_or("")),
            module: "auth",
            ip_address: None,
            metadata: None,
        },
    )
    .await;
    Json(json!({
        "id": id,
        "username": user,
        "email": get("email"),
        "name": get("name"),
        "role": role,
    }))
    .into_response()
}

/// `POST /api/admin/auth/verify-2fa`: the second step. Spends the token that
/// `pre-login` issued, checks the authenticator code and returns the user for
/// NextAuth, like `verify` does.
pub async fn verify_2fa(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    bytes: Bytes,
) -> Response {
    if state.limiter.limited(
        &headers,
        Some(peer.ip()),
        uri.path(),
        AUTH,
        rate_limit::now_ms(),
    ) {
        return reply(
            StatusCode::TOO_MANY_REQUESTS,
            json!({ "success": false, "error": "Too many requests. Please try again later." }),
        );
    }
    let failure = || {
        reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": "Authentication error" }),
        )
    };
    let Some(body) = Body::parse(&bytes) else {
        return failure();
    };
    if !body.has("tfaToken") || !body.has("tfaCode") {
        return reply(
            StatusCode::BAD_REQUEST,
            json!({ "error": "tfaToken and tfaCode are required" }),
        );
    }
    // A token that is not a string is refused by the database layer of the legacy route: a 500.
    let Ok(Some(token)) = text(&body, "tfaToken") else {
        return failure();
    };
    let expired = || {
        reply(
            StatusCode::UNAUTHORIZED,
            json!({ "error": "2FA session expired. Please log in again." }),
        )
    };
    let pending =
        sqlx::query("SELECT userId, expiresAt FROM admin_two_factor_pending WHERE token = ?")
            .bind(&token)
            .fetch_optional(&state.pool)
            .await;
    let pending = match pending {
        Ok(Some(row)) => row,
        Ok(None) => return expired(),
        Err(error) => {
            tracing::error!(%error, "2FA token lookup failed");
            return failure();
        }
    };
    let (Ok(user_id), Ok(expires_at)) = (
        pending.try_get::<String, _>("userId"),
        pending.try_get::<chrono::NaiveDateTime, _>("expiresAt"),
    ) else {
        return failure();
    };
    if expires_at < now_utc_ms() {
        return expired();
    }
    let user = sqlx::query(
        "SELECT id, username, email, name, CAST(role AS CHAR) AS role, isActive, twoFactorSecret
           FROM admin_users WHERE id = ?",
    )
    .bind(&user_id)
    .fetch_optional(&state.pool)
    .await;
    let user = match user {
        Ok(user) => user,
        Err(error) => {
            tracing::error!(%error, "2FA user lookup failed");
            return failure();
        }
    };
    let get = |row: &sqlx::mysql::MySqlRow, name: &str| {
        row.try_get::<Option<String>, _>(name).ok().flatten()
    };
    let secret = user
        .as_ref()
        .and_then(|row| get(row, "twoFactorSecret"))
        .filter(|s| !s.is_empty());
    let (Some(user), Some(secret)) = (user, secret) else {
        return reply(
            StatusCode::UNAUTHORIZED,
            json!({ "error": "Invalid 2FA session." }),
        );
    };
    if !user.try_get::<bool, _>("isActive").unwrap_or(false) {
        return reply(
            StatusCode::UNAUTHORIZED,
            json!({ "error": "Account is inactive" }),
        );
    }
    // `tfaCode.replace(/\s/g, '')` throws on anything that is not a string.
    let Ok(Some(code)) = text(&body, "tfaCode") else {
        return failure();
    };
    let code: String = code
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '\u{feff}')
        .collect();
    let now = u64::try_from(now_utc_ms().and_utc().timestamp()).unwrap_or(0);
    match totp::valid(&secret, &code, now) {
        Err(()) => return failure(),
        Ok(false) => {
            return reply(
                StatusCode::UNAUTHORIZED,
                json!({ "error": "Invalid authenticator code. Please try again." }),
            );
        }
        Ok(true) => {}
    }
    if let Err(error) = sqlx::query("DELETE FROM admin_two_factor_pending WHERE token = ?")
        .bind(&token)
        .execute(&state.pool)
        .await
    {
        tracing::error!(%error, "cannot spend the 2FA token");
        return failure();
    }
    let (Some(id), Some(username)) = (get(&user, "id"), get(&user, "username")) else {
        return failure();
    };
    if let Err(error) = sqlx::query("UPDATE admin_users SET lastLogin = ? WHERE id = ?")
        .bind(now_utc_ms())
        .bind(&id)
        .execute(&state.pool)
        .await
    {
        tracing::error!(%error, "cannot save lastLogin");
        return failure();
    }
    let role = get(&user, "role");
    audit::record(
        &state.pool,
        Entry {
            username: &username,
            role: role.as_deref(),
            action: "LOGIN",
            description: format!(
                "User logged in (2FA): {username} ({})",
                role.as_deref().unwrap_or("")
            ),
            module: "auth",
            ip_address: None,
            metadata: None,
        },
    )
    .await;
    Json(json!({
        "id": id,
        "username": username,
        "email": get(&user, "email"),
        "name": get(&user, "name"),
        "role": role,
    }))
    .into_response()
}

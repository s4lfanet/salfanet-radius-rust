//! `/api/{admin,agent,collector,customer,technician}/push-token`: each app registers its FCM token and removes it on
//! sign-out. The five routes differ in how the caller signs in, the table, and a few error texts.
//!
//! Only the storage is here. Sending FCM is not in Rust; the legacy backend reads the same tables when it pushes.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::Utc;
use salfanet_auth::AuthError;
use serde_json::{Value, json};
use sqlx::{MySql, QueryBuilder};

use crate::{
    AppState,
    admin::admin_session,
    body::{Body, truthy},
    collector::{INTERNAL, cookie_of, signed_in},
    collector_setoran::now_ms,
    error::ApiError,
    query::Params,
};

/// The table of one app and its owner column.
struct Store {
    table: &'static str,
    owner: &'static str,
    /// What a token of white space alone is answered with.
    blank: &'static str,
}

const ADMIN: Store = Store {
    table: "admin_push_tokens",
    owner: "adminId",
    blank: INTERNAL,
};
const AGENT: Store = Store {
    table: "agent_push_tokens",
    owner: "agentId",
    blank: INTERNAL,
};
const COLLECTOR: Store = Store {
    table: "collector_push_tokens",
    owner: "collectorId",
    blank: INTERNAL,
};
/// The customer route passes the thrown error's text on. Where that is Prisma's or V8's text, Rust says
/// "Internal server error" instead.
const CUSTOMER: Store = Store {
    table: "customer_push_tokens",
    owner: "userId",
    blank: "Invalid FCM token",
};
const TECHNICIAN: Store = Store {
    table: "technician_push_tokens",
    owner: "technicianId",
    blank: INTERNAL,
};

/// `String.prototype.trim`: Unicode white space, plus the byte order mark, minus U+0085.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'))
}

fn failed() -> ApiError {
    ApiError::Message(INTERNAL.to_owned())
}

fn authorization(headers: &HeaderMap) -> &str {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
}

async fn collector_id(state: &AppState, headers: &HeaderMap) -> Result<String, ApiError> {
    signed_in(state, headers)
        .await
        .map(|c| c.id)
        .map_err(|_| ApiError::Unauthorized)
}

async fn technician_id(state: &AppState, headers: &HeaderMap) -> Result<String, ApiError> {
    state
        .auth
        .technician(cookie_of(headers))
        .await
        .map(|t| t.id)
        .map_err(|_| ApiError::Unauthorized)
}

/// `requireAgentAuth`: `{ error }`, with its own text for a missing header.
async fn agent_id(state: &AppState, headers: &HeaderMap) -> Result<String, ApiError> {
    let value = authorization(headers);
    let refuse = |text: &str| ApiError::Rejected(StatusCode::UNAUTHORIZED, text.to_owned());
    if value.strip_prefix("Bearer ").is_none_or(str::is_empty) {
        return Err(refuse("Authorization header required"));
    }
    match state.auth.agent(value).await {
        Ok(agent) => Ok(agent.id),
        Err(AuthError::Unauthenticated) => Err(refuse("Invalid or expired token")),
        Err(error) => Err(error.into()),
    }
}

/// This route's own check, stricter than the shared one: the first "Bearer " is cut out as written, and the session
/// must be verified.
async fn customer_id(state: &AppState, headers: &HeaderMap) -> Result<String, ApiError> {
    let token = authorization(headers).replacen("Bearer ", "", 1);
    if token.is_empty() {
        return Err(ApiError::Unauthorized);
    }
    sqlx::query_scalar(
        "SELECT userId FROM customer_sessions WHERE token = ? AND verified = 1 AND expiresAt >= ? LIMIT 1",
    )
    .bind(token)
    .bind(Utc::now().naive_utc())
    .fetch_optional(&state.pool)
    .await
    .map_err(|_| failed())?
    .ok_or(ApiError::Unauthorized)
}

/// `{ token, platform? }`
async fn store(
    state: &AppState,
    store: &Store,
    owner: &str,
    bytes: &[u8],
) -> Result<Response, ApiError> {
    let body = Body::parse(bytes).ok_or_else(failed)?;
    let Some(token) = body
        .get("token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
    else {
        return Ok((
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": "token is required" })),
        )
            .into_response());
    };
    let token = js_trim(token);
    if token.is_empty() {
        return Err(ApiError::Message(store.blank.to_owned()));
    }
    // `platform || 'android'`; a truthy value that is not a string is refused by the legacy database layer.
    let platform = match body.get("platform").filter(|v| truthy(v)) {
        None => "android",
        Some(v) => v.as_str().ok_or_else(failed)?,
    };

    let now = now_ms();
    let mut query = QueryBuilder::<MySql>::new("INSERT INTO ");
    query
        .push(store.table)
        .push(" (id, ")
        .push(store.owner)
        .push(", token, platform, createdAt, lastUsedAt) VALUES (");
    let mut values = query.separated(", ");
    values
        .push_bind(uuid::Uuid::new_v4().to_string())
        .push_bind(owner)
        .push_bind(token)
        .push_bind(platform)
        .push_bind(now)
        .push_bind(now);
    query
        .push(") ON DUPLICATE KEY UPDATE ")
        .push(store.owner)
        .push(" = ")
        .push_bind(owner)
        .push(", platform = ")
        .push_bind(platform)
        .push(", lastUsedAt = ")
        .push_bind(now);
    query
        .build()
        .execute(&state.pool)
        .await
        .map_err(|_| failed())?;
    Ok(Json(json!({ "success": true })).into_response())
}

/// `?token=`: without one, every phone of this owner.
async fn erase(
    state: &AppState,
    store: &Store,
    owner: &str,
    raw: Option<&str>,
) -> Result<Json<Value>, ApiError> {
    let params = Params::parse(raw);
    let mut query = QueryBuilder::<MySql>::new("DELETE FROM ");
    query
        .push(store.table)
        .push(" WHERE ")
        .push(store.owner)
        .push(" = ")
        .push_bind(owner);
    if let Some(token) = params.get("token").map(js_trim).filter(|t| !t.is_empty()) {
        query.push(" AND token = ").push_bind(token.to_owned());
    }
    let removed = query
        .build()
        .execute(&state.pool)
        .await
        .map_err(|_| failed())?
        .rows_affected();
    Ok(Json(json!({ "success": true, "removed": removed })))
}

pub async fn admin(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    let owner = admin_session(&state, &headers).await?.id;
    store(&state, &ADMIN, &owner, &bytes).await
}

pub async fn remove_admin(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    let owner = admin_session(&state, &headers).await?.id;
    erase(&state, &ADMIN, &owner, raw.as_deref()).await
}

pub async fn agent(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    let owner = agent_id(&state, &headers).await?;
    store(&state, &AGENT, &owner, &bytes).await
}

pub async fn remove_agent(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    let owner = agent_id(&state, &headers).await?;
    erase(&state, &AGENT, &owner, raw.as_deref()).await
}

pub async fn collector(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    let owner = collector_id(&state, &headers).await?;
    store(&state, &COLLECTOR, &owner, &bytes).await
}

pub async fn remove_collector(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    let owner = collector_id(&state, &headers).await?;
    erase(&state, &COLLECTOR, &owner, raw.as_deref()).await
}

pub async fn customer(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    let owner = customer_id(&state, &headers).await?;
    store(&state, &CUSTOMER, &owner, &bytes).await
}

pub async fn remove_customer(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    let owner = customer_id(&state, &headers).await?;
    erase(&state, &CUSTOMER, &owner, raw.as_deref()).await
}

pub async fn technician(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    let owner = technician_id(&state, &headers).await?;
    store(&state, &TECHNICIAN, &owner, &bytes).await
}

pub async fn remove_technician(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    let owner = technician_id(&state, &headers).await?;
    erase(&state, &TECHNICIAN, &owner, raw.as_deref()).await
}

#[cfg(test)]
mod tests {
    use super::js_trim;

    #[test]
    fn trims_like_javascript() {
        assert_eq!(js_trim("  a b \n\t"), "a b");
        assert_eq!(js_trim("\u{feff}\u{a0}x\u{3000}"), "x");
        assert_eq!(js_trim("\u{85}x"), "\u{85}x");
        assert_eq!(js_trim("   "), "");
    }
}

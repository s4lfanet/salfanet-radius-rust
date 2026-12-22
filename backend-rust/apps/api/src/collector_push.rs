//! `/api/collector/push-token`: the collector app registers its FCM token and removes it on sign-out.
//!
//! Only the storage is here. Sending FCM is not in Rust; the legacy backend reads the same table when it pushes.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use sqlx::{MySql, QueryBuilder};

use crate::{
    AppState,
    body::{Body, truthy},
    collector::{INTERNAL, signed_in},
    collector_setoran::now_ms,
    error::ApiError,
    query::Params,
};

/// `String.prototype.trim`: Unicode white space, plus the byte order mark, minus U+0085.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'))
}

/// The legacy route answers every failure with `{ success: false, error }`.
async fn collector_id(state: &AppState, headers: &HeaderMap) -> Result<String, ApiError> {
    signed_in(state, headers)
        .await
        .map(|c| c.id)
        .map_err(|_| ApiError::Unauthorized)
}

/// `POST /api/collector/push-token`: `{ token, platform? }`
pub async fn register(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    let collector = collector_id(&state, &headers).await?;
    let failed = || ApiError::Message(INTERNAL.to_owned());
    let body = Body::parse(&bytes).ok_or_else(failed)?;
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
        return Err(failed());
    }
    // `platform || 'android'`; a truthy value that is not a string is refused by the legacy database layer.
    let platform = match body.get("platform").filter(|v| truthy(v)) {
        None => "android",
        Some(v) => v.as_str().ok_or_else(failed)?,
    };

    let now = now_ms();
    sqlx::query(
        "INSERT INTO collector_push_tokens (id, collectorId, token, platform, createdAt, lastUsedAt)
         VALUES (?, ?, ?, ?, ?, ?)
         ON DUPLICATE KEY UPDATE collectorId = ?, platform = ?, lastUsedAt = ?",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(&collector)
    .bind(token)
    .bind(platform)
    .bind(now)
    .bind(now)
    .bind(&collector)
    .bind(platform)
    .bind(now)
    .execute(&state.pool)
    .await
    .map_err(|_| failed())?;
    Ok(Json(json!({ "success": true })).into_response())
}

/// `DELETE /api/collector/push-token?token=...`: without a token, every phone of this collector.
pub async fn remove(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    let collector = collector_id(&state, &headers).await?;
    let params = Params::parse(raw.as_deref());
    let mut query =
        QueryBuilder::<MySql>::new("DELETE FROM collector_push_tokens WHERE collectorId = ");
    query.push_bind(&collector);
    if let Some(token) = params.get("token").map(js_trim).filter(|t| !t.is_empty()) {
        query.push(" AND token = ");
        query.push_bind(token.to_owned());
    }
    let removed = query
        .build()
        .execute(&state.pool)
        .await
        .map_err(|_| ApiError::Message(INTERNAL.to_owned()))?
        .rows_affected();
    Ok(Json(json!({ "success": true, "removed": removed })))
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

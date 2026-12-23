//! `POST /api/pppoe/users/{id}/sync-radius`: writes one customer's RADIUS rows again from the customer record.
//!
//! The legacy route then rewrites FreeRADIUS `clients.conf` from the router table and restarts it when that changed.
//! Customer rows are read by FreeRADIUS from SQL on every login, so nothing is restarted here; router changes are
//! still applied by the legacy backend.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row};

use crate::{AppState, admin::require, collector_setoran::now_ms, error::ApiError};

pub async fn sync_radius(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["customers.edit"]).await?;
    let synced = write(&state.pool, &id).await.map_err(|error| {
        tracing::error!(%error, "RADIUS sync failed");
        ApiError::Failed("Internal server error")
    })?;
    let Some((username, router)) = synced else {
        return Err(ApiError::Rejected(
            StatusCode::NOT_FOUND,
            "User tidak ditemukan not found".to_owned(),
        ));
    };
    let scope = router.map_or_else(|| " (global)".to_owned(), |id| format!(" (NAS: {id})"));
    Ok(Json(json!({
        "success": true,
        "message": format!("{username} berhasil di-sync ke RADIUS{scope}"),
    })))
}

/// Returns the user name and router, or `None` when there is no such customer.
async fn write(
    pool: &MySqlPool,
    id: &str,
) -> Result<Option<(String, Option<String>)>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let row = sqlx::query(
        "SELECT u.username, u.password, u.routerId, u.ipAddress, p.groupName
           FROM pppoe_users u LEFT JOIN pppoe_profiles p ON p.id = u.profileId
          WHERE u.id = ?",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let username: String = row.try_get("username")?;
    let password: String = row.try_get("password")?;
    let router = row
        .try_get::<Option<String>, _>("routerId")?
        .filter(|r| !r.is_empty());
    let address = row
        .try_get::<Option<String>, _>("ipAddress")?
        .filter(|a| !a.is_empty());
    let group: Option<String> = row.try_get("groupName")?;

    // Without a router the rows of every NAS are replaced; with one, only that router's.
    sqlx::query(
        "DELETE FROM radcheck WHERE username = ? AND attribute = 'Cleartext-Password'
            AND (? IS NULL OR nas_identifier = ?)",
    )
    .bind(&username)
    .bind(&router)
    .bind(&router)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO radcheck (username, attribute, op, value, nas_identifier)
         VALUES (?, 'Cleartext-Password', ':=', ?, ?)",
    )
    .bind(&username)
    .bind(&password)
    .bind(&router)
    .execute(&mut *tx)
    .await?;

    sqlx::query(
        "DELETE FROM radusergroup WHERE username = ? AND (? IS NULL OR nas_identifier = ?)",
    )
    .bind(&username)
    .bind(&router)
    .bind(&router)
    .execute(&mut *tx)
    .await?;
    if let Some(group) = group {
        sqlx::query(
            "INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES (?, ?, 0, ?)",
        )
        .bind(&username)
        .bind(&group)
        .bind(&router)
        .execute(&mut *tx)
        .await?;
    }

    sqlx::query("DELETE FROM radreply WHERE username = ? AND (? IS NULL OR nas_identifier = ?)")
        .bind(&username)
        .bind(&router)
        .bind(&router)
        .execute(&mut *tx)
        .await?;
    if let Some(address) = address {
        sqlx::query(
            "INSERT INTO radreply (username, attribute, op, value, nas_identifier)
             VALUES (?, 'Framed-IP-Address', ':=', ?, ?)",
        )
        .bind(&username)
        .bind(&address)
        .bind(&router)
        .execute(&mut *tx)
        .await?;
    }

    let now = now_ms();
    sqlx::query(
        "UPDATE pppoe_users SET syncedToRadius = 1, lastSyncAt = ?, updatedAt = ? WHERE id = ?",
    )
    .bind(now)
    .bind(now)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some((username, router)))
}

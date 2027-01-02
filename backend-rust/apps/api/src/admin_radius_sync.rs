//! `GET`/`POST /api/admin/pppoe/radius-sync` (failed syncs, the drift report, retry by hand) and
//! `POST /api/admin/pppoe/sync-all-radius`.
//!
//! One deliberate difference from the legacy sync-all: it writes sign-in rows for every customer whatever their
//! status, which lets stopped and blocked customers sign in again and lifts isolation. Here only active and
//! isolated customers get rows, and an isolated one gets the `isolir` group.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use axum::{
    Json,
    body::Bytes,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
};
use chrono::{Duration, NaiveDateTime};
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row};
use uuid::Uuid;

use crate::{
    AppState, admin::require, body::truthy, collector::iso, collector_setoran::now_ms,
    error::ApiError, query::Params,
};

const FAILED: ApiError = ApiError::Failed("Internal server error");
const BACKOFF_MINUTES: [i64; 5] = [1, 5, 15, 30, 60];

fn failure(error: sqlx::Error) -> ApiError {
    tracing::error!(%error, "RADIUS sync administration failed");
    FAILED
}

async fn failed_syncs(pool: &MySqlPool) -> Result<Vec<Value>, sqlx::Error> {
    sqlx::query(
        "SELECT id, pppoe_user_id, username, sync_type, status, retry_count, max_retries, last_error,
                last_attempt_at, next_retry_at, failed_at, created_at
           FROM radius_sync_queue WHERE status IN ('FAILED', 'DEAD') ORDER BY updated_at DESC LIMIT 100",
    )
    .fetch_all(pool)
    .await?
    .iter()
    .map(|row| {
        let text = |name: &str| row.try_get::<String, _>(name);
        let at = |name: &str| {
            row.try_get::<Option<NaiveDateTime>, _>(name)
                .map(iso)
        };
        Ok(json!({
            "id": text("id")?,
            "pppoeUserId": text("pppoe_user_id")?,
            "username": text("username")?,
            "syncType": text("sync_type")?,
            "status": text("status")?,
            "retryCount": row.try_get::<i32, _>("retry_count")?,
            "maxRetries": row.try_get::<i32, _>("max_retries")?,
            "lastError": row.try_get::<Option<String>, _>("last_error")?,
            "lastAttemptAt": at("last_attempt_at")?,
            "nextRetryAt": at("next_retry_at")?,
            "failedAt": at("failed_at")?,
            "createdAt": at("created_at")?,
        }))
    })
    .collect()
}

struct Subscriber {
    id: String,
    username: String,
    password: String,
    address: Option<String>,
    group: Option<String>,
}

/// The value last written per username, and the usernames in the order first seen.
#[derive(Default)]
struct Radius {
    order: Vec<String>,
    tables: HashMap<String, Vec<&'static str>>,
    passwords: HashMap<String, String>,
    groups: HashMap<String, String>,
    addresses: HashMap<String, String>,
}

impl Radius {
    fn seen(&mut self, username: &str, table: &'static str) {
        let tables = self.tables.entry(username.to_owned()).or_insert_with(|| {
            self.order.push(username.to_owned());
            Vec::new()
        });
        if !tables.contains(&table) {
            tables.push(table);
        }
    }
}

async fn radius_rows(pool: &MySqlPool) -> Result<Radius, sqlx::Error> {
    let mut radius = Radius::default();
    let rows: Vec<(String, String, String)> =
        sqlx::query_as("SELECT username, attribute, value FROM radcheck ORDER BY id")
            .fetch_all(pool)
            .await?;
    for (username, attribute, value) in rows {
        radius.seen(&username, "radcheck");
        if attribute == "Cleartext-Password" {
            radius.passwords.insert(username, value);
        }
    }
    let rows: Vec<(String, String)> =
        sqlx::query_as("SELECT username, groupname FROM radusergroup ORDER BY id")
            .fetch_all(pool)
            .await?;
    for (username, group) in rows {
        radius.seen(&username, "radusergroup");
        radius.groups.insert(username, group);
    }
    let rows: Vec<(String, String, String)> =
        sqlx::query_as("SELECT username, attribute, value FROM radreply ORDER BY id")
            .fetch_all(pool)
            .await?;
    for (username, attribute, value) in rows {
        radius.seen(&username, "radreply");
        if attribute == "Framed-IP-Address" {
            radius.addresses.insert(username, value);
        }
    }
    Ok(radius)
}

/// Where the customer records and the RADIUS tables differ. Nothing is changed.
async fn reconcile(pool: &MySqlPool) -> Result<Value, sqlx::Error> {
    let users: Vec<Subscriber> = sqlx::query(
        "SELECT u.id, u.username, u.password, u.ipAddress, p.groupName
           FROM pppoe_users u LEFT JOIN pppoe_profiles p ON p.id = u.profileId ORDER BY u.id",
    )
    .fetch_all(pool)
    .await?
    .iter()
    .map(|row| {
        let filled = |name: &str| {
            row.try_get::<Option<String>, _>(name)
                .map(|v| v.filter(|v| !v.is_empty()))
        };
        Ok::<_, sqlx::Error>(Subscriber {
            id: row.try_get("id")?,
            username: row.try_get("username")?,
            password: row.try_get("password")?,
            address: filled("ipAddress")?,
            group: filled("groupName")?,
        })
    })
    .collect::<Result<_, _>>()?;
    let radius = radius_rows(pool).await?;

    let (mut missing, mut passwords, mut profiles, mut addresses) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for user in &users {
        if !radius.tables.contains_key(&user.username) {
            missing.push(json!({
                "pppoeUserId": user.id,
                "username": user.username,
                "reason": "User exists in SalfaNet but has no RADIUS entries",
            }));
            continue;
        }
        if radius.passwords.get(&user.username) != Some(&user.password) {
            passwords.push(json!({ "pppoeUserId": user.id, "username": user.username }));
        }
        let actual = radius.groups.get(&user.username);
        // A `fup-` group is put there by the fair-usage limit.
        if let Some(expected) = &user.group
            && actual != Some(expected)
            && !actual.is_some_and(|g| g.starts_with("fup-"))
        {
            profiles.push(json!({
                "pppoeUserId": user.id, "username": user.username,
                "expectedGroup": expected, "actualGroup": actual,
            }));
        }
        let actual = radius.addresses.get(&user.username);
        if let Some(expected) = &user.address
            && actual != Some(expected)
        {
            addresses.push(json!({
                "pppoeUserId": user.id, "username": user.username,
                "expectedIp": expected, "actualIp": actual.filter(|a| !a.is_empty()),
            }));
        }
    }

    let queued: HashSet<String> = sqlx::query_scalar(
        "SELECT username FROM radius_sync_queue
          WHERE sync_type = 'delete' AND status IN ('PENDING', 'FAILED', 'SYNCING')",
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect();
    let known: HashSet<&str> = users.iter().map(|u| u.username.as_str()).collect();
    let mut delete_queued = 0;
    let stale: Vec<Value> = radius
        .order
        .iter()
        .filter(|name| !known.contains(name.as_str()))
        .map(|name| {
            let waiting = queued.contains(name);
            delete_queued += usize::from(waiting);
            json!({
                "username": name,
                "tables": radius.tables.get(name),
                "category": if waiting { "delete_queued" } else { "unknown" },
                "hasDeleteQueueEntry": waiting,
            })
        })
        .collect();

    let critical = missing.len() + passwords.len();
    let warning = profiles.len() + addresses.len() + stale.len();
    let unknown = stale.len() - delete_queued;
    Ok(json!({
        "totalSalfaNetUsers": users.len(),
        "totalRadiusUsers": radius.order.len(),
        "missingInRadius": missing,
        "staleInRadius": stale,
        "mismatchPassword": passwords,
        "mismatchProfile": profiles,
        "mismatchIp": addresses,
        "summary": {
            "totalIssues": critical + warning,
            "criticalCount": critical,
            "warningCount": warning,
            "knownStaleCount": 0,
            "unknownStaleCount": unknown,
            "deleteQueuedCount": delete_queued,
        },
    }))
}

pub async fn report(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["customers.view"]).await?;
    if Params::parse(raw.as_deref()).get("action") == Some("reconcile") {
        return Ok(Json(reconcile(&state.pool).await.map_err(failure)?));
    }
    let syncs = failed_syncs(&state.pool).await.map_err(failure)?;
    let count = syncs.len();
    Ok(Json(json!({ "failedSyncs": syncs, "count": count })))
}

pub async fn retry(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["customers.edit"]).await?;
    let body: Value = serde_json::from_slice(&bytes).map_err(|_| FAILED)?;
    if body.is_null() {
        return Err(FAILED);
    }
    let Some(id) = body.get("queueId").filter(|v| truthy(v)) else {
        return Err(ApiError::Rejected(
            StatusCode::BAD_REQUEST,
            "queueId is required".to_owned(),
        ));
    };
    let now = now_ms();
    let changed = sqlx::query(
        "UPDATE radius_sync_queue SET status = 'PENDING', retry_count = 0, next_retry_at = ?,
                failed_at = NULL, last_error = NULL, updated_at = ? WHERE id = ?",
    )
    .bind(now)
    .bind(now)
    .bind(id.as_str().ok_or(FAILED)?)
    .execute(&state.pool)
    .await
    .map_err(failure)?;
    if changed.rows_affected() == 0 {
        return Err(FAILED);
    }
    Ok(Json(
        json!({ "success": true, "message": "Sync entry reset for immediate retry" }),
    ))
}

/// Replaces one customer's RADIUS rows for their router, or the rows without a router when they have none.
async fn sync_one(pool: &MySqlPool, id: &str) -> Result<(), sqlx::Error> {
    let row = sqlx::query(
        "SELECT u.username, u.password, u.status, u.ipAddress, u.routerId, p.groupName
           FROM pppoe_users u LEFT JOIN pppoe_profiles p ON p.id = u.profileId WHERE u.id = ?",
    )
    .bind(id)
    .fetch_one(pool)
    .await?;
    let filled = |name: &str| {
        row.try_get::<Option<String>, _>(name)
            .map(|v| v.filter(|v| !v.is_empty()))
    };
    let username: String = row.try_get("username")?;
    let password: String = row.try_get("password")?;
    let status = filled("status")?.unwrap_or_default();
    let router = filled("routerId")?;

    let mut tx = pool.begin().await?;
    for sql in [
        "DELETE FROM radcheck WHERE username = ? AND nas_identifier <=> ?",
        "DELETE FROM radusergroup WHERE username = ? AND nas_identifier <=> ?",
        "DELETE FROM radreply WHERE username = ? AND nas_identifier <=> ?",
    ] {
        sqlx::query(sql)
            .bind(&username)
            .bind(&router)
            .execute(&mut *tx)
            .await?;
    }
    if matches!(status.as_str(), "active" | "isolated") {
        sqlx::query(
            "INSERT INTO radcheck (username, attribute, op, value, nas_identifier)
             VALUES (?, 'Cleartext-Password', ':=', ?, ?)",
        )
        .bind(&username)
        .bind(password)
        .bind(&router)
        .execute(&mut *tx)
        .await?;
        let group = if status == "isolated" {
            Some("isolir".to_owned())
        } else {
            filled("groupName")?
        };
        if let Some(group) = group {
            sqlx::query(
                "INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES (?, ?, 0, ?)",
            )
            .bind(&username)
            .bind(group)
            .bind(&router)
            .execute(&mut *tx)
            .await?;
        }
        if let Some(address) = filled("ipAddress")? {
            sqlx::query(
                "INSERT INTO radreply (username, attribute, op, value, nas_identifier)
                 VALUES (?, 'Framed-IP-Address', ':=', ?, ?)",
            )
            .bind(&username)
            .bind(address)
            .bind(&router)
            .execute(&mut *tx)
            .await?;
        }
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
    tx.commit().await
}

/// Puts a failed sync on the retry queue, or counts one more try on the entry already there.
async fn enqueue(
    pool: &MySqlPool,
    user: &str,
    username: &str,
    reason: &str,
) -> Result<(), sqlx::Error> {
    let existing: Option<(String, i32)> = sqlx::query_as(
        "SELECT id, retry_count FROM radius_sync_queue
          WHERE pppoe_user_id = ? AND sync_type = 'full' AND status IN ('PENDING', 'FAILED', 'SYNCING')
          ORDER BY created_at DESC LIMIT 1",
    )
    .bind(user)
    .fetch_optional(pool)
    .await?;
    let now = now_ms();
    let after = |tries: i32| {
        let step = usize::try_from(tries)
            .unwrap_or_default()
            .min(BACKOFF_MINUTES.len() - 1);
        now + Duration::minutes(BACKOFF_MINUTES.get(step).copied().unwrap_or(60))
    };
    let Some((id, tries)) = existing else {
        sqlx::query(
            "INSERT INTO radius_sync_queue (id, pppoe_user_id, username, sync_type, status, retry_count,
                    max_retries, last_error, next_retry_at, created_at, updated_at)
             VALUES (?, ?, ?, 'full', 'PENDING', 0, 5, ?, ?, ?, ?)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(user)
        .bind(username)
        .bind(reason)
        .bind(after(0))
        .bind(now)
        .bind(now)
        .execute(pool)
        .await?;
        return Ok(());
    };
    let dead = tries + 1 >= 5;
    sqlx::query(
        "UPDATE radius_sync_queue SET status = ?, retry_count = ?, last_error = ?, last_attempt_at = ?,
                next_retry_at = ?, failed_at = ?, max_retries = 5, updated_at = ? WHERE id = ?",
    )
    .bind(if dead { "DEAD" } else { "FAILED" })
    .bind(tries + 1)
    .bind(reason)
    .bind(now)
    .bind((!dead).then(|| after(tries)))
    .bind(dead.then_some(now))
    .bind(now)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn sync_all(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["customers.edit"]).await?;
    let users: Vec<(String, String)> =
        sqlx::query_as("SELECT id, username FROM pppoe_users ORDER BY id")
            .fetch_all(&state.pool)
            .await
            .map_err(failure)?;
    let (mut synced, mut failed) = (0, 0);
    let mut errors = Vec::new();
    for (id, username) in &users {
        match sync_one(&state.pool, id).await {
            Ok(()) => synced += 1,
            Err(error) => {
                tracing::error!(%error, %username, "customer not written to RADIUS");
                let reason = "Data RADIUS tidak dapat ditulis";
                failed += 1;
                errors.push(format!("{username}: {reason}"));
                if let Err(error) = enqueue(&state.pool, id, username, reason).await {
                    tracing::warn!(%error, %username, "sync retry not queued");
                }
            }
        }
    }
    errors.truncate(20);
    let mut answer = json!({
        "success": true,
        "message": format!("Sync selesai: {synced} berhasil, {failed} gagal"),
        "synced": synced,
        "failed": failed,
        "totalUsers": users.len(),
        "errors": errors,
    });
    if failed > 0 {
        answer["note"] = Value::String(format!(
            "{failed} failed syncs enqueued for automatic retry"
        ));
    }
    Ok(Json(answer))
}

//! What the routers and RADIUS know about vouchers: `POST /api/hotspot/voucher/sync-status`, the
//! `hotspot_voucher_sync` job, and `POST /api/hotspot/voucher/cleanup-mikrotik`.

use std::{collections::HashSet, sync::Arc};

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use chrono::{NaiveDate, NaiveDateTime, TimeDelta};
use salfanet_domain::online;
use salfanet_integrations::mikrotik::{Endpoint, hotspot};
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row};

use crate::{
    AppState,
    admin::require,
    body::truthy,
    collector_pay::{text, when},
    collector_setoran::now_ms,
    error::ApiError,
    hotspot_vouchers::seconds,
    pppoe_update::shown,
};

/// Id, name and API login of every active router that can be asked.
async fn routers(pool: &MySqlPool) -> Result<Vec<(String, String, Endpoint)>, sqlx::Error> {
    let names: Vec<(String, String)> =
        sqlx::query_as("SELECT id, name FROM nas WHERE isActive = 1 ORDER BY id")
            .fetch_all(pool)
            .await?;
    let mut endpoints = online::endpoints(pool, names.iter().map(|n| n.0.clone())).await?;
    Ok(names
        .into_iter()
        .filter_map(|(id, name)| {
            let at = endpoints.iter().position(|(known, _)| *known == id)?;
            Some((id, name, endpoints.swap_remove(at).1))
        })
        .collect())
}

/// When a voucher ends that was first used at `start`.
fn end_of(start: NaiveDateTime, value: i32, unit: &str) -> Option<NaiveDateTime> {
    let seconds = seconds(value, unit);
    (seconds > 0).then(|| start + TimeDelta::seconds(seconds))
}

/// One update: what is `None` stays.
async fn save(
    pool: &MySqlPool,
    id: &str,
    status: Option<&str>,
    first: Option<NaiveDateTime>,
    end: Option<NaiveDateTime>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE hotspot_vouchers SET status = COALESCE(?, status), firstLoginAt = COALESCE(?, firstLoginAt),
                expiresAt = COALESCE(?, expiresAt), updatedAt = ? WHERE id = ?",
    )
    .bind(status)
    .bind(first)
    .bind(end)
    .bind(now_ms())
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

/// `fetchVoucherStatusFromMikrotik`: the number of vouchers changed.
async fn from_router(
    pool: &MySqlPool,
    router: &str,
    status: &hotspot::Status,
) -> Result<usize, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT v.id, v.code, CAST(v.status AS CHAR) AS status, v.firstLoginAt, v.expiresAt, p.validityValue,
                CAST(p.validityUnit AS CHAR) AS validityUnit
           FROM hotspot_vouchers v JOIN hotspot_profiles p ON p.id = v.profileId
          WHERE v.routerId = ? AND v.status IN ('WAITING', 'ACTIVE')",
    )
    .bind(router)
    .fetch_all(pool)
    .await?;
    let mut updated = 0;
    for row in &rows {
        let id: String = row.try_get("id")?;
        let code: String = row.try_get("code")?;
        let in_use = text(row, "status").as_deref() == Some("ACTIVE");
        let known = status.users.contains(&code);
        // A scheduler without a session is a voucher in use whose owner is away.
        let running = status.active.contains(&code) || (known && status.scheduled.contains(&code));
        if running && !in_use {
            let now = now_ms();
            let first = when(row, "firstLoginAt").is_none().then_some(now);
            let end = if first.is_some() && when(row, "expiresAt").is_none() {
                end_of(
                    now,
                    row.try_get("validityValue")?,
                    &row.try_get::<String, _>("validityUnit")?,
                )
            } else {
                None
            };
            save(pool, &id, Some("ACTIVE"), first, end).await?;
            updated += 1;
        } else if !running && !known && in_use {
            // The scheduler took it away.
            save(pool, &id, Some("EXPIRED"), None, None).await?;
            updated += 1;
        }
    }
    Ok(updated + from_sales(pool, &status.scripts).await?)
}

/// The day a sales script is named after: `2026-12-24`, or `dec/24/2026` before RouterOS 7.10.
fn sales_day(name: &str) -> Option<NaiveDate> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    if name.len() == 10 && name.as_bytes().get(4) == Some(&b'-') {
        return name.parse().ok();
    }
    let mut parts = name.split('/');
    let month = parts.next()?.to_lowercase();
    let (day, year) = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    let month = u32::try_from(MONTHS.iter().position(|m| *m == month)?).ok()? + 1;
    NaiveDate::from_ymd_opt(year, month, day).filter(|_| parts.next().is_none())
}

/// Name and time of a sale: `user/price/sales/date/time/phone/seller`. An old date has slashes of its own.
fn sale(line: &str, day: NaiveDate, old: bool) -> Option<(String, NaiveDateTime)> {
    let parts: Vec<&str> = line.split('/').collect();
    let time = parts.get(if old { 6 } else { 4 })?;
    let name = parts.first()?.trim();
    let time = time.trim().parse().ok()?;
    (!name.is_empty() && parts.len() >= 6).then(|| (name.to_owned(), day.and_time(time)))
}

/// The first login of vouchers that only the router's sales scripts tell about.
async fn from_sales(pool: &MySqlPool, scripts: &[(String, String)]) -> Result<usize, sqlx::Error> {
    let mut updated = 0;
    for (name, source) in scripts {
        let Some(day) = sales_day(name) else {
            continue;
        };
        for (code, at) in source
            .split('\n')
            .filter_map(|line| sale(line, day, name.contains('/')))
        {
            let done = sqlx::query(
                "UPDATE hotspot_vouchers SET firstLoginAt = ?, updatedAt = ?,
                        status = IF(status = 'WAITING', 'ACTIVE', status)
                  WHERE code = ? AND firstLoginAt IS NULL",
            )
            .bind(at)
            .bind(now_ms())
            .bind(&code)
            .execute(pool)
            .await?;
            updated += usize::from(done.rows_affected() > 0);
        }
    }
    Ok(updated)
}

pub(crate) struct FromRadius {
    pub(crate) activated: usize,
    expired: u64,
    total: usize,
}

/// `syncVoucherStatusFromRadius`: vouchers with an open session are in use; the others end when their time is up.
async fn from_radius(pool: &MySqlPool) -> Result<FromRadius, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT v.id, CAST(v.status AS CHAR) AS status, v.firstLoginAt, v.expiresAt, p.validityValue,
                CAST(p.validityUnit AS CHAR) AS validityUnit, s.started
           FROM (SELECT username, MIN(acctstarttime) AS started FROM radacct
                  WHERE acctstoptime IS NULL GROUP BY username) s
           JOIN hotspot_vouchers v ON v.code = s.username
           JOIN hotspot_profiles p ON p.id = v.profileId
          WHERE v.status IN ('WAITING', 'ACTIVE')",
    )
    .fetch_all(pool)
    .await?;
    let mut activated = 0;
    for row in &rows {
        let Some(started) = when(row, "started") else {
            continue;
        };
        let first = when(row, "firstLoginAt").is_none().then_some(started);
        let end = if first.is_some() && when(row, "expiresAt").is_none() {
            end_of(
                started,
                row.try_get("validityValue")?,
                &row.try_get::<String, _>("validityUnit")?,
            )
        } else {
            None
        };
        let waiting = text(row, "status").as_deref() == Some("WAITING");
        activated += usize::from(waiting);
        if waiting || first.is_some() {
            let id: String = row.try_get("id")?;
            save(pool, &id, waiting.then_some("ACTIVE"), first, end).await?;
        }
    }
    let now = now_ms();
    let expired = sqlx::query(
        "UPDATE hotspot_vouchers v SET v.status = 'EXPIRED', v.updatedAt = ?
          WHERE v.status IN ('WAITING', 'ACTIVE') AND v.expiresAt < ?
            AND (v.status = 'ACTIVE' OR EXISTS (SELECT 1 FROM radacct o WHERE o.acctstoptime IS NULL))
            AND NOT EXISTS (SELECT 1 FROM radacct a WHERE a.username = v.code AND a.acctstoptime IS NULL)",
    )
    .bind(now)
    .bind(now)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(FromRadius {
        activated,
        expired,
        total: rows.len(),
    })
}

pub(crate) struct Outcome {
    routers: usize,
    pub(crate) updated: usize,
    errors: usize,
    pub(crate) results: Vec<Value>,
    pub(crate) radius: FromRadius,
}

pub(crate) async fn sync_all(pool: &MySqlPool) -> Result<Outcome, sqlx::Error> {
    let routers = routers(pool).await?;
    let (mut updated, mut errors) = (0, 0);
    let mut results = Vec::with_capacity(routers.len());
    for (id, name, endpoint) in &routers {
        let (count, error) = match hotspot::status(endpoint).await {
            Ok(status) => (from_router(pool, id, &status).await?, None),
            Err(error) => {
                tracing::warn!(%error, router = name, "voucher status not read");
                (0, Some(error.to_string()))
            }
        };
        updated += count;
        errors += usize::from(error.is_some());
        results.push(json!({
            "routerId": id, "routerName": name, "updated": count,
            "errors": error.into_iter().collect::<Vec<_>>(),
        }));
    }
    Ok(Outcome {
        routers: routers.len(),
        updated,
        errors,
        results,
        radius: from_radius(pool).await?,
    })
}

/// The scheduled job's result.
pub(crate) async fn job(state: &AppState) -> Result<Value, sqlx::Error> {
    let done = sync_all(&state.pool).await?;
    Ok(json!({
        "mikrotik": { "totalRouters": done.routers, "results": done.results },
        "radius": {
            "activated": done.radius.activated, "expired": done.radius.expired, "total": done.radius.total,
            "errors": [],
        },
    }))
}

pub async fn sync(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    const FAILED: ApiError =
        ApiError::Failed("Failed to sync voucher status: Database query failed");
    require(&state, &headers, &["vouchers.generate", "hotspot.manage"]).await?;
    let pool = state.pool.clone();
    let done = tokio::spawn(async move { sync_all(&pool).await })
        .await
        .map_err(|_| FAILED)?
        .map_err(|error| {
            tracing::error!(%error, "voucher status not synced");
            FAILED
        })?;
    let trouble = if done.errors > 0 {
        format!(", {} error(s)", done.errors)
    } else {
        String::new()
    };
    Ok(Json(json!({
        "success": true,
        "message": format!(
            "Synced {} router(s), updated {} MT + {} RADIUS voucher(s){trouble}",
            done.routers, done.updated, done.radius.activated
        ),
        "totalRouters": done.routers, "totalUpdated": done.updated,
        "radiusActivated": done.radius.activated, "radiusExpired": done.radius.expired,
        "results": done.results,
    })))
}

/// Removes hotspot users Salfanet made whose voucher is gone. The legacy route also removes valid vouchers that are
/// not bound to a router, and lets any admin do it; here such vouchers stay and `hotspot.manage` is needed.
pub async fn clean_up(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    const FAILED: ApiError = ApiError::Failed("Failed to cleanup: Database query failed");
    require(&state, &headers, &["hotspot.manage"])
        .await
        .map_err(|error| match error {
            // This route's refusal is `{ error }` alone.
            ApiError::Unauthorized => {
                ApiError::Rejected(StatusCode::UNAUTHORIZED, "Unauthorized".to_owned())
            }
            other => other,
        })?;
    let body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let profile = body.get("profileName").filter(|v| truthy(v)).map(shown);
    let dry = body.get("dryRun") == Some(&Value::Bool(true));
    if !dry && !state.router_access {
        return Err(ApiError::Rejected(
            StatusCode::NOT_IMPLEMENTED,
            "Akses router belum diaktifkan di backend Rust".to_owned(),
        ));
    }
    let pool = state.pool.clone();
    let results = tokio::spawn(async move {
        let mut results = Vec::new();
        for router in routers(&pool).await? {
            results.push(clean_router(&pool, &router, profile.as_deref(), dry).await?);
        }
        Ok::<_, sqlx::Error>(results)
    })
    .await
    .map_err(|_| FAILED)?
    .map_err(|error| {
        tracing::error!(%error, "routers not cleaned up");
        FAILED
    })?;
    let sum = |name: &str| -> u64 { results.iter().filter_map(|r| r[name].as_u64()).sum() };
    let (orphans, removed) = (sum("orphanedCount"), sum("removedCount"));
    let errors: usize = results
        .iter()
        .filter_map(|r| r["errors"].as_array().map(Vec::len))
        .sum();
    let count = results.len();
    let message = if dry {
        format!("Dry run: found {orphans} orphaned user(s) across {count} router(s)")
    } else {
        let trouble = if errors > 0 {
            format!(", {errors} error(s)")
        } else {
            String::new()
        };
        format!("Removed {removed} orphaned user(s) across {count} router(s){trouble}")
    };
    Ok(Json(json!({
        "success": true, "message": message, "totalRouters": count, "totalOrphaned": orphans,
        "totalRemoved": removed, "dryRun": dry, "results": results,
    })))
}

async fn clean_router(
    pool: &MySqlPool,
    (id, name, endpoint): &(String, String, Endpoint),
    profile: Option<&str>,
    dry: bool,
) -> Result<Value, sqlx::Error> {
    let answer = |total: usize, orphans: usize, removed: usize, errors: Vec<String>| {
        json!({
            "routerId": id, "routerName": name, "totalUsers": total, "orphanedCount": orphans,
            "removedCount": removed, "errors": errors, "dryRun": dry,
        })
    };
    let failed = |error| answer(0, 0, 0, vec![format!("Cleanup failed: {error}")]);
    let users = match hotspot::own_users(endpoint, profile).await {
        Ok(users) => users,
        Err(error) => return Ok(failed(error)),
    };
    // Read after the router, so that a voucher made in between is not taken for an orphan.
    let vouchers: HashSet<String> = sqlx::query_scalar::<_, String>(
        "SELECT code FROM hotspot_vouchers WHERE routerId = ? OR routerId IS NULL OR routerId = ''",
    )
    .bind(id)
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect();
    let orphans: HashSet<&str> = users
        .iter()
        .filter(|name| !vouchers.contains(*name))
        .map(String::as_str)
        .collect();
    if dry || orphans.is_empty() {
        return Ok(answer(users.len(), orphans.len(), 0, Vec::new()));
    }
    Ok(match hotspot::remove_vouchers(endpoint, &orphans).await {
        Ok(refusals) => answer(
            users.len(),
            orphans.len(),
            orphans.len() - refusals.len(),
            refusals
                .iter()
                .map(|(name, reason)| format!("Failed to remove {name}: {reason}"))
                .collect(),
        ),
        Err(error) => failed(error),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sales_are_read_in_both_date_styles() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 24).unwrap_or_default();
        assert_eq!(sales_day("2026-12-24"), Some(day));
        assert_eq!(sales_day("Dec/24/2026"), Some(day));
        for name in ["backup", "2026/12/24", "xyz/24/2026", "dec/24"] {
            assert_eq!(sales_day(name), None, "{name}");
        }
        let at = day.and_hms_opt(8, 9, 10).unwrap_or_default();
        let wanted = Some(("AB1".to_owned(), at));
        assert_eq!(
            sale("AB1/3000/5000/2026-12-24/08:09:10/0812/Budi", day, false),
            wanted
        );
        assert_eq!(
            sale("AB1/3000/5000/dec/24/2026/08:09:10/0812/Budi", day, true),
            wanted
        );
        assert_eq!(sale("AB1/3000", day, false), None);
    }
}

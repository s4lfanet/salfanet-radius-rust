//! Writing hotspot profiles: `POST`, `PUT`, `DELETE /api/hotspot/profiles` and `POST /api/hotspot/profiles/sync`.
//!
//! Routers that check logins themselves get the profile too, only with `RUST_ROUTER_ACCESS_ENABLED=true`.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use salfanet_domain::{catalog, online};
use salfanet_integrations::mikrotik::{Endpoint, hotspot};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{MySql, MySqlPool, QueryBuilder, Row};

use crate::{
    AppState,
    admin::require,
    body::{Body, truthy},
    collector_setoran::now_ms,
    error::ApiError,
    pppoe_update::{Field, leading, shown},
};

const FAILED: ApiError = ApiError::Failed("Internal server error");

fn failed(error: sqlx::Error) -> ApiError {
    tracing::error!(%error, "hotspot profile not saved");
    FAILED
}

/// A name another profile has is the caller's mistake.
fn not_saved(error: sqlx::Error) -> ApiError {
    match &error {
        sqlx::Error::Database(cause) if cause.is_unique_violation() => {
            refused(StatusCode::BAD_REQUEST, "Profile name already exists")
        }
        _ => failed(error),
    }
}

fn refused(status: StatusCode, message: impl Into<String>) -> ApiError {
    ApiError::Rejected(status, message.into())
}

/// `parseInt`.
fn whole(value: Option<&Value>) -> Option<i64> {
    #[allow(clippy::cast_possible_truncation)]
    leading(&shown(value?), false).map(|n| n as i64)
}

fn unit(value: &Value) -> Result<Field, ApiError> {
    value
        .as_str()
        .filter(|unit| ["MINUTES", "HOURS", "DAYS", "MONTHS"].contains(unit))
        .map(|unit| Field::Text(Some(unit.to_owned())))
        .ok_or(FAILED)
}

/// `BigInt(value)`: whole numbers only.
fn bytes_of(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// The columns both a new and an edited profile write. A field that is not sent is left out.
fn columns(body: &Body) -> Result<Vec<(&'static str, Field)>, ApiError> {
    let mut set = Vec::new();
    for column in ["name", "speed"] {
        if let Some(value) = body.get(column) {
            let value = value.as_str().ok_or(FAILED)?;
            set.push((column, Field::Text(Some(value.to_owned()))));
        }
    }
    let cost = whole(body.get("costPrice")).ok_or(FAILED)?;
    let fee = whole(body.get("resellerFee")).unwrap_or(0);
    let number = |n: i64| Field::Number(Some(n));
    set.push(("costPrice", number(cost)));
    set.push(("resellerFee", number(fee)));
    set.push(("sellingPrice", number(cost + fee)));
    match body.get("groupProfile") {
        None => {}
        Some(Value::Null) => set.push(("groupProfile", Field::Text(None))),
        Some(value) => {
            let value = value.as_str().ok_or(FAILED)?;
            set.push(("groupProfile", Field::Text(Some(value.to_owned()))));
        }
    }
    let shared = whole(body.get("sharedUsers"))
        .filter(|n| *n != 0)
        .unwrap_or(1);
    set.push(("sharedUsers", number(shared)));
    set.push((
        "validityValue",
        number(whole(body.get("validityValue")).ok_or(FAILED)?),
    ));
    if let Some(value) = body.get("validityUnit") {
        set.push(("validityUnit", unit(value)?));
    }
    let given = |name: &str| body.get(name).filter(|v| truthy(v));
    let quota = match given("usageQuota") {
        Some(value) => Some(bytes_of(value).ok_or(FAILED)?),
        None => None,
    };
    set.push(("usageQuota", Field::Number(quota)));
    let duration = match given("usageDuration") {
        Some(value) => Some(whole(Some(value)).ok_or(FAILED)?),
        None => None,
    };
    set.push(("usageDuration", Field::Number(duration)));
    set.push((
        "usageDurationUnit",
        match given("usageDurationUnit") {
            Some(value) => unit(value)?,
            None => Field::Text(Some("HOURS".to_owned())),
        },
    ));
    Ok(set)
}

fn flag(value: &Value) -> Result<Field, ApiError> {
    value.as_bool().map(Field::Flag).ok_or(FAILED)
}

pub async fn create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require(&state, &headers, &["hotspot.manage"]).await?;
    let body = Body::parse(&bytes).ok_or(FAILED)?;
    if ![
        "name",
        "costPrice",
        "speed",
        "validityValue",
        "validityUnit",
    ]
    .iter()
    .all(|name| body.has(name))
    {
        return Err(refused(StatusCode::BAD_REQUEST, "Required fields missing"));
    }
    let mut set = columns(&body)?;
    for column in ["agentAccess", "eVoucherAccess"] {
        set.push((
            column,
            match body.get(column) {
                None | Some(Value::Null) => Field::Flag(true),
                Some(value) => flag(value)?,
            },
        ));
    }
    let pool = &state.pool;
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_ms();
    set.push(("id", Field::Text(Some(id.clone()))));
    set.push(("createdAt", Field::Date(now)));
    set.push(("updatedAt", Field::Date(now)));
    let mut query = QueryBuilder::<MySql>::new("INSERT INTO hotspot_profiles (");
    let mut names = query.separated(", ");
    for (column, _) in &set {
        names.push(*column);
    }
    query.push(") VALUES (");
    let mut values = query.separated(", ");
    for (_, value) in set {
        match value {
            Field::Text(v) => values.push_bind(v),
            Field::Flag(v) => values.push_bind(v),
            Field::Number(v) => values.push_bind(v),
            Field::Real(v) => values.push_bind(v),
            Field::Date(v) => values.push_bind(v),
        };
    }
    query.push(")");
    query.build().execute(pool).await.map_err(not_saved)?;
    let profile = saved(&state, &id).await?;
    Ok((StatusCode::CREATED, Json(json!({ "profile": profile }))))
}

pub async fn update(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["hotspot.manage"]).await?;
    let body = Body::parse(&bytes).ok_or(FAILED)?;
    if !body.has("id") {
        return Err(refused(StatusCode::BAD_REQUEST, "Profile ID required"));
    }
    let id = body.get("id").and_then(Value::as_str).ok_or(FAILED)?;
    let mut set = columns(&body)?;
    for column in ["agentAccess", "eVoucherAccess", "isActive"] {
        if let Some(value) = body.get(column) {
            set.push((column, flag(value)?));
        }
    }
    let mut query = QueryBuilder::<MySql>::new("UPDATE hotspot_profiles SET updatedAt = ");
    query.push_bind(now_ms());
    for (column, value) in set {
        query.push(", ").push(column).push(" = ");
        match value {
            Field::Text(v) => query.push_bind(v),
            Field::Flag(v) => query.push_bind(v),
            Field::Number(v) => query.push_bind(v),
            Field::Real(v) => query.push_bind(v),
            Field::Date(v) => query.push_bind(v),
        };
    }
    query.push(" WHERE id = ").push_bind(id);
    let done = query
        .build()
        .execute(&state.pool)
        .await
        .map_err(not_saved)?;
    if done.rows_affected() == 0 {
        return Err(refused(StatusCode::NOT_FOUND, "Profile not found"));
    }
    let profile = saved(&state, id).await?;
    Ok(Json(json!({ "profile": profile })))
}

/// The saved profile, after RADIUS and the routers have it. Neither can fail the request.
async fn saved(state: &AppState, id: &str) -> Result<catalog::HotspotProfile, ApiError> {
    let pool = &state.pool;
    let profile = catalog::hotspot_profile(pool, id)
        .await
        .map_err(failed)?
        .ok_or(FAILED)?;
    if let Err(error) = group(pool, id).await {
        tracing::error!(%error, "hotspot profile not put in RADIUS");
    }
    if state.router_access
        && let Err(error) = to_routers(pool, id).await
    {
        tracing::error!(%error, "hotspot profile not put on the routers");
    }
    Ok(profile)
}

/// `syncProfileToRadius`: the profile's own RADIUS group.
async fn group(pool: &MySqlPool, id: &str) -> Result<(), sqlx::Error> {
    let row = sqlx::query(
        "SELECT name, groupProfile, speed, sharedUsers FROM hotspot_profiles WHERE id = ?",
    )
    .bind(id)
    .fetch_one(pool)
    .await?;
    let name: String = row.try_get("name")?;
    let group = row
        .try_get::<Option<String>, _>("groupProfile")?
        .filter(|g| !g.is_empty())
        .unwrap_or_else(|| {
            let slug: String = name
                .to_lowercase()
                .encode_utf16()
                .map(|unit| match char::from_u32(unit.into()) {
                    Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit() => c,
                    _ => '-',
                })
                .collect();
            format!("hs-{slug}")
        });
    let speed: String = row.try_get("speed")?;
    let shared = row.try_get::<i32, _>("sharedUsers")?.to_string();
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM radgroupreply WHERE groupname = ?")
        .bind(&group)
        .execute(&mut *tx)
        .await?;
    for (attribute, value) in [
        ("Mikrotik-Rate-Limit", &speed),
        ("Simultaneous-Use", &shared),
    ] {
        sqlx::query(
            "INSERT INTO radgroupreply (groupname, attribute, op, value) VALUES (?, ?, ':=', ?)",
        )
        .bind(&group)
        .bind(attribute)
        .bind(value)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

struct LocalRouter {
    id: String,
    name: String,
    /// `None` when its address or login is missing.
    endpoint: Option<Endpoint>,
}

/// Active routers that check logins themselves.
async fn local_routers(pool: &MySqlPool) -> Result<Vec<LocalRouter>, sqlx::Error> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, name FROM nas WHERE authMode = 'local' AND isActive = 1
            AND (ipAddress <> '' OR nasname <> '') ORDER BY id",
    )
    .fetch_all(pool)
    .await?;
    let mut endpoints: Vec<_> = online::endpoints(pool, rows.iter().map(|r| r.0.clone())).await?;
    Ok(rows
        .into_iter()
        .map(|(id, name)| {
            let at = endpoints.iter().position(|(known, _)| *known == id);
            LocalRouter {
                endpoint: at.map(|at| endpoints.swap_remove(at).1),
                id,
                name,
            }
        })
        .collect())
}

async fn on_router(pool: &MySqlPool, id: &str) -> Result<Option<hotspot::Profile>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT name, speed, validityValue, validityUnit, sharedUsers, costPrice, sellingPrice
           FROM hotspot_profiles WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    row.map(|row| {
        let value: i32 = row.try_get("validityValue")?;
        let unit: String = row.try_get("validityUnit")?;
        Ok(hotspot::Profile {
            name: row.try_get("name")?,
            speed: row.try_get("speed")?,
            validity: match unit.as_str() {
                "MINUTES" => format!("{value}m"),
                "DAYS" => format!("{value}d"),
                "MONTHS" => format!("{}d", i64::from(value) * 30),
                _ => format!("{value}h"),
            },
            shared_users: row.try_get("sharedUsers")?,
            cost: row.try_get("costPrice")?,
            price: row.try_get("sellingPrice")?,
        })
    })
    .transpose()
}

struct Synced {
    total: usize,
    success: usize,
    results: Vec<Value>,
}

impl Synced {
    fn failed(&self) -> usize {
        self.total - self.success
    }
}

/// `syncHotspotProfileToAllLocalRouters`
async fn to_routers(pool: &MySqlPool, id: &str) -> Result<Synced, sqlx::Error> {
    let mut synced = Synced {
        total: 0,
        success: 0,
        results: Vec::new(),
    };
    let Some(profile) = on_router(pool, id).await? else {
        return Ok(synced);
    };
    for router in local_routers(pool).await? {
        synced.total += 1;
        let Some(endpoint) = &router.endpoint else {
            synced.results.push(json!({
                "success": false, "action": "sync", "routerId": router.id, "routerName": "unknown",
                "profileName": profile.name,
                "message": "Router not found, not local mode, or missing credentials",
            }));
            continue;
        };
        let (success, action, message) = match hotspot::put_profile(endpoint, &profile).await {
            Ok(true) => (true, "update", "Updated existing profile".to_owned()),
            Ok(false) => (true, "create", "Created new profile".to_owned()),
            Err(error) => {
                tracing::warn!(%error, router = router.name, "router did not take the hotspot profile");
                (false, "sync", error.to_string())
            }
        };
        synced.success += usize::from(success);
        synced.results.push(json!({
            "success": success, "action": action, "routerId": router.id, "routerName": router.name,
            "profileName": profile.name, "message": message,
        }));
    }
    Ok(synced)
}

#[derive(Deserialize)]
pub struct Target {
    id: Option<String>,
}

pub async fn remove(
    State(state): State<Arc<AppState>>,
    Query(target): Query<Target>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["hotspot.manage"]).await?;
    let pool = &state.pool;
    let id = target
        .id
        .filter(|id| !id.is_empty())
        .ok_or_else(|| refused(StatusCode::BAD_REQUEST, "Profile ID required"))?;
    let vouchers: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM hotspot_vouchers WHERE profileId = ?")
            .bind(&id)
            .fetch_one(pool)
            .await
            .map_err(failed)?;
    if vouchers > 0 {
        return Err(refused(
            StatusCode::BAD_REQUEST,
            format!("Cannot delete profile with {vouchers} associated voucher(s)"),
        ));
    }
    if state.router_access
        && let Some(profile) = on_router(pool, &id).await.map_err(failed)?
    {
        for router in local_routers(pool).await.map_err(failed)? {
            if let Some(endpoint) = &router.endpoint
                && let Err(error) = hotspot::remove_profile(endpoint, &profile.name).await
            {
                tracing::warn!(%error, router = router.name, "hotspot profile left on the router");
            }
        }
    }
    let done = sqlx::query("DELETE FROM hotspot_profiles WHERE id = ?")
        .bind(&id)
        .execute(pool)
        .await
        .map_err(failed)?;
    if done.rows_affected() == 0 {
        return Err(refused(StatusCode::NOT_FOUND, "Profile not found"));
    }
    Ok(Json(json!({ "message": "Profile deleted successfully" })))
}

/// Puts one profile, or every active one, on the routers again.
pub async fn sync(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["hotspot.manage"]).await?;
    if !state.router_access {
        return Err(refused(
            StatusCode::NOT_IMPLEMENTED,
            "Akses router belum diaktifkan di backend Rust",
        ));
    }
    const FAILED: &str = "Failed to sync profiles: Database query failed";
    let failed = |error: sqlx::Error| {
        tracing::error!(%error, "hotspot profiles not synced");
        ApiError::Failed(FAILED)
    };
    let body: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    let pool = &state.pool;
    if let Some(id) = body.get("profileId").filter(|v| truthy(v)) {
        let id = id.as_str().ok_or(ApiError::Failed(FAILED))?;
        let done = to_routers(pool, id).await.map_err(failed)?;
        return Ok(Json(json!({
            "success": true,
            "message": format!(
                "Synced profile to {} local router(s): {} success, {} failed",
                done.total, done.success, done.failed()
            ),
            "total": done.total, "successCount": done.success, "failedCount": done.failed(),
            "results": done.results,
        })));
    }
    let profiles: Vec<(String, String)> =
        sqlx::query_as("SELECT id, name FROM hotspot_profiles WHERE isActive = 1 ORDER BY id")
            .fetch_all(pool)
            .await
            .map_err(failed)?;
    let routers = local_routers(pool).await.map_err(failed)?.len();
    let mut results = Vec::with_capacity(profiles.len());
    for (id, name) in &profiles {
        let done = to_routers(pool, id).await.map_err(failed)?;
        results.push(json!({
            "profileName": name,
            "syncResult": {
                "total": done.total, "success": done.success, "failed": done.failed(), "results": done.results,
            },
        }));
    }
    Ok(Json(json!({
        "success": true,
        "message": format!("Synced {} profile(s) to {routers} local router(s)", profiles.len()),
        "totalProfiles": profiles.len(), "totalRouters": routers, "results": results,
    })))
}

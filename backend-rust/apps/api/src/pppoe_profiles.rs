//! Writing PPPoE packages: `POST`, `PUT`, `DELETE /api/pppoe/profiles` and `POST /api/pppoe/profiles/sync-radius`.
//!
//! The legacy routes write the RADIUS group after they answer; here it is written first, so the answer is never ahead
//! of what FreeRADIUS reads. Running sessions get a changed speed in the background, as in the legacy route, and only
//! with `RUST_ROUTER_ACCESS_ENABLED=true`.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use salfanet_domain::catalog;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{MySql, MySqlPool, QueryBuilder, Row, Transaction};

use crate::{
    AppState,
    admin::require,
    body::{Body, truthy},
    cache::PROFILES_KEY,
    collector_setoran::now_ms,
    error::ApiError,
    pppoe_update::{Field, leading, shown},
    speed,
};

const FAILED: ApiError = ApiError::Failed("Internal server error");
const SYNC_FAILED: ApiError = ApiError::Failed("Gagal sinkronisasi ke FreeRADIUS");

fn failed(error: sqlx::Error) -> ApiError {
    tracing::error!(%error, "package not saved");
    FAILED
}

fn refused(status: StatusCode, message: impl Into<String>) -> ApiError {
    ApiError::Rejected(status, message.into())
}

/// `parseInt(value)`; `None` stands for `NaN`.
fn whole(value: &Value) -> Option<i64> {
    #[allow(clippy::cast_possible_truncation)]
    leading(&shown(value), false).map(|n| n as i64)
}

/// Text or `null`; anything else fails the request, as Prisma does.
fn text(value: &Value) -> Result<Option<String>, ApiError> {
    match value {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.clone())),
        _ => Err(FAILED),
    }
}

fn filled(value: &Value) -> Result<Option<String>, ApiError> {
    if truthy(value) { text(value) } else { Ok(None) }
}

/// The speed in Mbps of one side of `10M/5M`; `512k` counts as 1.
fn mbps(side: &str) -> i64 {
    let digits: String = side.chars().filter(char::is_ascii_digit).collect();
    let speed: i64 = digits.parse().unwrap_or(0);
    if side.to_lowercase().contains('k') {
        (speed + 999) / 1000
    } else {
        speed
    }
}

/// Download and upload of a MikroTik rate limit (`10M/5M 0/0 ...`).
fn speeds(limit: &str) -> Option<(i64, i64)> {
    let mut sides = limit.split(' ').next()?.split('/');
    let (down, up) = (sides.next()?, sides.next()?);
    (!down.is_empty() && !up.is_empty()).then(|| (mbps(down), mbps(up)))
}

const UNITS: [&str; 4] = ["MINUTES", "HOURS", "DAYS", "MONTHS"];

fn unit(value: &Value) -> Result<String, ApiError> {
    value
        .as_str()
        .filter(|unit| UNITS.contains(unit))
        .map(str::to_owned)
        .ok_or(FAILED)
}

/// Tax percentage: 11 when it is missing, zero or not a number.
fn tax_rate(value: Option<&Value>) -> i64 {
    value.and_then(whole).filter(|n| *n != 0).unwrap_or(11)
}

fn cost(value: Option<&Value>) -> Option<i64> {
    value.and_then(whole).filter(|n| *n != 0)
}

pub async fn create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require(&state, &headers, &["customers.edit"]).await?;
    let body = Body::parse(&bytes).ok_or(FAILED)?;
    let limit = body.get("rateLimit").filter(|v| truthy(v));
    let mut down = body.get("downloadSpeed").cloned().unwrap_or_default();
    let mut up = body.get("uploadSpeed").cloned().unwrap_or_default();
    if let Some(limit) = limit
        && !truthy(&down)
        && !truthy(&up)
        && let Some((d, u)) = speeds(limit.as_str().ok_or(FAILED)?)
    {
        (down, up) = (json!(d), json!(u));
    }
    if ![
        "name",
        "groupName",
        "price",
        "validityValue",
        "validityUnit",
    ]
    .iter()
    .all(|name| body.has(name))
        || !truthy(&down)
        || !truthy(&up)
    {
        return Err(refused(StatusCode::BAD_REQUEST, "Missing required fields"));
    }
    let field = |name: &str| body.get(name).cloned().unwrap_or_default();
    let number = |value: &Value| whole(value).map(|n| Field::Number(Some(n))).ok_or(FAILED);
    let group = shown(&field("groupName")).trim().to_owned();
    let shared = match body.get("sharedUser") {
        None => true,
        Some(value) => value.as_bool().ok_or(FAILED)?,
    };
    let limit = match limit {
        Some(limit) => limit.as_str().ok_or(FAILED)?.to_owned(),
        None => format!("{}M/{}M", shown(&down), shown(&up)),
    };
    let pool_name = body
        .get("ipPoolName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned);
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_ms();
    let some = |value: String| Field::Text(Some(value));
    let set = [
        ("id", some(id.clone())),
        (
            "name",
            some(field("name").as_str().ok_or(FAILED)?.to_owned()),
        ),
        ("description", Field::Text(filled(&field("description"))?)),
        ("groupName", some(group.clone())),
        ("mikrotikProfileName", some(group.clone())),
        ("ipPoolName", Field::Text(pool_name)),
        (
            "radiusPoolName",
            Field::Text(filled(&field("radiusPoolName"))?),
        ),
        ("price", number(&field("price"))?),
        ("downloadSpeed", number(&down)?),
        ("uploadSpeed", number(&up)?),
        ("rateLimit", some(limit.clone())),
        ("validityValue", number(&field("validityValue"))?),
        ("validityUnit", some(unit(&field("validityUnit"))?)),
        ("sharedUser", Field::Flag(shared)),
        ("isActive", Field::Flag(true)),
        ("hpp", Field::Number(cost(body.get("hpp")))),
        (
            "ppnActive",
            Field::Flag(body.get("ppnActive") == Some(&Value::Bool(true))),
        ),
        (
            "hiddenFromPublic",
            Field::Flag(body.get("hiddenFromPublic") == Some(&Value::Bool(true))),
        ),
        (
            "ppnRate",
            Field::Number(Some(tax_rate(body.get("ppnRate")))),
        ),
        ("createdAt", Field::Date(now)),
        ("updatedAt", Field::Date(now)),
    ];
    let pool = &state.pool;
    let mut query = QueryBuilder::<MySql>::new("INSERT INTO pppoe_profiles (");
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
    query.build().execute(pool).await.map_err(failed)?;
    let mut profile = row(pool, &id).await?;

    if let Err(error) = new_group(pool, &id, &group, &limit, shared).await {
        tracing::error!(%error, "RADIUS group of the new package not written");
    }
    state.cache.delete(PROFILES_KEY).await;
    if let Value::Object(map) = &mut profile {
        map.insert("syncedToRadius".to_owned(), json!(true));
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({ "success": true, "profile": profile })),
    ))
}

async fn row(pool: &MySqlPool, id: &str) -> Result<Value, ApiError> {
    let profile = catalog::pppoe_profile(pool, id)
        .await
        .map_err(failed)?
        .ok_or(FAILED)?;
    serde_json::to_value(profile).map_err(|error| {
        tracing::error!(%error, "package not readable");
        FAILED
    })
}

async fn reply(
    tx: &mut Transaction<'_, MySql>,
    group: &str,
    attribute: &str,
    value: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO radgroupreply (groupname, attribute, op, value) VALUES (?, ?, ':=', ?)",
    )
    .bind(group)
    .bind(attribute)
    .bind(value)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn one_session(tx: &mut Transaction<'_, MySql>, group: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO radgroupcheck (groupname, attribute, op, value) VALUES (?, 'Simultaneous-Use', ':=', '1')",
    )
    .bind(group)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn synced(tx: &mut Transaction<'_, MySql>, id: &str) -> Result<(), sqlx::Error> {
    let now = now_ms();
    sqlx::query(
        "UPDATE pppoe_profiles SET syncedToRadius = 1, lastSyncAt = ?, updatedAt = ? WHERE id = ?",
    )
    .bind(now)
    .bind(now)
    .bind(id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The RADIUS group of a new package, unless another package already made it.
async fn new_group(
    pool: &MySqlPool,
    id: &str,
    group: &str,
    limit: &str,
    shared: bool,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let known = sqlx::query(
        "SELECT 1 FROM radgroupreply WHERE groupname = ? AND attribute = 'Mikrotik-Group' LIMIT 1",
    )
    .bind(group)
    .fetch_optional(&mut *tx)
    .await?;
    if known.is_none() {
        reply(&mut tx, group, "Mikrotik-Group", group).await?;
        reply(&mut tx, group, "Mikrotik-Rate-Limit", limit).await?;
        if shared {
            one_session(&mut tx, group).await?;
        }
    }
    synced(&mut tx, id).await?;
    tx.commit().await
}

struct Current {
    group: String,
    down: i32,
    up: i32,
    shared: bool,
}

pub async fn update(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["customers.edit"]).await?;
    let body = Body::parse(&bytes).ok_or(FAILED)?;
    if !body.has("id") {
        return Err(refused(StatusCode::BAD_REQUEST, "Profile ID is required"));
    }
    let id = body.get("id").and_then(Value::as_str).ok_or(FAILED)?;
    let pool = &state.pool;
    let current = sqlx::query(
        "SELECT groupName, downloadSpeed, uploadSpeed, sharedUser FROM pppoe_profiles WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(failed)?
    .ok_or_else(|| refused(StatusCode::NOT_FOUND, "Profile not found"))?;
    let current = (|| {
        Ok(Current {
            group: current.try_get("groupName")?,
            down: current.try_get("downloadSpeed")?,
            up: current.try_get("uploadSpeed")?,
            shared: current.try_get("sharedUser")?,
        })
    })()
    .map_err(failed)?;

    let limit = body.get("rateLimit").filter(|v| truthy(v));
    let mut down = body.get("downloadSpeed").cloned();
    let mut up = body.get("uploadSpeed").cloned();
    let (has_down, has_up) = (body.has("downloadSpeed"), body.has("uploadSpeed"));
    let mut parsed = false;
    if let Some(limit) = limit
        && !(has_down && has_up)
        && let Some((d, u)) = speeds(limit.as_str().ok_or(FAILED)?)
    {
        if !has_down {
            down = Some(json!(d));
        }
        if !has_up {
            up = Some(json!(u));
        }
        parsed = true;
    }
    let group = body
        .get("groupName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|g| !g.is_empty());
    if let Some(group) = group
        && group != current.group
        && sqlx::query("SELECT 1 FROM pppoe_profiles WHERE groupName = ? LIMIT 1")
            .bind(group)
            .fetch_optional(pool)
            .await
            .map_err(failed)?
            .is_some()
    {
        return Err(refused(
            StatusCode::BAD_REQUEST,
            format!("Group name \"{group}\" already exists."),
        ));
    }

    save(pool, id, changes(&body, group, down.as_ref(), up.as_ref())?)
        .await
        .map_err(failed)?;
    let profile = row(pool, id).await?;

    if group.is_some() || parsed || limit.is_some() || body.get("sharedUser").is_some() {
        let rate = match limit.and_then(Value::as_str) {
            Some(limit) => limit.to_owned(),
            None => format!(
                "{}M/{}M",
                down.as_ref().map_or(current.down.to_string(), shown),
                up.as_ref().map_or(current.up.to_string(), shown)
            ),
        };
        let shared = body.get("sharedUser").map_or(current.shared, truthy);
        match regroup(pool, id, &current.group, group, &rate, shared).await {
            Ok(()) if limit.is_some() => speed::apply_to_sessions(&state, id, &rate),
            Ok(()) => {}
            Err(error) => tracing::error!(%error, "RADIUS group of the package not written"),
        }
    }
    state.cache.delete(PROFILES_KEY).await;
    Ok(Json(json!({ "success": true, "profile": profile })))
}

fn changes(
    body: &Body,
    group: Option<&str>,
    down: Option<&Value>,
    up: Option<&Value>,
) -> Result<Vec<(&'static str, Field)>, ApiError> {
    let mut set = Vec::new();
    let number = |value: &Value| whole(value).map(|n| Field::Number(Some(n))).ok_or(FAILED);
    let given = |name: &str| body.get(name).filter(|v| truthy(v));
    if let Some(name) = given("name") {
        set.push((
            "name",
            Field::Text(Some(name.as_str().ok_or(FAILED)?.to_owned())),
        ));
    }
    if let Some(value) = body.get("description") {
        set.push(("description", Field::Text(text(value)?)));
    }
    if let Some(group) = group {
        for column in ["groupName", "mikrotikProfileName"] {
            set.push((column, Field::Text(Some(group.to_owned()))));
        }
    }
    if let Some(name) = body.get("ipPoolName").and_then(Value::as_str) {
        let name = Some(name.trim()).filter(|n| !n.is_empty());
        set.push(("ipPoolName", Field::Text(name.map(str::to_owned))));
    }
    if let Some(value) = body.get("radiusPoolName") {
        set.push(("radiusPoolName", Field::Text(filled(value)?)));
    }
    if let Some(price) = given("price") {
        set.push(("price", number(price)?));
    }
    for (column, value) in [("downloadSpeed", down), ("uploadSpeed", up)] {
        if let Some(value) = value {
            set.push((column, number(value)?));
        }
    }
    if let Some(value) = body.get("rateLimit") {
        set.push(("rateLimit", Field::Text(text(value)?)));
    }
    if let Some(value) = given("validityValue") {
        set.push(("validityValue", number(value)?));
    }
    if let Some(value) = given("validityUnit") {
        set.push(("validityUnit", Field::Text(Some(unit(value)?))));
    }
    for column in ["sharedUser", "isActive"] {
        if let Some(value) = body.get(column) {
            set.push((column, Field::Flag(value.as_bool().ok_or(FAILED)?)));
        }
    }
    for column in ["hiddenFromPublic", "ppnActive"] {
        if let Some(value) = body.get(column) {
            set.push((column, Field::Flag(value == &Value::Bool(true))));
        }
    }
    if let Some(value) = body.get("hpp") {
        set.push(("hpp", Field::Number(cost(Some(value)))));
    }
    if let Some(value) = body.get("ppnRate") {
        set.push(("ppnRate", Field::Number(Some(tax_rate(Some(value))))));
    }
    Ok(set)
}

async fn save(
    pool: &MySqlPool,
    id: &str,
    set: Vec<(&'static str, Field)>,
) -> Result<(), sqlx::Error> {
    let mut query = QueryBuilder::<MySql>::new("UPDATE pppoe_profiles SET updatedAt = ");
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
    query.build().execute(pool).await?;
    Ok(())
}

/// Writes the RADIUS group of an edited package again, under its new name if it has one.
async fn regroup(
    pool: &MySqlPool,
    id: &str,
    old: &str,
    new: Option<&str>,
    rate: &str,
    shared: bool,
) -> Result<(), sqlx::Error> {
    let group = new.unwrap_or(old);
    let mut tx = pool.begin().await?;
    for sql in [
        "DELETE FROM radgroupreply WHERE groupname = ?",
        "DELETE FROM radgroupcheck WHERE groupname = ? AND attribute = 'Simultaneous-Use'",
    ] {
        sqlx::query(sql).bind(old).execute(&mut *tx).await?;
    }
    reply(&mut tx, group, "Mikrotik-Group", group).await?;
    reply(&mut tx, group, "Mikrotik-Rate-Limit", rate).await?;
    if shared {
        one_session(&mut tx, group).await?;
    }
    synced(&mut tx, id).await?;
    tx.commit().await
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
    require(&state, &headers, &["customers.delete"]).await?;
    let pool = &state.pool;
    let id = target
        .id
        .filter(|id| !id.is_empty())
        .ok_or_else(|| refused(StatusCode::BAD_REQUEST, "Profile ID is required"))?;
    let group: String = sqlx::query_scalar("SELECT groupName FROM pppoe_profiles WHERE id = ?")
        .bind(&id)
        .fetch_optional(pool)
        .await
        .map_err(failed)?
        .ok_or_else(|| refused(StatusCode::NOT_FOUND, "Profile not found"))?;
    let count = async |sql: &'static str| -> Result<i64, ApiError> {
        sqlx::query_scalar(sql)
            .bind(&id)
            .fetch_one(pool)
            .await
            .map_err(failed)
    };
    let users = count("SELECT COUNT(*) FROM pppoe_users WHERE profileId = ?").await?;
    if users > 0 {
        return Err(refused(
            StatusCode::BAD_REQUEST,
            format!("Cannot delete profile. {users} user(s) are using this profile."),
        ));
    }
    let requests = count("SELECT COUNT(*) FROM registration_requests WHERE profileId = ?").await?;
    if requests > 0 {
        return Err(refused(
            StatusCode::BAD_REQUEST,
            format!(
                "Cannot delete profile. {requests} registration request(s) are linked to this profile. Please process or delete those registrations first."
            ),
        ));
    }
    let mut tx = pool.begin().await.map_err(failed)?;
    for (sql, value) in [
        ("DELETE FROM radgroupreply WHERE groupname = ?", &group),
        ("DELETE FROM pppoe_profiles WHERE id = ?", &id),
    ] {
        sqlx::query(sql)
            .bind(value)
            .execute(&mut *tx)
            .await
            .map_err(failed)?;
    }
    tx.commit().await.map_err(failed)?;
    state.cache.delete(PROFILES_KEY).await;
    Ok(Json(
        json!({ "success": true, "message": "Profile deleted successfully" }),
    ))
}

struct Stored {
    id: String,
    name: String,
    group: String,
    rate: String,
    pool: String,
    shared: bool,
}

/// Writes the RADIUS group of one package, or of all of them, again.
pub async fn sync_radius(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["customers.edit"]).await?;
    // A body that is not JSON means every package.
    let body: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    if body.is_null() {
        return Err(SYNC_FAILED);
    }
    let one = body.get("id").filter(|v| truthy(v));
    let one = match one {
        Some(id) => Some(id.as_str().ok_or(SYNC_FAILED)?),
        None => None,
    };
    let failed = |error: sqlx::Error| {
        tracing::error!(%error, "packages not written to RADIUS");
        SYNC_FAILED
    };
    let pool = &state.pool;
    let profiles = stored(pool, one).await.map_err(failed)?;
    let Some(first) = profiles.first() else {
        return Err(refused(StatusCode::NOT_FOUND, "Profile not found"));
    };
    for profile in &profiles {
        rewrite(pool, profile).await.map_err(failed)?;
    }
    if one.is_some() {
        return Ok(Json(json!({
            "success": true,
            "message": format!("Profile \"{}\" berhasil disinkronkan ke FreeRADIUS", first.name),
        })));
    }
    Ok(Json(json!({
        "success": true,
        "message": format!("{} profile berhasil disinkronkan ke FreeRADIUS", profiles.len()),
        "synced": profiles.len(),
    })))
}

async fn stored(pool: &MySqlPool, one: Option<&str>) -> Result<Vec<Stored>, sqlx::Error> {
    sqlx::query(
        "SELECT id, name, groupName, rateLimit, downloadSpeed, uploadSpeed, radiusPoolName, sharedUser
           FROM pppoe_profiles WHERE ? IS NULL OR id = ? ORDER BY id",
    )
    .bind(one)
    .bind(one)
    .fetch_all(pool)
    .await?
    .iter()
    .map(|row| {
        let down: i32 = row.try_get("downloadSpeed")?;
        let up: i32 = row.try_get("uploadSpeed")?;
        let filled = |name: &str| {
            row.try_get::<Option<String>, _>(name)
                .map(|v| v.filter(|v| !v.is_empty()))
        };
        Ok(Stored {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            group: row.try_get("groupName")?,
            rate: filled("rateLimit")?.unwrap_or_else(|| format!("{down}M/{up}M")),
            pool: filled("radiusPoolName")?
                .unwrap_or_else(|| format!("{}Mbps-Pool", if down == 0 { 10 } else { down })),
            shared: row.try_get("sharedUser")?,
        })
    })
    .collect()
}

async fn rewrite(pool: &MySqlPool, profile: &Stored) -> Result<(), sqlx::Error> {
    let group = &profile.group;
    let mut tx = pool.begin().await?;
    let mut wanted = vec![
        ("Mikrotik-Group", group),
        ("Mikrotik-Rate-Limit", &profile.rate),
    ];
    // The pool must exist, or FreeRADIUS would turn the customers away.
    let known: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM radippool WHERE pool_name = ?")
        .bind(&profile.pool)
        .fetch_one(&mut *tx)
        .await?;
    if known > 0 {
        wanted.push(("Pool-Name", &profile.pool));
    } else {
        sqlx::query("DELETE FROM radgroupreply WHERE groupname = ? AND attribute = 'Pool-Name'")
            .bind(group)
            .execute(&mut *tx)
            .await?;
    }
    for (attribute, value) in wanted {
        let row: Option<i32> = sqlx::query_scalar(
            "SELECT id FROM radgroupreply WHERE groupname = ? AND attribute = ? ORDER BY id LIMIT 1",
        )
        .bind(group)
        .bind(attribute)
        .fetch_optional(&mut *tx)
        .await?;
        match row {
            Some(row) => {
                sqlx::query("UPDATE radgroupreply SET value = ? WHERE id = ?")
                    .bind(value)
                    .bind(row)
                    .execute(&mut *tx)
                    .await?;
            }
            None => reply(&mut tx, group, attribute, value).await?,
        }
    }
    let row: Option<u32> = sqlx::query_scalar(
        "SELECT id FROM radgroupcheck WHERE groupname = ? AND attribute = 'Simultaneous-Use' ORDER BY id LIMIT 1",
    )
    .bind(group)
    .fetch_optional(&mut *tx)
    .await?;
    match (row, profile.shared) {
        (Some(row), true) => {
            sqlx::query("DELETE FROM radgroupcheck WHERE id = ?")
                .bind(row)
                .execute(&mut *tx)
                .await?;
        }
        (Some(row), false) => {
            sqlx::query("UPDATE radgroupcheck SET value = '1' WHERE id = ?")
                .bind(row)
                .execute(&mut *tx)
                .await?;
        }
        (None, true) => {}
        (None, false) => one_session(&mut tx, group).await?,
    }
    synced(&mut tx, &profile.id).await?;
    tx.commit().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_speeds_from_a_rate_limit() {
        assert_eq!(speeds("10M/5M"), Some((10, 5)));
        assert_eq!(speeds("20M/10M 0/0 0/0 8 0/0"), Some((20, 10)));
        assert_eq!(speeds("512k/1500K"), Some((1, 2)));
        assert_eq!(speeds("10M"), None);
        assert_eq!(speeds("/5M"), None);
    }

    #[test]
    fn a_missing_tax_rate_is_eleven() {
        assert_eq!(tax_rate(Some(&json!("12"))), 12);
        for value in [json!(0), json!("x"), Value::Null] {
            assert_eq!(tax_rate(Some(&value)), 11);
        }
        assert_eq!(cost(Some(&json!("50000"))), Some(50_000));
        assert_eq!(cost(Some(&json!(0))), None);
    }
}

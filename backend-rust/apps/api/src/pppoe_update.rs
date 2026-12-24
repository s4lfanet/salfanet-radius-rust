//! `PUT /api/pppoe/users` and `PUT /api/pppoe/users/{id}`: an admin edits a customer (`updatePppoeUser`).
//!
//! As in the legacy service the customer row is saved first. The RADIUS rows and the queued router and session work
//! follow in one transaction; when that fails it is logged and the edit still counts.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use chrono::{NaiveDateTime, TimeDelta, Utc};
use salfanet_auth::Admin;
use salfanet_domain::{
    audit::{self, Entry},
    customers, outbox,
    period::CompanyClock,
};
use serde_json::{Map, Value, json};
use sqlx::{MySql, MySqlPool, QueryBuilder, Row, Transaction};

use crate::{
    AppState,
    admin::require_admin,
    areas::client_address,
    body::{Body, truthy},
    collector_pay::isolir_date_after_payment,
    collector_setoran::now_ms,
    error::ApiError,
    js_date::parse_js_date,
};

const FAILED: ApiError = ApiError::Failed("Internal server error");

fn failed(error: impl std::fmt::Display) -> ApiError {
    tracing::error!(%error, "customer not updated");
    FAILED
}

fn refused(status: StatusCode, message: impl Into<String>) -> ApiError {
    ApiError::Rejected(status, message.into())
}

struct Current {
    username: String,
    password: String,
    status: String,
    profile: Option<String>,
    router: Option<String>,
    installer: Option<String>,
    address: Option<String>,
    mac: Option<String>,
    connection: String,
    subscription: String,
    isolir_mode: String,
    billing_day: Option<i64>,
}

async fn load(pool: &MySqlPool, id: &str) -> Result<Option<Current>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT username, password, status, profileId, routerId, installer_id, ipAddress, macAddress,
                connectionType, subscriptionType, postpaidIsolirMode, billingDay
           FROM pppoe_users WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(Current {
        username: row.try_get("username")?,
        password: row.try_get("password")?,
        status: row.try_get("status")?,
        profile: row.try_get("profileId")?,
        router: row.try_get("routerId")?,
        installer: row.try_get("installer_id")?,
        address: row.try_get("ipAddress")?,
        mac: row.try_get("macAddress")?,
        connection: row.try_get("connectionType")?,
        subscription: row.try_get("subscriptionType")?,
        isolir_mode: row.try_get("postpaidIsolirMode")?,
        billing_day: row.try_get::<Option<i32>, _>("billingDay")?.map(i64::from),
    }))
}

/// A field used only when truthy, which must then be text.
pub(crate) fn given<'a>(body: &'a Body, name: &str) -> Result<Option<&'a str>, ApiError> {
    match body.get(name) {
        Some(value) if truthy(value) => value.as_str().map(Some).ok_or(FAILED),
        _ => Ok(None),
    }
}

/// A field saved whenever it is sent: text, or `null`.
fn sent<'a>(body: &'a Body, name: &str) -> Result<Option<Option<&'a str>>, ApiError> {
    match body.get(name) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(value) => value.as_str().map(|v| Some(Some(v))).ok_or(FAILED),
    }
}

/// JavaScript `String(value)`.
pub(crate) fn shown(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

/// The leading number of a text, as `parseInt` and `parseFloat` read it.
pub(crate) fn leading(text: &str, fraction: bool) -> Option<f64> {
    let text = text.trim_start();
    let mut end = 0;
    let mut dot = !fraction;
    for (at, c) in text.char_indices() {
        let sign = at == 0 && (c == '-' || c == '+');
        let point = c == '.' && !dot;
        if !(sign || point || c.is_ascii_digit()) {
            break;
        }
        dot |= point;
        end = at + 1;
    }
    text[..end].parse().ok()
}

/// `null` for a placeholder or empty MAC address.
pub(crate) fn clean_mac(mac: Option<&str>) -> Option<String> {
    let mac = mac?.trim();
    let upper = mac.to_ascii_uppercase();
    let parts: Vec<&str> = upper.split([':', '-']).collect();
    let repeated = parts.len() == 6 && parts.iter().all(|p| Some(p) == parts.first());
    let known = [
        "AA:BB:CC:DD:EE:FF",
        "11:22:33:44:55:66",
        "DE:AD:BE:EF:DE:AD",
    ];
    (!mac.is_empty() && !repeated && !known.contains(&upper.as_str())).then(|| mac.to_owned())
}

/// `new Date(value)`; a date without a time, saved as an expiry, means the end of that day in Jakarta.
pub(crate) fn date(
    value: &Value,
    offset: TimeDelta,
    end_of_day: bool,
) -> Result<NaiveDateTime, ApiError> {
    let at = parse_js_date(value, offset).ok_or(FAILED)?.naive_utc();
    let day_only = value
        .as_str()
        .is_some_and(|s| s.len() == 10 && s.bytes().filter(|b| *b == b'-').count() == 2);
    if end_of_day && day_only {
        at.date().and_hms_milli_opt(16, 59, 59, 999).ok_or(FAILED)
    } else {
        Ok(at)
    }
}

/// What the request changes, read before anything is written.
pub(crate) enum Field {
    Text(Option<String>),
    Flag(bool),
    Number(Option<i64>),
    Real(Option<f64>),
    Date(NaiveDateTime),
}

fn changes(
    body: &Body,
    offset: TimeDelta,
    due_date: Option<NaiveDateTime>,
) -> Result<Vec<(&'static str, Field)>, ApiError> {
    let mut set: Vec<(&'static str, Field)> = Vec::new();
    let text = |v: &str| Field::Text(Some(v.to_owned()));
    for column in [
        "username",
        "password",
        "profileId",
        "name",
        "phone",
        "status",
    ] {
        if let Some(value) = given(body, column)? {
            set.push((column, text(value)));
        }
    }
    for (name, column) in [
        ("routerId", "routerId"),
        ("areaId", "areaId"),
        ("installerId", "installer_id"),
        ("discountNote", "discountNote"),
    ] {
        if let Some(value) = body.get(name) {
            let value = if truthy(value) {
                Some(value.as_str().ok_or(FAILED)?.to_owned())
            } else {
                None
            };
            set.push((column, Field::Text(value)));
        }
    }
    for column in [
        "email",
        "address",
        "ipAddress",
        "comment",
        "idCardNumber",
        "idCardPhoto",
    ] {
        if let Some(value) = sent(body, column)? {
            set.push((column, Field::Text(value.map(str::to_owned))));
        }
    }
    if let Some(value) = body.get("macAddress") {
        let mac = if truthy(value) {
            clean_mac(Some(value.as_str().ok_or(FAILED)?))
        } else {
            None
        };
        set.push(("macAddress", Field::Text(mac)));
    }
    for column in ["latitude", "longitude"] {
        if let Some(value) = body.get(column) {
            let value = if truthy(value) {
                Some(leading(&shown(value), true).ok_or(FAILED)?)
            } else {
                None
            };
            set.push((column, Field::Real(value)));
        }
    }
    for (column, allowed) in [
        ("subscriptionType", &["POSTPAID", "PREPAID"][..]),
        ("connectionType", &["PPPOE", "STATIC_IP", "HOTSPOT"][..]),
    ] {
        if let Some(value) = given(body, column)? {
            if !allowed.contains(&value) {
                return Err(FAILED);
            }
            set.push((column, text(value)));
        }
    }
    if body.get("billingDay").is_some() {
        set.push(("billingDay", Field::Number(Some(billing_day(body)?))));
    }
    if let Some(mode @ ("DUE_DATE" | "PAYMENT_DATE")) =
        body.get("postpaidIsolirMode").and_then(Value::as_str)
    {
        set.push(("postpaidIsolirMode", text(mode)));
    }
    let expiry = match body.get("expiredAt") {
        Some(value) if truthy(value) => Some(date(value, offset, true)?),
        _ => None,
    };
    if let Some(at) = due_date.or(expiry) {
        set.push(("expiredAt", Field::Date(at)));
    }
    for column in ["autoRenewal", "autoIsolationEnabled"] {
        if let Some(value) = body.get(column) {
            set.push((column, Field::Flag(value.as_bool().ok_or(FAILED)?)));
        }
    }
    if let Some(value) = body.get("installationPhotos") {
        let json = (!value.is_null()).then(|| value.to_string());
        set.push(("installationPhotos", Field::Text(json)));
    }
    if body.get("followRoad").is_some() {
        set.push(("followRoad", Field::Flag(body.has("followRoad"))));
    }
    if let Some(value) = body.get("registeredAt").filter(|v| truthy(v)) {
        set.push(("createdAt", Field::Date(date(value, offset, false)?)));
    }
    if let Some(value) = body.get("discount") {
        #[allow(clippy::cast_possible_truncation)]
        let amount = leading(&shown(value), false).map_or(0, |n| n as i64);
        set.push(("discount", Field::Number(Some(amount))));
    }
    Ok(set)
}

/// The billing day sent, kept within 1..28.
pub(crate) fn billing_day(body: &Body) -> Result<i64, ApiError> {
    let value = body.get("billingDay").ok_or(FAILED)?;
    let day = leading(&shown(value), false).ok_or(FAILED)?;
    #[allow(clippy::cast_possible_truncation)]
    Ok(day.clamp(1.0, 28.0) as i64)
}

async fn save(
    pool: &MySqlPool,
    id: &str,
    set: Vec<(&'static str, Field)>,
) -> Result<(), sqlx::Error> {
    let mut query = QueryBuilder::<MySql>::new("UPDATE pppoe_users SET updatedAt = ");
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

pub(crate) async fn exists(
    pool: &MySqlPool,
    sql: &'static str,
    value: &str,
) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query(sql)
        .bind(value)
        .fetch_optional(pool)
        .await?
        .is_some())
}

pub async fn collection(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let (admin, _) = require_admin(&state, &headers, &["customers.edit"]).await?;
    let body = Body::parse(&bytes).ok_or(FAILED)?;
    if !body.has("id") {
        return Err(refused(StatusCode::BAD_REQUEST, "User ID is required"));
    }
    let id = body.get("id").and_then(Value::as_str).ok_or(FAILED)?;
    update(&state, &headers, &admin, id, &body).await
}

pub async fn one(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let (admin, _) = require_admin(&state, &headers, &["customers.edit"]).await?;
    let body = Body::parse(&bytes).ok_or(FAILED)?;
    update(&state, &headers, &admin, &id, &body).await
}

async fn update(
    state: &AppState,
    headers: &HeaderMap,
    admin: &Admin,
    id: &str,
    body: &Body,
) -> Result<Json<Value>, ApiError> {
    let pool = &state.pool;
    let Some(current) = load(pool, id).await.map_err(failed)? else {
        return Err(refused(StatusCode::NOT_FOUND, "User not found not found"));
    };
    if let Some(name) = given(body, "username")?
        && name != current.username
        && exists(pool, "SELECT 1 FROM pppoe_users WHERE username = ?", name)
            .await
            .map_err(failed)?
    {
        return Err(refused(
            StatusCode::CONFLICT,
            format!("Username \"{name}\" already exists"),
        ));
    }
    let profile = given(body, "profileId")?;
    if let Some(profile) = profile
        && Some(profile) != current.profile.as_deref()
        && !exists(pool, "SELECT 1 FROM pppoe_profiles WHERE id = ?", profile)
            .await
            .map_err(failed)?
    {
        return Err(refused(
            StatusCode::NOT_FOUND,
            "Profile not found not found",
        ));
    }
    if let Some(installer) = given(body, "installerId")? {
        let active: Option<bool> =
            sqlx::query_scalar("SELECT isActive FROM installers WHERE id = ?")
                .bind(installer)
                .fetch_optional(pool)
                .await
                .map_err(failed)?;
        let message = match active {
            None => Some("Instalatur tidak ditemukan"),
            Some(false) if current.installer.as_deref() != Some(installer) => {
                Some("Instalatur sudah nonaktif, pilih instalatur lain")
            }
            Some(_) => None,
        };
        if let Some(message) = message {
            return Err(refused(StatusCode::BAD_REQUEST, message));
        }
    }
    if let Some(router) = given(body, "routerId")?
        && !exists(pool, "SELECT 1 FROM nas WHERE id = ?", router)
            .await
            .map_err(failed)?
    {
        return Err(refused(StatusCode::NOT_FOUND, "Router not found not found"));
    }

    let clock = CompanyClock::load(pool, state.fallback_timezone)
        .await
        .map_err(failed)?;
    // On DUE_DATE the isolation date is always the next billing day.
    let subscription = given(body, "subscriptionType")?.unwrap_or(&current.subscription);
    let mode = match body.get("postpaidIsolirMode").and_then(Value::as_str) {
        Some(mode @ ("DUE_DATE" | "PAYMENT_DATE")) => mode,
        _ => &current.isolir_mode,
    };
    let due_date = if subscription == "POSTPAID" && mode == "DUE_DATE" {
        let day = match body.get("billingDay") {
            Some(_) => Some(billing_day(body)?),
            None => current.billing_day,
        };
        let days = CompanyClock::new(state.fallback_timezone);
        isolir_date_after_payment(&days, &clock, day, None, Utc::now().naive_utc())
    } else {
        None
    };

    save(pool, id, changes(body, clock.offset(), due_date)?)
        .await
        .map_err(failed)?;
    let user = customers::row(pool, id)
        .await
        .map_err(failed)?
        .ok_or(FAILED)?;

    if needs_resync(body, &current)
        && let Err(error) = resync(pool, id, &current, body).await
    {
        tracing::error!(%error, "RADIUS re-sync failed");
    }
    log(pool, headers, admin, id, &current, body, &user).await;
    Ok(Json(json!({ "success": true, "user": user })))
}

fn changed_connection<'a>(body: &'a Body, current: &Current) -> Option<&'a str> {
    body.get("connectionType")
        .and_then(Value::as_str)
        .filter(|kind| !kind.is_empty() && *kind != current.connection)
}

fn needs_resync(body: &Body, current: &Current) -> bool {
    let status = body
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty() && s != current.status);
    body.has("username")
        || body.has("password")
        || body.has("profileId")
        || body.get("ipAddress").is_some()
        || body.get("routerId").is_some()
        || status
        || changed_connection(body, current).is_some()
        || body.has("forceSyncMikrotik")
}

/// The customer as it is after the edit, for the RADIUS rows and the queued work.
struct After<'a> {
    id: &'a str,
    username: &'a str,
    password: &'a str,
    status: &'a str,
    connection: &'a str,
    router: Option<&'a str>,
    address: Option<&'a str>,
    mac: Option<String>,
}

impl After<'_> {
    fn comment(&self) -> String {
        format!("Salfanet-{}", self.id.chars().take(8).collect::<String>())
    }

    fn closed(&self) -> bool {
        matches!(self.status, "blocked" | "stop")
    }
}

async fn resync(
    pool: &MySqlPool,
    id: &str,
    current: &Current,
    body: &Body,
) -> Result<(), sqlx::Error> {
    let text = |name: &str| {
        body.get(name)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
    };
    let filled = |value: Option<&'_ str>| value.filter(|v| !v.is_empty()).map(str::to_owned);
    let router = match body.get("routerId") {
        Some(value) => filled(value.as_str()),
        None => filled(current.router.as_deref()),
    };
    let address = match body.get("ipAddress") {
        Some(value) => filled(value.as_str()),
        None => filled(current.address.as_deref()),
    };
    let mac = match body.get("macAddress") {
        Some(value) => clean_mac(value.as_str()),
        None => clean_mac(current.mac.as_deref()),
    };
    let after = After {
        id,
        username: text("username").unwrap_or(&current.username),
        password: text("password").unwrap_or(&current.password),
        status: text("status").unwrap_or(&current.status),
        connection: text("connectionType").unwrap_or(&current.connection),
        router: router.as_deref(),
        address: address.as_deref(),
        mac,
    };
    let group: Option<(String, Option<String>, String)> = sqlx::query_as(
        "SELECT p.groupName, p.mikrotikProfileName, p.name FROM pppoe_users u
           JOIN pppoe_profiles p ON p.id = u.profileId WHERE u.id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;

    let mut tx = pool.begin().await?;
    rows(
        &mut tx,
        current,
        &after,
        group.as_ref().map(|g| g.0.as_str()),
    )
    .await?;
    sqlx::query(
        "UPDATE pppoe_users SET syncedToRadius = 1, lastSyncAt = ?, updatedAt = ? WHERE id = ?",
    )
    .bind(now_ms())
    .bind(now_ms())
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let profile = group.and_then(|(group, mikrotik, name)| {
        [mikrotik.unwrap_or_default(), group, name]
            .into_iter()
            .find(|v| !v.is_empty())
    });
    queue(&mut tx, current, &after, body, profile).await?;
    tx.commit().await
}

/// Takes the old RADIUS rows away and writes the ones the edited customer should have.
async fn rows(
    tx: &mut Transaction<'_, MySql>,
    current: &Current,
    after: &After<'_>,
    group: Option<&str>,
) -> Result<(), sqlx::Error> {
    let old = current.router.as_deref().unwrap_or_default();
    let new = after.router.unwrap_or_default();
    for table in ["radcheck", "radreply", "radusergroup"] {
        let sql = format!(
            "DELETE FROM {table} WHERE username = ? AND (nas_identifier IN (?, ?) OR nas_identifier IS NULL)"
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(&current.username)
            // An empty name stands for no router and matches no row.
            .bind((!old.is_empty()).then_some(old))
            .bind((!new.is_empty()).then_some(new))
            .execute(&mut **tx)
            .await?;
    }
    if current.username != after.username {
        for sql in [
            "UPDATE radacct SET username = ? WHERE username = ?",
            "UPDATE radpostauth SET username = ? WHERE username = ?",
        ] {
            sqlx::query(sql)
                .bind(after.username)
                .bind(&current.username)
                .execute(&mut **tx)
                .await?;
        }
    }
    if after.closed() {
        return Ok(());
    }
    let address = match after.connection {
        "PPPOE" if after.status != "isolated" => after.address,
        "STATIC_IP" => after.address,
        _ => None,
    };
    if after.connection == "PPPOE" {
        sqlx::query(
            "INSERT INTO radcheck (username, attribute, op, value, nas_identifier)
             VALUES (?, 'Cleartext-Password', ':=', ?, ?)",
        )
        .bind(after.username)
        .bind(after.password)
        .bind(after.router)
        .execute(&mut **tx)
        .await?;
        let (group, priority) = if after.status == "isolated" {
            ("isolir", 1)
        } else {
            (group.filter(|g| !g.is_empty()).unwrap_or("isolir"), 0)
        };
        sqlx::query(
            "INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES (?, ?, ?, ?)",
        )
        .bind(after.username)
        .bind(group)
        .bind(priority)
        .bind(after.router)
        .execute(&mut **tx)
        .await?;
    }
    if let Some(address) = address {
        sqlx::query(
            "INSERT INTO radreply (username, attribute, op, value, nas_identifier)
             VALUES (?, 'Framed-IP-Address', ':=', ?, ?)",
        )
        .bind(after.username)
        .bind(address)
        .bind(after.router)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// The session and router work, as the legacy service queues it.
async fn queue(
    tx: &mut Transaction<'_, MySql>,
    current: &Current,
    after: &After<'_>,
    body: &Body,
    profile: Option<String>,
) -> Result<(), sqlx::Error> {
    let now = now_ms();
    let id = after.id;
    let renamed = current.username != after.username;
    let connection_changed = changed_connection(body, current).is_some();
    let kick = |name: &str| json!({ "username": name });
    outbox::enqueue(tx, id, "reload_radius", &json!({}), now).await?;
    if renamed || body.has("password") {
        outbox::enqueue(tx, id, "coa_disconnect", &kick(&current.username), now).await?;
    }
    if body.has("status")
        && after.status != current.status
        && matches!(after.status, "blocked" | "stop" | "isolated")
    {
        outbox::enqueue(tx, id, "coa_disconnect", &kick(after.username), now).await?;
    }
    if connection_changed {
        let entity = format!("{id}_ct_coa");
        outbox::enqueue(tx, &entity, "coa_disconnect", &kick(&current.username), now).await?;
    }

    let Some(router) = after.router else {
        return Ok(());
    };
    let mode: Option<Option<String>> = sqlx::query_scalar("SELECT authMode FROM nas WHERE id = ?")
        .bind(router)
        .fetch_optional(&mut **tx)
        .await?;
    // A RADIUS router keeps a disabled secret as a backup.
    let disabled = after.closed() || mode.flatten().as_deref() == Some("radius");
    let profile = if after.status == "isolated" {
        Some("isolir".to_owned())
    } else {
        profile
    };
    // `profile` is left out of the payload when there is none.
    let with_profile = |payload: Value| {
        let mut map = match payload {
            Value::Object(map) => map,
            _ => Map::new(),
        };
        if let Some(profile) = &profile {
            map.insert("profile".to_owned(), json!(profile));
        }
        Value::Object(map)
    };
    let secret = with_profile(json!({
        "routerId": router, "username": after.username, "password": after.password,
        "disabled": disabled, "comment": after.comment(),
    }));
    let address = after.address.unwrap_or_default();
    let mac = after.mac.as_deref().unwrap_or_default();
    let arp = json!({ "routerId": router, "ipAddress": address, "macAddress": mac, "comment": after.comment() });
    let hotspot = |extra: Value| {
        let mut map = with_profile(json!({
            "routerId": router, "password": after.password, "ipAddress": address,
            "disabled": disabled, "comment": after.comment(),
        }));
        if let (Value::Object(map), Value::Object(extra)) = (&mut map, extra) {
            map.extend(extra);
        }
        map
    };
    let removed = json!({ "routerId": router, "username": current.username });

    if connection_changed {
        match current.connection.as_str() {
            "PPPOE" => {
                let entity = format!("{id}_old_secret");
                outbox::enqueue(tx, &entity, "sync_mikrotik_delete", &removed, now).await?;
            }
            "STATIC_IP" => {
                let entity = format!("{id}_old_arp");
                let payload = json!({
                    "routerId": router,
                    "ipAddress": current.address.as_deref().unwrap_or_default(),
                    "macAddress": current.mac.as_deref().unwrap_or_default(),
                });
                outbox::enqueue(tx, &entity, "sync_mikrotik_arp_delete", &payload, now).await?;
            }
            "HOTSPOT" => {
                let entity = format!("{id}_old_hotspot");
                outbox::enqueue(tx, &entity, "sync_mikrotik_hotspot_delete", &removed, now).await?;
            }
            _ => {}
        }
        match after.connection {
            "PPPOE" => outbox::enqueue(tx, id, "sync_mikrotik_create", &secret, now).await?,
            "STATIC_IP" => outbox::enqueue(tx, id, "sync_mikrotik_arp_create", &arp, now).await?,
            "HOTSPOT" => {
                let payload = hotspot(json!({ "username": after.username }));
                outbox::enqueue(tx, id, "sync_mikrotik_hotspot_create", &payload, now).await?;
            }
            _ => {}
        }
        return Ok(());
    }
    match after.connection {
        "PPPOE" => {
            if renamed {
                let entity = format!("{id}_old");
                outbox::enqueue(tx, &entity, "sync_mikrotik_delete", &removed, now).await?;
            }
            outbox::enqueue(tx, id, "sync_mikrotik_create", &secret, now).await?;
        }
        "STATIC_IP" if body.get("ipAddress").is_some() || body.get("macAddress").is_some() => {
            let payload = json!({
                "routerId": router,
                "oldIpAddress": current.address.as_deref().unwrap_or_default(),
                "newIpAddress": address,
                "macAddress": mac,
                "comment": after.comment(),
            });
            outbox::enqueue(tx, id, "sync_mikrotik_arp_update", &payload, now).await?;
        }
        "HOTSPOT"
            if body.has("username") || body.has("password") || body.get("ipAddress").is_some() =>
        {
            let payload =
                hotspot(json!({ "oldUsername": current.username, "newUsername": after.username }));
            outbox::enqueue(tx, id, "sync_mikrotik_hotspot_update", &payload, now).await?;
        }
        _ => {}
    }
    Ok(())
}

async fn log(
    pool: &MySqlPool,
    headers: &HeaderMap,
    admin: &Admin,
    id: &str,
    current: &Current,
    body: &Body,
    user: &Value,
) {
    let after = |name: &str| user.get(name).and_then(Value::as_str);
    let mut changes = Map::new();
    for (name, was) in [
        ("username", after("username")),
        ("profileId", after("profileId")),
        ("status", Some(current.status.as_str())),
    ] {
        if let Some(value) = body.get(name)
            && value.as_str() != was
        {
            changes.insert(name.to_owned(), value.clone());
        }
    }
    if let Some(kind) = changed_connection(body, current) {
        changes.insert(
            "connectionType".to_owned(),
            json!({ "from": current.connection, "to": kind }),
        );
    }
    let name = after("username").unwrap_or(&current.username);
    audit::record_for(
        pool,
        Some(&admin.id),
        Entry {
            username: Some(admin.username.as_str())
                .filter(|n| !n.is_empty())
                .unwrap_or("Admin"),
            role: Some(&admin.role),
            action: "UPDATE_PPPOE_USER",
            description: format!("Updated PPPoE user: {name}"),
            module: "pppoe",
            ip_address: Some(&client_address(headers)),
            metadata: Some(json!({ "userId": id, "changes": changes })),
        },
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_values_as_the_legacy_service_does() {
        assert_eq!(leading("12abc", false), Some(12.0));
        assert_eq!(leading("-6.25 S", true), Some(-6.25));
        assert_eq!(leading("null", false), None);
        assert_eq!(
            clean_mac(Some(" 4C:5E:0C:01:02:03 ")).as_deref(),
            Some("4C:5E:0C:01:02:03")
        );
        for mac in [
            "",
            "00:00:00:00:00:00",
            "aa:bb:cc:dd:ee:ff",
            "22-22-22-22-22-22",
        ] {
            assert_eq!(clean_mac(Some(mac)), None, "{mac}");
        }
    }
}

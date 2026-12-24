//! `POST`, `PUT` and `DELETE /api/network/routers`.
//!
//! A new or changed login is tried on the router before it is saved, as in the legacy route. FreeRADIUS is not
//! restarted from here: the list of routers it accepts is kept up to date by the check the installer schedules every
//! minute.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use salfanet_auth::Admin;
use salfanet_domain::{
    audit::{self, Entry},
    outbox, routers,
};
use salfanet_integrations::mikrotik::{Endpoint, sync};
use secrecy::SecretString;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{MySql, MySqlPool, QueryBuilder, Row};

use crate::{
    AppState,
    admin::require_admin,
    areas::client_address,
    body::{Body, truthy},
    cache::ROUTERS_KEY,
    collector_setoran::now_ms,
    error::ApiError,
    invoice_generate::{hex, random},
    pppoe_create::Plan,
    pppoe_update::{Field, leading, shown},
};

fn refused(status: StatusCode, message: impl Into<String>) -> ApiError {
    ApiError::Rejected(status, message.into())
}

/// Logs the reason and answers the route's own failure.
fn failure<E: std::fmt::Display>(message: &'static str) -> impl Fn(E) -> ApiError {
    move |error| {
        tracing::error!(%error, "{message}");
        ApiError::Failed(message)
    }
}

fn given<'a>(
    body: &'a Body,
    name: &str,
    failed: &'static str,
) -> Result<Option<&'a str>, ApiError> {
    match body.get(name) {
        Some(value) if truthy(value) => value.as_str().map(Some).ok_or(ApiError::Failed(failed)),
        _ => Ok(None),
    }
}

fn whole(value: &Value) -> Option<i64> {
    #[allow(clippy::cast_possible_truncation)]
    leading(&shown(value), false).map(|n| n as i64)
}

fn short(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect()
}

fn coordinate(body: &Body, name: &str, failed: &'static str) -> Result<Option<f64>, ApiError> {
    match body.get(name) {
        Some(value) if truthy(value) => leading(&shown(value), true)
            .map(Some)
            .ok_or(ApiError::Failed(failed)),
        _ => Ok(None),
    }
}

fn is_mikrotik(kind: Option<&str>) -> bool {
    !matches!(kind, Some("gateway" | "other"))
}

fn endpoint(host: &str, port: i64, username: &str, password: &str) -> Endpoint {
    Endpoint {
        host: host.to_owned(),
        port: u16::try_from(port).unwrap_or(8728),
        username: username.to_owned(),
        password: SecretString::from(password),
    }
}

async fn log(
    pool: &MySqlPool,
    headers: &HeaderMap,
    admin: &Admin,
    action: &str,
    description: String,
    metadata: Value,
) {
    audit::record_for(
        pool,
        Some(&admin.id),
        Entry {
            username: Some(admin.username.as_str())
                .filter(|n| !n.is_empty())
                .unwrap_or("Admin"),
            role: Some(&admin.role),
            action,
            description,
            module: "network",
            ip_address: Some(&client_address(headers)),
            metadata: Some(metadata),
        },
    )
    .await;
}

pub async fn create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    const FAILED: &str = "Failed to add router";
    let (admin, _) = require_admin(&state, &headers, &["routers.manage"]).await?;
    let body = Body::parse(&bytes).ok_or(ApiError::Failed(FAILED))?;
    let bad = |message: &str| refused(StatusCode::BAD_REQUEST, message);
    let text = |name: &str| given(&body, name, FAILED);
    if !body.has("name") || !body.has("ipAddress") {
        return Err(bad("Name and IP address are required"));
    }
    let kind = text("type")?;
    let mikrotik = is_mikrotik(kind);
    if mikrotik && (!body.has("username") || !body.has("password")) {
        return Err(bad(
            "Username and password are required for MikroTik routers",
        ));
    }
    let name = text("name")?.unwrap_or_default();
    let address = text("ipAddress")?.unwrap_or_default();
    let (username, password) = (text("username")?, text("password")?);
    let port = body
        .get("port")
        .and_then(whole)
        .filter(|p| *p != 0)
        .unwrap_or(8728);
    let secret = match text("secret")? {
        Some(secret) => secret.to_owned(),
        None => hex(&random::<12>().map_err(failure(FAILED))?),
    };
    // The address FreeRADIUS sees; the management address unless another is given.
    let nasname = text("nasIpAddress")?.unwrap_or(address);
    let vpn = text("vpnClientId")?;
    let (latitude, longitude) = (
        coordinate(&body, "latitude", FAILED)?,
        coordinate(&body, "longitude", FAILED)?,
    );

    let pool = &state.pool;
    let taken: Option<String> = sqlx::query_scalar(
        "SELECT name FROM nas WHERE nasname = ? AND ports = 1812 AND secret = ? LIMIT 1",
    )
    .bind(nasname)
    .bind(&secret)
    .fetch_optional(pool)
    .await
    .map_err(failure(FAILED))?;
    if let Some(taken) = taken {
        return Err(ApiError::Detailed(
            StatusCode::CONFLICT,
            "Router dengan kombinasi IP, Port RADIUS, dan Secret yang sama sudah ada. Gunakan port atau secret berbeda.",
            format!("Existing router: {taken}"),
        ));
    }
    if mikrotik && vpn.is_none() {
        let router = endpoint(
            address,
            port,
            username.unwrap_or_default(),
            password.unwrap_or_default(),
        );
        if let Err(error) = sync::check_login(&router).await {
            return Err(bad(&format!("Failed to connect to router: {error}")));
        }
    }

    let id = uuid::Uuid::new_v4().to_string();
    let now = now_ms();
    let gateway = kind == Some("gateway");
    sqlx::query(
        "INSERT INTO nas (id, name, nasname, shortname, `type`, authMode, ipAddress, username, password, port, secret,
            ports, description, latitude, longitude, vpnClientId, isActive, createdAt, updatedAt)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1812, ?, ?, ?, ?, 1, ?, ?)",
    )
    .bind(&id)
    .bind(name)
    .bind(nasname)
    .bind(short(name))
    .bind(kind.unwrap_or("mikrotik"))
    .bind(text("authMode")?.unwrap_or("radius"))
    .bind(address)
    .bind(username)
    .bind(password)
    .bind(port)
    .bind(&secret)
    .bind(if gateway {
        format!("Gateway - {name}")
    } else {
        format!("MikroTik Router - {name}")
    })
    .bind(latitude)
    .bind(longitude)
    .bind(vpn)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await
    .map_err(failure(FAILED))?;
    let router = routers::one(pool, &id)
        .await
        .map_err(failure(FAILED))?
        .ok_or(ApiError::Failed(FAILED))?;
    log(
        pool,
        &headers,
        &admin,
        "ADD_ROUTER",
        format!("Added new router: {name}"),
        json!({ "routerId": id, "routerName": name, "ipAddress": address, "nasIpAddress": nasname }),
    )
    .await;
    state.cache.delete(ROUTERS_KEY).await;
    Ok(Json(json!({
        "success": true,
        "router": router.record,
        "message": if gateway { "Gateway added successfully" } else { "Router added and connection test successful" },
    })))
}

struct Current {
    kind: String,
    mode: String,
    address: String,
    username: Option<String>,
    password: Option<String>,
    port: i32,
    vpn: Option<String>,
}

async fn load(pool: &MySqlPool, id: &str) -> Result<Option<Current>, sqlx::Error> {
    sqlx::query(
        "SELECT `type`, authMode, ipAddress, username, password, port, vpnClientId FROM nas WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    .map(|row| {
        Ok(Current {
            kind: row.try_get(0)?,
            mode: row.try_get(1)?,
            address: row.try_get(2)?,
            username: row.try_get(3)?,
            password: row.try_get(4)?,
            port: row.try_get(5)?,
            vpn: row.try_get(6)?,
        })
    })
    .transpose()
}

const UPDATE_FAILED: &str = "Failed to update router";

pub async fn update(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    const FAILED: ApiError = ApiError::Failed(UPDATE_FAILED);
    let (admin, _) = require_admin(&state, &headers, &["routers.manage"]).await?;
    let body = Body::parse(&bytes).ok_or(FAILED)?;
    let text = |name: &str| given(&body, name, UPDATE_FAILED);
    let Some(id) = text("id")? else {
        return Err(refused(StatusCode::BAD_REQUEST, "Router ID is required"));
    };
    let pool = &state.pool;
    let set = changes(&body)?;
    let Some(current) = load(pool, id).await.map_err(failure(UPDATE_FAILED))? else {
        return Err(refused(StatusCode::NOT_FOUND, "Router not found"));
    };
    let mikrotik = is_mikrotik(Some(text("type")?.unwrap_or(&current.kind)));
    let through_vpn = match body.get("vpnClientId") {
        Some(value) => truthy(value),
        None => current.vpn.as_ref().is_some_and(|v| !v.is_empty()),
    };
    if mikrotik
        && !through_vpn
        && ["username", "password", "port"]
            .iter()
            .any(|name| body.has(name))
    {
        let port = match body.get("port").filter(|p| truthy(p)) {
            Some(port) => whole(port).ok_or(FAILED)?,
            None => i64::from(if current.port == 0 {
                8728
            } else {
                current.port
            }),
        };
        let router = endpoint(
            text("ipAddress")?.unwrap_or(&current.address),
            port,
            text("username")?.unwrap_or(current.username.as_deref().unwrap_or_default()),
            text("password")?.unwrap_or(current.password.as_deref().unwrap_or_default()),
        );
        if let Err(error) = sync::check_login(&router).await {
            return Err(ApiError::Detailed(
                StatusCode::BAD_REQUEST,
                "Failed to connect with new credentials",
                error.to_string(),
            ));
        }
    }
    save(pool, id, set).await.map_err(failure(UPDATE_FAILED))?;

    let mode = text("authMode")?;
    let changed =
        mikrotik && !current.mode.is_empty() && mode.is_some_and(|mode| mode != current.mode);
    let mut migration = Value::Null;
    if changed && let Some(mode @ ("local" | "radius")) = mode {
        match migrate(pool, id, mode).await {
            Ok(users) => {
                let way = if mode == "local" {
                    "radius→local"
                } else {
                    "local→radius"
                };
                migration = json!({ "triggered": true, "mode": way, "usersAffected": users });
            }
            Err(error) => tracing::error!(%error, "customers of the router not queued"),
        }
    }

    let router = routers::one(pool, id)
        .await
        .map_err(failure(UPDATE_FAILED))?
        .ok_or(FAILED)?;
    let mut what = Map::new();
    for name in ["name", "ipAddress", "nasIpAddress"] {
        if let Some(value) = body.get(name).filter(|v| truthy(v)) {
            what.insert(name.to_owned(), value.clone());
        }
    }
    if let Some(active) = body.get("isActive") {
        what.insert("isActive".to_owned(), active.clone());
    }
    if changed {
        what.insert("authModeChanged".to_owned(), json!(true));
    }
    if !migration.is_null() {
        what.insert("authModeMigration".to_owned(), migration.clone());
    }
    let name = router.name().to_owned();
    log(
        pool,
        &headers,
        &admin,
        "UPDATE_ROUTER",
        format!("Updated router: {name}"),
        json!({ "routerId": id, "routerName": name, "changes": what }),
    )
    .await;
    state.cache.delete(ROUTERS_KEY).await;
    Ok(Json(json!({
        "success": true,
        "router": router,
        "vpnClientChanged": body.get("vpnClientId").is_some(),
        "authModeMigration": migration,
    })))
}

fn changes(body: &Body) -> Result<Vec<(&'static str, Field)>, ApiError> {
    const FAILED: ApiError = ApiError::Failed(UPDATE_FAILED);
    let text = |name: &str| given(body, name, UPDATE_FAILED);
    let mut set = Vec::new();
    let some = |value: &str| Field::Text(Some(value.to_owned()));
    if let Some(name) = text("name")? {
        set.push(("name", some(name)));
        let short = short(name);
        if !short.is_empty() {
            set.push(("shortname", Field::Text(Some(short))));
        }
    }
    for (name, column) in [
        ("type", "`type`"),
        ("authMode", "authMode"),
        ("ipAddress", "ipAddress"),
        ("secret", "secret"),
    ] {
        if let Some(value) = text(name)? {
            set.push((column, some(value)));
        }
    }
    let nasname = match text("nasIpAddress")? {
        Some(address) => Some(address),
        None => match text("nasname")? {
            Some(address) => Some(address),
            None => text("ipAddress")?,
        },
    };
    if let Some(nasname) = nasname {
        set.push(("nasname", some(nasname)));
    }
    for column in ["vpnClientId", "username", "password"] {
        if body.get(column).is_some() {
            set.push((column, Field::Text(text(column)?.map(str::to_owned))));
        }
    }
    if let Some(port) = body.get("port").filter(|p| truthy(p)) {
        set.push(("port", Field::Number(Some(whole(port).ok_or(FAILED)?))));
    }
    if let Some(active) = body.get("isActive") {
        set.push(("isActive", Field::Flag(active.as_bool().ok_or(FAILED)?)));
    }
    for column in ["latitude", "longitude"] {
        if body.get(column).is_some() {
            set.push((
                column,
                Field::Real(coordinate(body, column, UPDATE_FAILED)?),
            ));
        }
    }
    Ok(set)
}

async fn save(
    pool: &MySqlPool,
    id: &str,
    set: Vec<(&'static str, Field)>,
) -> Result<(), sqlx::Error> {
    let mut query = QueryBuilder::<MySql>::new("UPDATE nas SET updatedAt = ");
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

/// Queues the PPP secret and a reconnect for every customer of a router whose authentication moved: enabled secrets
/// when the router checks logins itself, disabled ones (a backup) when RADIUS does.
async fn migrate(pool: &MySqlPool, router: &str, mode: &str) -> Result<usize, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let users = sqlx::query(
        "SELECT u.id, u.username, u.password, u.status, p.id AS plan_id, p.name, p.groupName, p.mikrotikProfileName
           FROM pppoe_users u LEFT JOIN pppoe_profiles p ON p.id = u.profileId
          WHERE u.routerId = ? AND u.status IN ('active', 'isolated') AND u.connectionType = 'PPPOE'",
    )
    .bind(router)
    .fetch_all(&mut *tx)
    .await?;
    let now = now_ms();
    for user in &users {
        let id: String = user.try_get("id")?;
        let username: String = user.try_get("username")?;
        let status: String = user.try_get("status")?;
        let mut payload = json!({
            "routerId": router, "username": username, "password": user.try_get::<String, _>("password")?,
            "disabled": mode == "radius" || status == "isolated",
            "comment": format!("Salfanet-{}", id.chars().take(8).collect::<String>()),
        });
        if user.try_get::<Option<String>, _>("plan_id")?.is_some() {
            let plan = Plan::new(
                user.try_get("name")?,
                user.try_get("groupName")?,
                user.try_get("mikrotikProfileName")?,
            );
            if let (Value::Object(map), Some(profile)) = (&mut payload, plan.mikrotik) {
                map.insert("profile".to_owned(), json!(profile));
            }
        }
        outbox::enqueue(&mut tx, &id, "sync_mikrotik_create", &payload, now).await?;
        let kick = json!({ "username": username });
        outbox::enqueue(&mut tx, &format!("{id}_coa"), "coa_disconnect", &kick, now).await?;
    }
    tx.commit().await?;
    Ok(users.len())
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
    const FAILED: &str = "Failed to delete router";
    let (admin, _) = require_admin(&state, &headers, &["routers.manage"]).await?;
    let pool = &state.pool;
    let id = target
        .id
        .filter(|id| !id.is_empty())
        .ok_or_else(|| refused(StatusCode::BAD_REQUEST, "Router ID is required"))?;
    let found: Option<(String, String)> =
        sqlx::query_as("SELECT name, ipAddress FROM nas WHERE id = ?")
            .bind(&id)
            .fetch_optional(pool)
            .await
            .map_err(failure(FAILED))?;
    let Some((name, address)) = found else {
        return Err(refused(StatusCode::NOT_FOUND, "Router not found"));
    };
    sqlx::query("DELETE FROM nas WHERE id = ?")
        .bind(&id)
        .execute(pool)
        .await
        .map_err(failure(FAILED))?;
    log(
        pool,
        &headers,
        &admin,
        "DELETE_ROUTER",
        format!("Deleted router: {name}"),
        json!({ "routerId": id, "routerName": name, "ipAddress": address }),
    )
    .await;
    state.cache.delete(ROUTERS_KEY).await;
    Ok(Json(
        json!({ "success": true, "message": "Router deleted successfully" }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_names_keep_only_plain_letters_and_digits() {
        assert_eq!(short("Router Pusat #1 (É)"), "routerpusat1");
    }

    #[test]
    fn only_gateways_and_others_have_no_login() {
        assert!(is_mikrotik(None));
        assert!(is_mikrotik(Some("mikrotik")));
        assert!(!is_mikrotik(Some("gateway")));
    }
}

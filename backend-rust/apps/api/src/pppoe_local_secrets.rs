//! PPP secrets of routers that sign customers in by themselves (`authMode = local`):
//! `GET`/`POST /api/pppoe/users/sync-check` finds and adds missing ones, `POST /api/pppoe/users/migrate-local-auth`
//! writes them all. Nothing is sent to a router unless `RUST_ROUTER_ACCESS_ENABLED=true`.

use std::{collections::HashSet, sync::Arc};

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use salfanet_integrations::mikrotik::{
    access,
    sync::{Account, put_ppp_secret},
};
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row};

use crate::{AppState, admin::require, body::truthy, error::ApiError, router_access};

const CHECK_FAILED: ApiError = ApiError::Failed("Failed sync check");
const FIX_FAILED: ApiError = ApiError::Failed("Failed fix");
const MIGRATE_FAILED: ApiError = ApiError::Failed("Failed migrate");
const SWITCHED_OFF: &str = "Router access is disabled";

struct Customer {
    username: String,
    password: String,
    status: String,
    /// The profile name on the router.
    profile: Option<String>,
    /// The RADIUS group of the package.
    group: Option<String>,
}

const CUSTOMER: &str = "SELECT u.username, u.password, u.status, u.routerId, r.id AS nasId,
       CAST(r.authMode AS CHAR) AS authMode, p.groupName,
       COALESCE(NULLIF(p.mikrotikProfileName, ''), NULLIF(p.groupName, ''), p.name) AS routerProfile
  FROM pppoe_users u
  LEFT JOIN pppoe_profiles p ON p.id = u.profileId
  LEFT JOIN nas r ON r.id = u.routerId";

fn customer(row: &sqlx::mysql::MySqlRow) -> Result<Customer, sqlx::Error> {
    let text = |name: &str| {
        row.try_get::<Option<String>, _>(name)
            .map(|v| v.filter(|v| !v.is_empty()))
    };
    Ok(Customer {
        username: row.try_get("username")?,
        password: row.try_get("password")?,
        status: text("status")?.unwrap_or_default(),
        profile: text("routerProfile")?,
        group: text("groupName")?,
    })
}

/// The customers of one router who may sign in.
async fn of_router(pool: &MySqlPool, router: &str) -> Result<Vec<Customer>, sqlx::Error> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "{CUSTOMER} WHERE u.routerId = ? AND u.status IN ('active', 'isolated') ORDER BY u.id"
    )))
    .bind(router)
    .fetch_all(pool)
    .await?
    .iter()
    .map(customer)
    .collect()
}

/// Active local-mode routers that have API credentials, optionally only one.
async fn local_routers(
    pool: &MySqlPool,
    only: Option<&str>,
) -> Result<Vec<(String, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, name FROM nas
          WHERE isActive = 1 AND type = 'mikrotik' AND authMode = 'local'
            AND username IS NOT NULL AND password IS NOT NULL AND (? IS NULL OR id = ?)
          ORDER BY id",
    )
    .bind(only)
    .bind(only)
    .fetch_all(pool)
    .await
}

/// Adds the secret, or updates the one the router has. `Err` carries the reason shown to the admin.
async fn put(state: &AppState, router: &str, who: &Customer, disabled: bool) -> Result<(), String> {
    if !state.router_access {
        return Err(SWITCHED_OFF.to_owned());
    }
    let endpoint = router_access::endpoint(&state.pool, router)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "router not read");
            "Database query failed".to_owned()
        })?
        .ok_or_else(|| "Router not found or missing credentials".to_owned())?;
    let account = Account {
        username: &who.username,
        password: Some(&who.password),
        profile: who.profile.as_deref(),
        disabled,
        ..Account::default()
    };
    put_ppp_secret(&endpoint, &account)
        .await
        .map(drop)
        .map_err(|error| {
            tracing::warn!(%error, username = %who.username, "PPP secret not written");
            error.to_string()
        })
}

/// The secret names on the router. Like the legacy route, a router that cannot be read holds none.
async fn names(state: &AppState, router: &str) -> Result<HashSet<String>, sqlx::Error> {
    let Some(endpoint) = router_access::endpoint(&state.pool, router).await? else {
        return Ok(HashSet::new());
    };
    Ok(match access::ppp_secret_names(&endpoint).await {
        Ok(names) => names.into_iter().collect(),
        Err(error) => {
            tracing::warn!(%error, router, "PPP secrets not listed");
            HashSet::new()
        }
    })
}

pub async fn check(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["customers.view"]).await?;
    let failed = |error: sqlx::Error| {
        tracing::error!(%error, "PPP secret check failed");
        CHECK_FAILED
    };
    let mut missing = Vec::new();
    let mut checked = Vec::new();
    for (id, name) in local_routers(&state.pool, None).await.map_err(failed)? {
        let users = of_router(&state.pool, &id).await.map_err(failed)?;
        // Without router access nothing is known, so no customer is reported as missing.
        if !state.router_access {
            checked.push(json!({
                "routerId": id, "routerName": name, "dbCount": users.len(), "mtCount": 0,
                "error": SWITCHED_OFF,
            }));
            continue;
        }
        let held = names(&state, &id).await.map_err(failed)?;
        for who in users.iter().filter(|u| !held.contains(&u.username)) {
            missing.push(json!({
                "username": who.username,
                "routerId": id,
                "routerName": name,
                "profile": who.group.as_deref().unwrap_or_default(),
                "isIsolated": who.status == "isolated",
            }));
        }
        checked.push(json!({
            "routerId": id, "routerName": name, "dbCount": users.len(), "mtCount": held.len(),
        }));
    }
    let total = missing.len();
    Ok(Json(json!({
        "success": true,
        "missing": missing,
        "totalDb": total,
        "nasChecked": checked,
    })))
}

pub async fn fix(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["customers.edit"]).await?;
    let body: Value = serde_json::from_slice(&bytes).map_err(|_| FIX_FAILED)?;
    if body.is_null() {
        return Err(FIX_FAILED);
    }
    let Some(usernames) = body
        .get("usernames")
        .and_then(Value::as_array)
        .filter(|list| !list.is_empty())
    else {
        return Err(ApiError::Rejected(
            StatusCode::BAD_REQUEST,
            "usernames array required".to_owned(),
        ));
    };
    let mut failed = 0;
    let mut details = Vec::new();
    for wanted in usernames {
        let outcome = match wanted.as_str() {
            Some(username) => fix_one(&state, username).await,
            None => Err("Unknown error".to_owned()),
        };
        match outcome {
            Ok(()) => details.push(json!({ "username": wanted, "status": "ok" })),
            Err(reason) => {
                failed += 1;
                details.push(json!({ "username": wanted, "status": "error", "reason": reason }));
            }
        }
    }
    // In the legacy answer the count of successes is overwritten by `success: true`.
    Ok(Json(
        json!({ "success": true, "failed": failed, "details": details }),
    ))
}

async fn fix_one(state: &AppState, username: &str) -> Result<(), String> {
    let unread = |error: sqlx::Error| {
        tracing::warn!(%error, "customer not read");
        "Database query failed".to_owned()
    };
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{CUSTOMER} WHERE u.username = ?"
    )))
    .bind(username)
    .fetch_optional(&state.pool)
    .await
    .map_err(unread)?
    .ok_or_else(|| "Not found in DB".to_owned())?;
    let router: Option<String> = row.try_get("nasId").map_err(unread)?;
    let router = router.ok_or_else(|| "No router assigned".to_owned())?;
    let mode: Option<String> = row.try_get("authMode").map_err(unread)?;
    let who = customer(&row).map_err(unread)?;
    // A router that asks RADIUS keeps the secret as a disabled spare.
    let disabled = mode.as_deref() == Some("radius")
        || matches!(who.status.as_str(), "isolated" | "blocked" | "stop");
    put(state, &router, &who, disabled).await
}

pub async fn migrate(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["customers.edit"]).await?;
    // A body that is not JSON means every router.
    let body: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    if body.is_null() {
        return Err(MIGRATE_FAILED);
    }
    let only = match body.get("routerId").filter(|v| truthy(v)) {
        Some(id) => Some(id.as_str().ok_or(MIGRATE_FAILED)?),
        None => None,
    };
    let failure = |error: sqlx::Error| {
        tracing::error!(%error, "PPP secrets not migrated");
        MIGRATE_FAILED
    };
    let (mut all, mut success, mut failed) = (0, 0, 0);
    let mut per_router = Vec::new();
    for (id, name) in local_routers(&state.pool, only).await.map_err(failure)? {
        let users = of_router(&state.pool, &id).await.map_err(failure)?;
        let (mut done, mut lost) = (0, 0);
        for who in &users {
            match put(&state, &id, who, who.status == "isolated").await {
                Ok(()) => done += 1,
                Err(_) => lost += 1,
            }
        }
        all += users.len();
        success += done;
        failed += lost;
        per_router.push(json!({
            "routerId": id, "routerName": name, "total": users.len(), "success": done, "failed": lost,
        }));
    }
    Ok(Json(json!({
        "success": true,
        "message": format!("Migrasi selesai: {success} berhasil, {failed} gagal dari {all} pelanggan"),
        "summary": { "total": all, "success": success, "failed": failed },
        "perRouter": per_router,
    })))
}

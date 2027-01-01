//! `POST /api/pppoe/users/bulk-sync-radius`: writes the RADIUS rows of every customer, or of one router's
//! customers, again from the customer records, then the packages' speed and pool, the router's PPP secrets
//! and drops the open sessions.
//!
//! The legacy route also restarts FreeRADIUS. Customer and group rows are read from SQL on every login, so
//! nothing is restarted here.

use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

use axum::{Json, body::Bytes, extract::State, http::HeaderMap};
use salfanet_integrations::mikrotik::access;
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row};
use tokio::task::JoinSet;

use crate::{AppState, admin::require, collector_setoran::now_ms, error::ApiError, router_access};

const FAILED: ApiError = ApiError::Failed("Failed to sync users to RADIUS");
/// Sessions dropped at the same time.
const DROPS_AT_ONCE: usize = 10;

struct Customer {
    id: String,
    username: String,
    password: String,
    status: String,
    connection: String,
    profile: Option<String>,
    group: Option<String>,
    router_profile: Option<String>,
    router: Option<String>,
    router_name: Option<String>,
    radius_mode: bool,
    address: Option<String>,
}

impl Customer {
    fn signs_in(&self) -> bool {
        matches!(self.status.as_str(), "active" | "isolated")
    }
}

async fn customers(pool: &MySqlPool, router: Option<&str>) -> Result<Vec<Customer>, sqlx::Error> {
    sqlx::query(
        "SELECT u.id, u.username, u.password, u.status, u.connectionType, u.profileId, u.routerId, u.ipAddress,
                p.groupName, COALESCE(NULLIF(p.mikrotikProfileName, ''), NULLIF(p.groupName, ''), p.name) AS routerProfile,
                r.id AS nasId, r.name AS nasName, CAST(r.authMode AS CHAR) AS authMode
           FROM pppoe_users u
           LEFT JOIN pppoe_profiles p ON p.id = u.profileId
           LEFT JOIN nas r ON r.id = u.routerId
          WHERE ? IS NULL OR u.routerId = ?
          ORDER BY u.id",
    )
    .bind(router)
    .bind(router)
    .fetch_all(pool)
    .await?
    .iter()
    .map(|row| {
        let text = |name: &str| {
            row.try_get::<Option<String>, _>(name)
                .map(|v| v.filter(|v| !v.is_empty()))
        };
        Ok(Customer {
            id: row.try_get("id")?,
            username: row.try_get("username")?,
            password: row.try_get("password")?,
            status: text("status")?.unwrap_or_default(),
            connection: text("connectionType")?.unwrap_or_default(),
            profile: text("profileId")?,
            group: text("groupName")?,
            router_profile: text("routerProfile")?,
            router: text("routerId")?,
            router_name: text("nasName")?,
            radius_mode: text("authMode")?.as_deref() == Some("radius"),
            address: text("ipAddress")?,
        })
    })
    .collect()
}

/// `Mikrotik-Rate-Limit` and `Pool-Name` of one package's group.
async fn package(pool: &MySqlPool, id: &str) -> Result<(), sqlx::Error> {
    let Some(row) = sqlx::query(
        "SELECT groupName, rateLimit, downloadSpeed, uploadSpeed, radiusPoolName FROM pppoe_profiles WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(());
    };
    let group = row
        .try_get::<Option<String>, _>("groupName")?
        .unwrap_or_default();
    if group.is_empty() {
        return Ok(());
    }
    let down: i32 = row.try_get("downloadSpeed")?;
    let up: i32 = row.try_get("uploadSpeed")?;
    let filled = |name: &str| {
        row.try_get::<Option<String>, _>(name)
            .map(|v| v.filter(|v| !v.is_empty()))
    };
    // The same formula as the pinned legacy route and as `/api/pppoe/profiles/sync-radius`.
    let rate = filled("rateLimit")?.unwrap_or_else(|| format!("{down}M/{up}M"));
    let address_pool = filled("radiusPoolName")?
        .unwrap_or_else(|| format!("{}Mbps-Pool", if down == 0 { 10 } else { down }));

    let mut tx = pool.begin().await?;
    let known: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM radippool WHERE pool_name = ?")
        .bind(&address_pool)
        .fetch_one(&mut *tx)
        .await?;
    let mut wanted = vec![("Mikrotik-Rate-Limit", Some(rate))];
    // A pool that does not exist would turn the customers away, so its name is removed.
    wanted.push(("Pool-Name", (known > 0).then_some(address_pool)));
    for (attribute, value) in wanted {
        let Some(value) = value else {
            sqlx::query(
                "DELETE FROM radgroupreply WHERE groupname = ? AND attribute = ? ORDER BY id LIMIT 1",
            )
            .bind(&group)
            .bind(attribute)
            .execute(&mut *tx)
            .await?;
            continue;
        };
        let existing: Option<i32> = sqlx::query_scalar(
            "SELECT id FROM radgroupreply WHERE groupname = ? AND attribute = ? ORDER BY id LIMIT 1",
        )
        .bind(&group)
        .bind(attribute)
        .fetch_optional(&mut *tx)
        .await?;
        match existing {
            Some(existing) => {
                sqlx::query("UPDATE radgroupreply SET value = ? WHERE id = ?")
                    .bind(value)
                    .bind(existing)
                    .execute(&mut *tx)
                    .await?;
            }
            None => {
                sqlx::query(
                    "INSERT INTO radgroupreply (groupname, attribute, op, value) VALUES (?, ?, ':=', ?)",
                )
                .bind(&group)
                .bind(attribute)
                .bind(value)
                .execute(&mut *tx)
                .await?;
            }
        }
    }
    tx.commit().await
}

/// Replaces one customer's RADIUS rows; on its router only, or everywhere without one.
async fn write(pool: &MySqlPool, who: &Customer) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    for sql in [
        "DELETE FROM radcheck WHERE username = ? AND (? IS NULL OR nas_identifier = ?)",
        "DELETE FROM radusergroup WHERE username = ? AND (? IS NULL OR nas_identifier = ?)",
        "DELETE FROM radreply WHERE username = ? AND (? IS NULL OR nas_identifier = ?)",
    ] {
        sqlx::query(sql)
            .bind(&who.username)
            .bind(&who.router)
            .bind(&who.router)
            .execute(&mut *tx)
            .await?;
    }
    if who.signs_in() {
        sqlx::query(
            "INSERT INTO radcheck (username, attribute, op, value, nas_identifier)
             VALUES (?, 'Cleartext-Password', ':=', ?, ?) ON DUPLICATE KEY UPDATE value = ?",
        )
        .bind(&who.username)
        .bind(&who.password)
        .bind(&who.router)
        .bind(&who.password)
        .execute(&mut *tx)
        .await?;
        let group = if who.status == "isolated" {
            Some("isolir")
        } else {
            who.group.as_deref()
        };
        if let Some(group) = group {
            sqlx::query(
                "INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES (?, ?, 1, ?)",
            )
            .bind(&who.username)
            .bind(group)
            .bind(&who.router)
            .execute(&mut *tx)
            .await?;
        }
        if let Some(address) = &who.address {
            sqlx::query(
                "INSERT INTO radreply (username, attribute, op, value, nas_identifier)
                 VALUES (?, 'Framed-IP-Address', ':=', ?, ?) ON DUPLICATE KEY UPDATE value = ?",
            )
            .bind(&who.username)
            .bind(address)
            .bind(&who.router)
            .bind(address)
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
    .bind(&who.id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

/// The PPP secret: a disabled spare where the router asks RADIUS, the account itself where it does not.
/// Returns whether one was attempted; a router that cannot be reached is logged only.
async fn secret(state: &AppState, who: &Customer) -> bool {
    let Some(router) = who.router.as_deref().filter(|_| who.router_name.is_some()) else {
        return false;
    };
    if !state.router_access || who.connection == "HOTSPOT" {
        return false;
    }
    let profile = if who.status == "isolated" {
        "isolir"
    } else {
        who.router_profile.as_deref().unwrap_or_default()
    };
    let disabled = who.radius_mode || matches!(who.status.as_str(), "blocked" | "stop");
    let changed = match router_access::endpoint(&state.pool, router).await {
        Ok(Some(endpoint)) => {
            access::update_ppp_secret(&endpoint, &who.username, &who.password, profile, disabled)
                .await
                .map_err(|e| e.to_string())
        }
        Ok(None) => Ok(()),
        Err(error) => Err(error.to_string()),
    };
    if let Err(error) = changed {
        tracing::warn!(%error, username = %who.username, "PPP secret not updated");
    }
    true
}

pub async fn bulk_sync_radius(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["customers.edit"]).await?;
    // A body that is not JSON means every router.
    let body: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    if body.is_null() {
        return Err(FAILED);
    }
    let router = match body.get("routerId").filter(|v| crate::body::truthy(v)) {
        Some(id) => Some(id.as_str().ok_or(FAILED)?),
        None => None,
    };
    let users = customers(&state.pool, router).await.map_err(|error| {
        tracing::error!(%error, "customers not read for RADIUS sync");
        FAILED
    })?;
    if users.is_empty() {
        return Ok(Json(json!({
            "success": true,
            "message": "Tidak ada pelanggan untuk di-sync.",
            "summary": { "total": 0, "synced": 0, "secretsManaged": 0, "profilesSynced": 0, "failed": 0 },
        })));
    }

    let mut profiles_synced = 0;
    let wanted: BTreeSet<&str> = users.iter().filter_map(|u| u.profile.as_deref()).collect();
    for profile in wanted {
        match package(&state.pool, profile).await {
            Ok(()) => profiles_synced += 1,
            Err(error) => tracing::error!(%error, profile, "package not written to RADIUS"),
        }
    }

    let (mut synced, mut secrets, mut failed) = (0, 0, 0);
    let mut errors = Vec::new();
    for who in &users {
        if let Err(error) = write(&state.pool, who).await {
            tracing::error!(%error, username = %who.username, "customer not written to RADIUS");
            failed += 1;
            errors.push(
                json!({ "username": who.username, "error": "Data RADIUS tidak dapat ditulis" }),
            );
            continue;
        }
        synced += 1;
        if secret(&state, who).await {
            secrets += 1;
        }
    }

    let dropped: Vec<&Customer> = users.iter().filter(|u| u.signs_in()).collect();
    // The legacy answer counts every attempt; without router access nothing is attempted.
    let disconnected = if state.router_access {
        dropped.len()
    } else {
        0
    };
    for group in dropped.chunks(DROPS_AT_ONCE) {
        let mut drops = JoinSet::new();
        for who in group {
            let (state, username) = (Arc::clone(&state), who.username.clone());
            drops.spawn(async move { router_access::disconnect(&state, &username).await });
        }
        while drops.join_next().await.is_some() {}
    }
    let coa = (!dropped.is_empty()).then(|| {
        json!({ "total": dropped.len(), "disconnected": disconnected, "failed": dropped.len() - disconnected })
    });

    let names: HashMap<&str, &str> = users
        .iter()
        .filter_map(|u| Some((u.router.as_deref()?, u.router_name.as_deref()?)))
        .collect();
    let scope = router.map_or("semua router", |id| {
        names.get(id).copied().unwrap_or("router ini")
    });
    let lost = if failed > 0 {
        format!(", {failed} gagal")
    } else {
        String::new()
    };
    let total = users.len();
    let message = format!(
        "Sync RADIUS selesai: {profiles_synced} profile (paket bandwidth) di-sync, \
         {synced}/{total} pelanggan pada {scope} berhasil di-sync, \
         {secrets} PPP secret di-update di MikroTik{lost}. CoA: {disconnected} sesi di-kick."
    );
    let mut answer = json!({
        "success": true,
        "message": message,
        "summary": {
            "total": total,
            "synced": synced,
            "secretsManaged": secrets,
            "profilesSynced": profiles_synced,
            "failed": failed,
        },
    });
    if !errors.is_empty() {
        errors.truncate(10);
        answer["errors"] = Value::Array(errors);
    }
    answer["coa"] = coa.unwrap_or(Value::Null);
    Ok(Json(answer))
}

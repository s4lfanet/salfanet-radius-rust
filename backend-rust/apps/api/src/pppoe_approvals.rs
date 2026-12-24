//! `/api/pppoe/approvals`: customers that technicians registered and an admin has to approve or reject.
//!
//! The answer to an approval names the customer's package and router; the legacy answer also carried the router's
//! login and secret, which no client reads.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use salfanet_auth::Admin;
use salfanet_domain::{
    audit::{self, Entry},
    customers,
};
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row, mysql::MySqlRow};

use crate::{
    AppState,
    admin::{require, require_admin},
    areas::client_address,
    body::Body,
    cache::PROFILES_KEY,
    collector_pay::{text, when},
    collector_setoran::now_ms,
    error::ApiError,
    pppoe_create::{Account, Origin, Plan, activate, tell_technician},
};

const FAILED: ApiError = ApiError::Failed("Internal server error");

fn failed(error: sqlx::Error) -> ApiError {
    tracing::error!(%error, "approval failed");
    FAILED
}

fn refused(status: StatusCode, message: &str) -> ApiError {
    ApiError::Rejected(status, message.to_owned())
}

/// `{ id, name }` of a related row, or `null`.
fn named(row: &MySqlRow, id: &str, name: &str) -> Value {
    text(row, id).map_or(
        Value::Null,
        |id| json!({ "id": id, "name": text(row, name) }),
    )
}

const RELATED: &str = "SELECT u.id, u.username, u.password, u.name, u.phone, u.email, u.customer_id, u.routerId, u.ipAddress,
        u.macAddress, u.connectionType, u.expiredAt, u.approvalStatus, u.comment, u.registered_by_technician_id AS technician_id,
        p.id AS plan_id, p.name AS plan, p.price, p.groupName, p.mikrotikProfileName,
        a.id AS area_id, a.name AS area, n.id AS router_id, n.name AS router, t.id AS tech_id, t.name AS tech
   FROM pppoe_users u
   LEFT JOIN pppoe_profiles p ON p.id = u.profileId
   LEFT JOIN pppoe_areas a ON a.id = u.areaId
   LEFT JOIN nas n ON n.id = u.routerId
   LEFT JOIN technicians t ON t.id = u.registered_by_technician_id";

pub async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["customers.view"]).await?;
    let pool = &state.pool;
    let sql = format!("{RELATED} WHERE u.approvalStatus = 'pending' ORDER BY u.createdAt DESC");
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .fetch_all(pool)
        .await
        .map_err(failed)?;
    let mut users = Vec::with_capacity(rows.len());
    for row in &rows {
        let id = text(row, "id").unwrap_or_default();
        let Some(Value::Object(mut user)) = customers::row(pool, &id).await.map_err(failed)? else {
            continue;
        };
        let mut profile = named(row, "plan_id", "plan");
        if let Value::Object(map) = &mut profile {
            let price: Option<i32> = row.try_get("price").map_err(failed)?;
            map.insert("price".to_owned(), json!(price));
        }
        user.insert("profile".to_owned(), profile);
        user.insert("area".to_owned(), named(row, "area_id", "area"));
        user.insert("router".to_owned(), named(row, "router_id", "router"));
        user.insert(
            "registeredByTechnician".to_owned(),
            named(row, "tech_id", "tech"),
        );
        users.push(Value::Object(user));
    }
    Ok(Json(json!({ "users": users })))
}

pub async fn decide(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let (admin, _) = require_admin(&state, &headers, &["customers.edit"]).await?;
    let body = Body::parse(&bytes).ok_or(FAILED)?;
    let bad = |message| refused(StatusCode::BAD_REQUEST, message);
    if !body.has("userId") || !body.has("action") {
        return Err(bad("userId and action are required"));
    }
    let action = body.get("action").and_then(Value::as_str);
    let reason = match action {
        Some("approve") => None,
        Some("reject") if !body.has("reason") => {
            return Err(bad("Reason is required for rejection"));
        }
        Some("reject") => Some(
            body.get("reason")
                .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
                .unwrap_or_default(),
        ),
        _ => return Err(bad("Invalid action. Use \"approve\" or \"reject\"")),
    };
    let id = body.get("userId").and_then(Value::as_str).ok_or(FAILED)?;

    let pool = &state.pool;
    let sql = format!("{RELATED} WHERE u.id = ?");
    let Some(row) = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(failed)?
    else {
        return Err(refused(StatusCode::NOT_FOUND, "User not found not found"));
    };
    if text(&row, "approvalStatus").as_deref() != Some("pending") {
        return Err(bad("User is not pending approval"));
    }
    // The answer shows the customer as it was before the decision.
    let mut user = customers::row(pool, id)
        .await
        .map_err(failed)?
        .ok_or(FAILED)?;
    let username = text(&row, "username").unwrap_or_default();

    if let Some(reason) = reason {
        reject(pool, id, &admin, &row, &reason)
            .await
            .map_err(failed)?;
        let metadata = json!({ "userId": id, "username": username, "reason": reason });
        let what = format!("Rejected technician registration: {username} — {reason}");
        log(pool, &headers, &admin, "REJECT_PPPOE_USER", what, metadata).await;
        if let Some(technician) = text(&row, "technician_id") {
            let name = text(&row, "name").unwrap_or_default();
            tell_technician(&state, &technician, &name, &username, Some(&reason)).await;
        }
        return Ok(Json(json!({ "success": true, "user": user })));
    }

    let synced = approve(pool, id, &admin, &row).await.map_err(failed)?;
    let metadata = json!({ "userId": id, "username": username });
    let what = format!("Approved technician registration: {username}");
    log(pool, &headers, &admin, "APPROVE_PPPOE_USER", what, metadata).await;
    state.cache.delete(PROFILES_KEY).await;
    if let Value::Object(map) = &mut user {
        map.insert("syncedToRadius".to_owned(), json!(synced));
        map.insert("profile".to_owned(), named(&row, "plan_id", "plan"));
        map.insert("router".to_owned(), named(&row, "router_id", "router"));
    }
    Ok(Json(
        json!({ "success": true, "user": user, "radiusSynced": synced }),
    ))
}

async fn reject(
    pool: &MySqlPool,
    id: &str,
    admin: &Admin,
    row: &MySqlRow,
    reason: &str,
) -> Result<(), sqlx::Error> {
    let comment = format!(
        "{}\n[Rejected: {reason}]",
        text(row, "comment").unwrap_or_default()
    );
    let now = now_ms();
    sqlx::query(
        "UPDATE pppoe_users SET status = 'rejected', approvalStatus = 'rejected', approved_by = ?, approvedAt = ?,
                comment = ?, updatedAt = ? WHERE id = ?",
    )
    .bind(&admin.id)
    .bind(now)
    .bind(comment.trim())
    .bind(now)
    .bind(id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Turns the account on. `false` when it is approved but RADIUS could not be written.
async fn approve(
    pool: &MySqlPool,
    id: &str,
    admin: &Admin,
    row: &MySqlRow,
) -> Result<bool, sqlx::Error> {
    let now = now_ms();
    sqlx::query(
        "UPDATE pppoe_users SET status = 'active', approvalStatus = 'approved', approved_by = ?, approvedAt = ?,
                updatedAt = ? WHERE id = ?",
    )
    .bind(&admin.id)
    .bind(now)
    .bind(now)
    .bind(id)
    .execute(pool)
    .await?;
    let filled = |name: &str| text(row, name).filter(|v| !v.is_empty());
    let Some(password) = filled("password") else {
        return Ok(false);
    };
    let Some(group) = text(row, "groupName") else {
        tracing::error!(id, "approved customer has no package; not put in RADIUS");
        return Ok(false);
    };
    let plan = Plan::new(
        text(row, "plan").unwrap_or_default(),
        group,
        text(row, "mikrotikProfileName"),
    );
    let account = Account {
        id: id.to_owned(),
        username: text(row, "username").unwrap_or_default(),
        password,
        name: text(row, "name").unwrap_or_default(),
        phone: text(row, "phone").unwrap_or_default(),
        email: filled("email"),
        customer_id: filled("customer_id"),
        router: filled("routerId"),
        address: filled("ipAddress"),
        mac: filled("macAddress"),
        connection: filled("connectionType").unwrap_or_else(|| "PPPOE".to_owned()),
        expires: when(row, "expiredAt"),
        area: None,
    };
    match activate(pool, &account, &plan, &Origin::Approved, None).await {
        Ok(()) => Ok(true),
        Err(error) => {
            tracing::error!(%error, "approved customer not put in RADIUS");
            Ok(false)
        }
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
            username: admin
                .name
                .as_deref()
                .filter(|n| !n.is_empty())
                .unwrap_or("Admin"),
            role: None,
            action,
            description,
            module: "pppoe",
            ip_address: Some(&client_address(headers)),
            metadata: Some(metadata),
        },
    )
    .await;
}

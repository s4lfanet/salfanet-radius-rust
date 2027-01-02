//! `PUT /api/pppoe/users/status`: an admin sets a customer to active, isolated, blocked or stopped. The RADIUS rows
//! follow in one transaction, then the router, the running session, the activity log and the notifications.
//!
//! Router and session changes need `RUST_ROUTER_ACCESS_ENABLED=true`. Not in Rust yet: the isolation e-mail and the
//! browser push. A notification of type reactivated or status change reaches the admin bell and admin app only.
//!
//! `PUT /api/pppoe/users/bulk-status` does the same for many customers, without the log entry and the notifications.
//! As in the legacy route, it also disables the hotspot user of an isolated customer.

use std::{collections::BTreeSet, sync::Arc};

use axum::{Json, body::Bytes, extract::State, http::HeaderMap, http::StatusCode};
use salfanet_domain::{
    audit::{self, Entry},
    customers,
};
use salfanet_integrations::mikrotik::access;
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row};
use tokio::task::JoinSet;

use crate::{
    AppState, admin::require_admin, areas::client_address, auto_isolir, body::Body,
    collector_setoran::now_ms, error::ApiError, push, router_access,
};

const FAILED: ApiError = ApiError::Failed("Failed to change status");

fn failed(error: impl std::fmt::Display) -> ApiError {
    tracing::error!(%error, "status change failed");
    FAILED
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Active,
    Isolated,
    Blocked,
    Stop,
}

impl Status {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "active" => Some(Self::Active),
            "isolated" => Some(Self::Isolated),
            "blocked" => Some(Self::Blocked),
            "stop" => Some(Self::Stop),
            _ => None,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Isolated => "isolated",
            Self::Blocked => "blocked",
            Self::Stop => "stop",
        }
    }
}

struct Customer {
    id: String,
    username: String,
    name: String,
    password: String,
    status: String,
    address: Option<String>,
    connection: String,
    group: Option<String>,
    router: Option<String>,
    local: bool,
}

pub async fn change(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let (admin, _) = require_admin(&state, &headers, &["customers.edit"]).await?;
    let body = Body::parse(&bytes).ok_or(FAILED)?;
    if !body.has("userId") || !body.has("status") {
        return Err(ApiError::Rejected(
            StatusCode::BAD_REQUEST,
            "Missing userId or status".to_owned(),
        ));
    }
    let Some(status) = body
        .get("status")
        .and_then(Value::as_str)
        .and_then(Status::parse)
    else {
        return Err(ApiError::Rejected(
            StatusCode::BAD_REQUEST,
            "Invalid status. Must be: active, isolated, blocked, or stop".to_owned(),
        ));
    };
    let id = body.get("userId").and_then(Value::as_str).ok_or(FAILED)?;
    let Some(customer) = load(&state.pool, id).await.map_err(failed)? else {
        return Err(ApiError::Rejected(
            StatusCode::NOT_FOUND,
            "User not found".to_owned(),
        ));
    };

    write(&state.pool, &customer, status, None)
        .await
        .map_err(failed)?;
    let updated = customers::row(&state.pool, &customer.id)
        .await
        .map_err(failed)?
        .ok_or(FAILED)?;
    let comment = format!(
        "Salfanet-{}",
        customer.id.chars().take(8).collect::<String>()
    );
    on_router(&state, &customer, status, Some(&comment), false).await;
    let coa = router_access::disconnect(&state, &customer.username).await;

    let email: Option<String> = sqlx::query_scalar("SELECT email FROM admin_users WHERE id = ?")
        .bind(&admin.id)
        .fetch_optional(&state.pool)
        .await
        .map_err(failed)?
        .flatten();
    audit::record(
        &state.pool,
        Entry {
            username: email
                .as_deref()
                .filter(|e| !e.is_empty())
                .unwrap_or("system"),
            role: Some(&admin.role),
            action: "status_change",
            description: format!(
                "Changed user {} status from {} to {}",
                customer.username,
                customer.status,
                status.name()
            ),
            module: "pppoe",
            ip_address: Some(&client_address(&headers)),
            metadata: Some(json!({
                "userId": customer.id,
                "username": customer.username,
                "name": customer.name,
                "oldStatus": customer.status,
                "newStatus": status.name(),
            })),
        },
    )
    .await;
    if customer.status != status.name() {
        notify(&state, &customer, status).await;
    }
    Ok(Json(
        json!({ "success": true, "user": updated, "coa": coa }),
    ))
}

const BULK_FAILED: ApiError = ApiError::Failed("Failed to update status");
/// Sessions dropped at the same time.
const DROPS_AT_ONCE: usize = 10;

fn bulk_failed(error: impl std::fmt::Display) -> ApiError {
    tracing::error!(%error, "bulk status change failed");
    BULK_FAILED
}

fn refused(message: &str) -> ApiError {
    ApiError::Rejected(StatusCode::BAD_REQUEST, message.to_owned())
}

pub async fn bulk(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    require_admin(&state, &headers, &["customers.edit"]).await?;
    let body = Body::parse(&bytes).ok_or(BULK_FAILED)?;
    let ids = body
        .get("userIds")
        .and_then(Value::as_array)
        .filter(|ids| !ids.is_empty())
        .ok_or_else(|| refused("Missing or invalid userIds"))?;
    let status = body
        .get("status")
        .and_then(Value::as_str)
        .and_then(Status::parse)
        .ok_or_else(|| refused("Invalid status. Must be: active, isolated, blocked, or stop"))?;
    let ids: BTreeSet<&str> = ids
        .iter()
        .map(|id| id.as_str().ok_or(BULK_FAILED))
        .collect::<Result<_, _>>()?;

    let mut customers = Vec::new();
    for id in ids {
        customers.extend(load(&state.pool, id).await.map_err(bulk_failed)?);
    }
    if customers.is_empty() {
        return Err(ApiError::Rejected(
            StatusCode::NOT_FOUND,
            "No users found".to_owned(),
        ));
    }
    for customer in &customers {
        write(&state.pool, customer, status, None)
            .await
            .map_err(bulk_failed)?;
        let comment = format!(
            "Salfanet-{}",
            customer.id.chars().take(8).collect::<String>()
        );
        on_router(&state, customer, status, Some(&comment), true).await;
    }

    let total = customers.len();
    // The legacy answer counts every attempt; without router access nothing is attempted.
    let disconnected = if state.router_access { total } else { 0 };
    for group in customers.chunks(DROPS_AT_ONCE) {
        let mut drops = JoinSet::new();
        for customer in group {
            let (state, username) = (Arc::clone(&state), customer.username.clone());
            drops.spawn(async move { router_access::disconnect(&state, &username).await });
        }
        while drops.join_next().await.is_some() {}
    }
    Ok(Json(json!({
        "success": true,
        "updated": total,
        "status": status.name(),
        "coa": { "total": total, "disconnected": disconnected, "failed": total - disconnected },
    })))
}

/// Isolates a customer whose promise to pay was cancelled, and tells them unless they were isolated already.
pub(crate) async fn isolate(state: &AppState, id: &str) -> Result<(), sqlx::Error> {
    let Some(customer) = load(&state.pool, id).await? else {
        return Ok(());
    };
    write(&state.pool, &customer, Status::Isolated, None).await?;
    on_router(state, &customer, Status::Isolated, None, false).await;
    router_access::disconnect(state, &customer.username).await;
    if customer.status != "isolated"
        && let Err(error) = auto_isolir::notify(state, &customer.id).await
    {
        tracing::warn!(%error, username = %customer.username, "isolation notice not sent");
    }
    Ok(())
}

async fn load(pool: &MySqlPool, id: &str) -> Result<Option<Customer>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT u.id, u.username, u.name, u.password, u.status, u.ipAddress, u.connectionType,
                p.groupName, r.id AS routerId, r.authMode
           FROM pppoe_users u
           LEFT JOIN pppoe_profiles p ON p.id = u.profileId
           LEFT JOIN nas r ON r.id = u.routerId
          WHERE u.id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let filled = |column: &str| -> Result<Option<String>, sqlx::Error> {
        Ok(row
            .try_get::<Option<String>, _>(column)?
            .filter(|v| !v.is_empty()))
    };
    Ok(Some(Customer {
        id: row.try_get("id")?,
        username: row.try_get("username")?,
        name: row.try_get("name")?,
        password: row.try_get("password")?,
        status: row.try_get("status")?,
        address: filled("ipAddress")?,
        connection: row.try_get("connectionType")?,
        group: row.try_get("groupName")?,
        router: filled("routerId")?,
        local: filled("authMode")?.is_none_or(|mode| mode == "local"),
    }))
}

/// What came of [`restore`].
pub(crate) struct Restored {
    pub username: String,
    pub restored: bool,
    pub message: String,
}

/// Makes a customer active again, RADIUS rows, router account and session included, but only while their status is
/// still `from`, so a change made meanwhile is kept. `None` when there is no such customer.
pub(crate) async fn restore(
    state: &AppState,
    id: &str,
    from: &'static str,
) -> Result<Option<Restored>, sqlx::Error> {
    let Some(customer) = load(&state.pool, id).await? else {
        return Ok(None);
    };
    if !write(&state.pool, &customer, Status::Active, Some(from)).await? {
        return Ok(Some(Restored {
            message: format!("status is '{}', not in [{from}]", customer.status),
            username: customer.username,
            restored: false,
        }));
    }
    let comment = format!(
        "Salfanet-{}",
        customer.id.chars().take(8).collect::<String>()
    );
    on_router(state, &customer, Status::Active, Some(&comment), false).await;
    router_access::disconnect(state, &customer.username).await;
    Ok(Some(Restored {
        message: format!("{} \u{2192} active", customer.status),
        username: customer.username,
        restored: true,
    }))
}

/// The status and the RADIUS rows, all or nothing. With `only_from`, nothing happens and the answer is `false` when
/// the customer no longer has that status.
async fn write(
    pool: &MySqlPool,
    who: &Customer,
    status: Status,
    only_from: Option<&str>,
) -> Result<bool, sqlx::Error> {
    let nas = who.router.as_deref();
    let name = who.username.as_str();
    let mut tx = pool.begin().await?;
    let changed = sqlx::query(
        "UPDATE pppoe_users SET status = ?, updatedAt = ? WHERE id = ? AND (? IS NULL OR status = ?)",
    )
    .bind(status.name())
    .bind(now_ms())
    .bind(&who.id)
    .bind(only_from)
    .bind(only_from)
    .execute(&mut *tx)
    .await?;
    if only_from.is_some() && changed.rows_affected() == 0 {
        return Ok(false);
    }

    // Rows of this router, or of every router for a customer without one.
    let clear = |statement: &'static str| sqlx::query(statement).bind(name).bind(nas).bind(nas);
    match status {
        Status::Active | Status::Isolated => {
            clear("DELETE FROM radcheck WHERE username = ? AND attribute = 'Auth-Type' AND (? IS NULL OR nas_identifier = ?)")
                .execute(&mut *tx)
                .await?;
            clear("DELETE FROM radcheck WHERE username = ? AND attribute = 'NAS-IP-Address' AND (? IS NULL OR nas_identifier = ?)")
                .execute(&mut *tx)
                .await?;
            clear("DELETE FROM radreply WHERE username = ? AND attribute = 'Reply-Message' AND (? IS NULL OR nas_identifier = ?)")
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "INSERT INTO radcheck (username, attribute, op, value, nas_identifier)
                 VALUES (?, 'Cleartext-Password', ':=', ?, ?) ON DUPLICATE KEY UPDATE value = ?",
            )
            .bind(name)
            .bind(&who.password)
            .bind(nas)
            .bind(&who.password)
            .execute(&mut *tx)
            .await?;
            clear(
                "DELETE FROM radusergroup WHERE username = ? AND (? IS NULL OR nas_identifier = ?)",
            )
            .execute(&mut *tx)
            .await?;
            // An isolated customer still signs in, into the isolir group and without their fixed address.
            let group = if status == Status::Isolated {
                Some("isolir")
            } else {
                who.group.as_deref()
            };
            if let Some(group) = group {
                sqlx::query(
                    "INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES (?, ?, 1, ?)",
                )
                .bind(name)
                .bind(group)
                .bind(nas)
                .execute(&mut *tx)
                .await?;
            }
            if status == Status::Isolated {
                clear("DELETE FROM radreply WHERE username = ? AND attribute = 'Framed-IP-Address' AND (? IS NULL OR nas_identifier = ?)")
                    .execute(&mut *tx)
                    .await?;
            } else if let Some(address) = who.address.as_deref() {
                sqlx::query(
                    "INSERT INTO radreply (username, attribute, op, value, nas_identifier)
                     VALUES (?, 'Framed-IP-Address', ':=', ?, ?) ON DUPLICATE KEY UPDATE value = ?",
                )
                .bind(name)
                .bind(address)
                .bind(nas)
                .bind(address)
                .execute(&mut *tx)
                .await?;
            }
        }
        Status::Blocked | Status::Stop => {
            for statement in [
                "DELETE FROM radcheck WHERE username = ? AND (? IS NULL OR nas_identifier = ?)",
                "DELETE FROM radusergroup WHERE username = ? AND (? IS NULL OR nas_identifier = ?)",
                "DELETE FROM radreply WHERE username = ? AND (? IS NULL OR nas_identifier = ?)",
            ] {
                clear(statement).execute(&mut *tx).await?;
            }
        }
    }
    tx.commit().await?;
    Ok(true)
}

/// A router in local mode: the PPP secret or hotspot user follows the status, and sessions are dropped whenever the
/// profile they signed in with no longer applies.
async fn on_router(
    state: &AppState,
    who: &Customer,
    status: Status,
    comment: Option<&str>,
    isolated_hotspot_off: bool,
) {
    let Some(router) = who
        .router
        .as_deref()
        .filter(|_| state.router_access && who.local)
    else {
        return;
    };
    let endpoint = match router_access::endpoint(&state.pool, router).await {
        Ok(Some(endpoint)) => endpoint,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(%error, "router of the customer not read");
            return;
        }
    };
    let username = who.username.as_str();
    let disabled = matches!(status, Status::Blocked | Status::Stop);
    let hotspot = who.connection == "HOTSPOT";
    let changed = if hotspot {
        let off = disabled || (isolated_hotspot_off && status == Status::Isolated);
        access::set_hotspot_user(&endpoint, username, &who.password, off, comment).await
    } else if disabled {
        access::disable_ppp_secret(&endpoint, username, &who.password, comment).await
    } else {
        let profile = if status == Status::Isolated {
            "isolir"
        } else {
            who.group.as_deref().unwrap_or_default()
        };
        access::enable_ppp_secret(&endpoint, username, &who.password, profile, comment).await
    };
    if let Err(error) = changed {
        tracing::warn!(%error, username, "router account not changed");
    }
    let was_suspended = matches!(who.status.as_str(), "isolated" | "blocked" | "stop");
    if status != Status::Active || was_suspended {
        let kicked = if hotspot {
            access::kick_hotspot(&endpoint, username).await
        } else {
            access::kick_ppp(&endpoint, username).await
        };
        if let Err(error) = kicked {
            tracing::warn!(%error, username, "router session not dropped");
        }
    }
}

async fn notify(state: &AppState, who: &Customer, status: Status) {
    let person = if who.name.is_empty() {
        who.username.clone()
    } else {
        format!("{} ({})", who.username, who.name)
    };
    let search = format!("/admin/pppoe/users?search={}", who.username);
    if status == Status::Isolated {
        push::notify_admins(
            state,
            "user_isolated",
            "User Diisolir",
            &format!("User {person} telah diisolir - manual isolation"),
            "/admin/isolated-users",
        )
        .await;
        if let Err(error) = auto_isolir::notify(state, &who.id).await {
            tracing::warn!(%error, username = %who.username, "isolation notice not sent");
        }
    } else if status == Status::Active && matches!(who.status.as_str(), "isolated" | "blocked") {
        push::notify_admins(
            state,
            "user_reactivated",
            "User Direaktivasi",
            &format!("User {person} telah direaktivasi"),
            &search,
        )
        .await;
    } else {
        push::notify_admins(
            state,
            "user_status_change",
            "Status User Berubah",
            &format!(
                "Status user {person} berubah dari {} ke {}",
                who.status,
                status.name()
            ),
            &search,
        )
        .await;
    }
}

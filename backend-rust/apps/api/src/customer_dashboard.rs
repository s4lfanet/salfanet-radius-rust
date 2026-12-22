//! `GET /api/customer/dashboard`: the first screen of the customer app: account, live session, traffic, open bills.
//!
//! The router's own list decides whether the customer is online. An accounting row can stay open for hours after a
//! customer drops, so it only counts when a router could not be asked.

use std::{sync::Arc, time::Duration};

use axum::{extract::State, http::HeaderMap};
use chrono::{TimeDelta, Utc};
use salfanet_domain::period::CompanyClock;
use serde_json::json;
use sqlx::{MySqlPool, Row};

use crate::{
    AppState,
    collector::iso,
    collector_pay::{text, when},
    customer_reads::{Reply, Says, filled, int, month_start, ok},
};

/// All routers together; what has not answered by then counts as unknown. Below the request limit of 30 seconds.
const BUDGET: Duration = Duration::from_secs(22);

/// The routers to ask: the customer's own, else the one that wrote the accounting row, else every active one.
async fn routers(
    pool: &MySqlPool,
    assigned: Option<String>,
    nas_address: Option<String>,
) -> Result<Vec<String>, sqlx::Error> {
    if let Some(id) = assigned.filter(|r| !r.is_empty()) {
        return Ok(vec![id]);
    }
    if let Some(nas) = nas_address
        .map(|a| a.trim().to_owned())
        .filter(|a| !a.is_empty())
    {
        let found: Option<String> = sqlx::query_scalar(
            "SELECT id FROM nas WHERE isActive = 1 AND (ipAddress = ? OR nasname = ?) LIMIT 1",
        )
        .bind(&nas)
        .bind(&nas)
        .fetch_optional(pool)
        .await?;
        if let Some(id) = found {
            return Ok(vec![id]);
        }
    }
    sqlx::query_scalar("SELECT id FROM nas WHERE isActive = 1")
        .fetch_all(pool)
        .await
}

pub async fn dashboard(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Reply {
    let says = Says::Message;
    let id = says.signed_in(&state, &headers).await?;
    let user = sqlx::query(
        "SELECT u.id, u.username, u.customer_id, u.name, u.phone, u.email, u.status, u.expiredAt, u.balance,
                u.autoRenewal, u.routerId, p.name AS profile_name, p.price
           FROM pppoe_users u LEFT JOIN pppoe_profiles p ON p.id = u.profileId WHERE u.id = ?",
    )
    .bind(&id)
    .fetch_optional(&state.pool)
    .await
    .map_err(says.sql())?;
    let Some(user) = user else {
        return Err(says.refuse(axum::http::StatusCode::NOT_FOUND, "User not found"));
    };
    let username = text(&user, "username").unwrap_or_default();

    let accounting = sqlx::query(
        "SELECT framedipaddress, nasipaddress, acctstarttime FROM radacct
          WHERE username = ? AND acctstoptime IS NULL ORDER BY acctstarttime DESC LIMIT 1",
    )
    .bind(&username)
    .fetch_optional(&state.pool)
    .await
    .map_err(says.sql())?;
    let of_accounting = |name: &str| accounting.as_ref().and_then(|row| text(row, name));
    let radius_ip = of_accounting("framedipaddress")
        .map(|ip| ip.trim().to_owned())
        .filter(|ip| !ip.is_empty());

    let ask = routers(
        &state.pool,
        text(&user, "routerId"),
        of_accounting("nasipaddress"),
    )
    .await
    .map_err(says.sql())?;
    let deadline = tokio::time::Instant::now() + BUDGET;
    let mut all_answered = !ask.is_empty();
    let mut live = None;
    for router in &ask {
        let answer = tokio::time::timeout_at(deadline, state.live.of(&state.pool, router)).await;
        let Ok(Some(sessions)) = answer else {
            all_answered = false;
            continue;
        };
        live = sessions.iter().find(|s| s.username == username).cloned();
        if live.is_some() {
            break;
        }
    }
    let router_says_offline = live.is_none() && all_answered;
    let online = text(&user, "status").as_deref() != Some("stop")
        && (live.is_some() || (!router_says_offline && accounting.is_some()));

    // An accounting row without an address is incomplete, so its start is not believed either when the router knows.
    let uptime = live.as_ref().map_or(0, |s| s.uptime_seconds);
    let started = if !online {
        None
    } else if uptime > 0 && radius_ip.is_none() {
        TimeDelta::try_seconds(uptime).and_then(|up| Utc::now().naive_utc().checked_sub_signed(up))
    } else {
        accounting
            .as_ref()
            .and_then(|row| when(row, "acctstarttime"))
    };
    let router_ip = live
        .and_then(|s| s.address)
        .map(|ip| ip.trim().to_owned())
        .filter(|ip| !ip.is_empty());
    let address = if online {
        radius_ip.or(router_ip)
    } else {
        None
    };

    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(says.sql())?;
    let since = month_start(&clock, Utc::now()).ok_or_else(|| says.failed())?;
    let traffic = sqlx::query(
        "SELECT CAST(SUM(acctinputoctets) AS SIGNED) AS sent, CAST(SUM(acctoutputoctets) AS SIGNED) AS received
           FROM radacct WHERE username = ? AND acctstarttime >= ?",
    )
    .bind(&username)
    .bind(since)
    .fetch_one(&state.pool)
    .await
    .map_err(says.sql())?;
    let bills = sqlx::query(
        "SELECT COUNT(*) AS bills, CAST(SUM(amount) AS SIGNED) AS unpaid, MIN(dueDate) AS due
           FROM invoices WHERE userId = ? AND status IN ('PENDING', 'OVERDUE')",
    )
    .bind(&id)
    .fetch_one(&state.pool)
    .await
    .map_err(says.sql())?;
    let big = |row: &sqlx::mysql::MySqlRow, name: &str| {
        row.try_get::<Option<i64>, _>(name)
            .ok()
            .flatten()
            .unwrap_or(0)
    };
    let (upload, download) = (big(&traffic, "sent"), big(&traffic, "received"));

    ok(json!({
        "success": true,
        "data": {
            "user": {
                "id": id,
                "customerId": text(&user, "customer_id").unwrap_or_default(),
                "username": username,
                "name": filled(&user, "name").unwrap_or_else(|| username.clone()),
                "email": text(&user, "email").unwrap_or_default(),
                "phone": text(&user, "phone").unwrap_or_default(),
                "status": text(&user, "status"),
                "profileName": filled(&user, "profile_name").unwrap_or_else(|| "Unknown".to_owned()),
                "expiredAt": iso(when(&user, "expiredAt")),
                "balance": int(&user, "balance"),
                "autoRenewal": user.try_get::<bool, _>("autoRenewal").unwrap_or(false),
                "packagePrice": int(&user, "price"),
            },
            "session": { "isOnline": online, "ipAddress": address, "startTime": iso(started) },
            "usage": { "upload": upload, "download": download, "total": upload + download },
            "invoice": {
                "unpaidCount": big(&bills, "bills"),
                "totalUnpaid": big(&bills, "unpaid"),
                "nextDueDate": iso(when(&bills, "due")),
            },
        },
    }))
}

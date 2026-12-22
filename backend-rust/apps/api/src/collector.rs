//! Collector routes that only read: the admin's list of collectors and a
//! collector's own collection history (`/api/collector/list`,
//! `/api/collector/my-collections`).

use std::{collections::HashMap, sync::Arc};

use axum::{
    Json,
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, header},
};
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, Timelike, Utc};
use salfanet_auth::PortalToken;
use salfanet_domain::period::CompanyClock;
use serde_json::{Value, json};
use sqlx::{QueryBuilder, Row};

use crate::{
    AppState,
    admin::{admin_session, failed, require},
    body::truthy,
    error::ApiError,
    portal::router_ids,
};

pub(crate) const INTERNAL: &str = "Internal server error";

pub(crate) fn iso(value: Option<NaiveDateTime>) -> Value {
    value.map_or(Value::Null, |v| {
        json!(v.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
    })
}

/// `GET /api/collector/list` (users.view): every collector with the area and
/// router names their scope points at; router ids that no longer exist drop out.
pub async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["users.view"]).await?;
    let rows = sqlx::query(
        "SELECT id, username, name, email, phone, isActive, area_id,
                CAST(collector_router_ids AS CHAR) AS routers, lastLogin, createdAt
           FROM admin_users WHERE role = 'COLLECTOR' ORDER BY name ASC",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(failed(INTERNAL))?;

    let text = |row: &sqlx::mysql::MySqlRow, name: &str| {
        row.try_get::<Option<String>, _>(name).ok().flatten()
    };
    let mut area_ids: Vec<String> = rows.iter().filter_map(|r| text(r, "area_id")).collect();
    area_ids.sort();
    area_ids.dedup();
    let area_ids: Vec<String> = area_ids.into_iter().filter(|a| !a.is_empty()).collect();

    let mut areas: HashMap<String, String> = HashMap::new();
    if !area_ids.is_empty() {
        let mut query = QueryBuilder::new("SELECT id, name FROM pppoe_areas WHERE id IN (");
        let mut list = query.separated(", ");
        for id in &area_ids {
            list.push_bind(id);
        }
        query.push(")");
        let found: Vec<(String, String)> = query
            .build_query_as()
            .fetch_all(&state.pool)
            .await
            .map_err(failed(INTERNAL))?;
        areas.extend(found);
    }
    let routers: HashMap<String, String> =
        sqlx::query_as::<_, (String, String)>("SELECT id, name FROM nas")
            .fetch_all(&state.pool)
            .await
            .map_err(failed(INTERNAL))?
            .into_iter()
            .collect();

    let collectors: Vec<Value> = rows
        .iter()
        .map(|row| {
            let ids: Vec<String> = router_ids(text(row, "routers"))
                .into_iter()
                .filter(|id| routers.contains_key(id))
                .collect();
            let area_id = text(row, "area_id");
            json!({
                "id": text(row, "id"),
                "username": text(row, "username"),
                "name": text(row, "name"),
                "email": text(row, "email"),
                "phone": text(row, "phone"),
                "isActive": row.try_get::<bool, _>("isActive").unwrap_or(false),
                "areaId": area_id,
                "collectorRouterIds": ids,
                "lastLogin": iso(row.try_get("lastLogin").ok().flatten()),
                "createdAt": iso(row.try_get("createdAt").ok()),
                "areaName": area_id.as_ref().and_then(|a| areas.get(a)),
                "routerNames": ids.iter().filter_map(|id| routers.get(id)).collect::<Vec<_>>(),
            })
        })
        .collect();
    Ok(Json(json!({ "collectors": collectors })))
}

/// JavaScript's `parseInt(text)`: leading spaces, a sign, then `0x` and hex
/// digits or decimal digits up to the first other character. `None` is NaN.
fn js_parse_int(text: &str) -> Option<i64> {
    let text = text.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    let (negative, rest) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let (radix, digits) = match rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
        Some(hex) if hex.starts_with(|c: char| c.is_ascii_hexdigit()) => (16, hex),
        _ => (10, rest),
    };
    let digits: String = digits.chars().take_while(|c| c.is_digit(radix)).collect();
    if digits.is_empty() {
        return None;
    }
    let value = i64::from_str_radix(&digits, radix).unwrap_or(i64::MAX);
    Some(if negative { -value } else { value })
}

/// `new Date(now)` followed by `setMonth(getMonth() - months)`: a day that the
/// target month lacks rolls into the next month. It works on the wall-clock
/// fields of the zone it is given; [`cutoff_for`] passes company time, which is
/// the legacy server's zone in the shipped deployment.
fn months_before(now: NaiveDateTime, months: i64) -> Option<NaiveDateTime> {
    let total = i64::from(now.year()) * 12 + i64::from(now.month0()) - months;
    let year = i32::try_from(total.div_euclid(12)).ok()?;
    let month = u32::try_from(total.rem_euclid(12)).ok()? + 1;
    let first = NaiveDate::from_ymd_opt(year, month, 1)?;
    let date = first.checked_add_signed(Duration::days(i64::from(now.day()) - 1))?;
    date.and_hms_milli_opt(
        now.hour(),
        now.minute(),
        now.second(),
        now.nanosecond() / 1_000_000,
    )
}

/// The customers (with plan and area) behind a set of invoice rows, by id.
async fn customers(
    pool: &sqlx::MySqlPool,
    invoices: &[sqlx::mysql::MySqlRow],
) -> Result<HashMap<String, sqlx::mysql::MySqlRow>, ApiError> {
    let mut ids: Vec<String> = invoices
        .iter()
        .filter_map(|r| r.try_get::<Option<String>, _>("userId").ok().flatten())
        .collect();
    ids.sort();
    ids.dedup();
    let mut users = HashMap::new();
    if ids.is_empty() {
        return Ok(users);
    }
    let mut query = QueryBuilder::new(
        "SELECT u.id, u.customer_id, u.phone, u.address, p.name AS profile_name, a.name AS area_name
           FROM pppoe_users u
           LEFT JOIN pppoe_profiles p ON p.id = u.profileId
           LEFT JOIN pppoe_areas a ON a.id = u.areaId
          WHERE u.id IN (",
    );
    let mut list = query.separated(", ");
    for id in &ids {
        list.push_bind(id);
    }
    query.push(")");
    for row in query
        .build()
        .fetch_all(pool)
        .await
        .map_err(failed(INTERNAL))?
    {
        if let Ok(Some(id)) = row.try_get::<Option<String>, _>("id") {
            users.insert(id, row);
        }
    }
    Ok(users)
}

/// Totals by month, the shape every collection report shares. `discount`
/// counts as neither cash nor transfer.
#[derive(Default)]
struct Month {
    count: u64,
    total: i64,
    cash: i64,
    transfer: i64,
}

impl Month {
    fn add(&mut self, amount: i64, method: Option<&str>) {
        self.count += 1;
        self.total += amount;
        match method {
            None | Some("") | Some("cash") => self.cash += amount,
            Some("discount") => {}
            Some(_) => self.transfer += amount,
        }
    }
}

fn months_json(monthly: HashMap<String, Month>) -> Vec<Value> {
    let mut monthly: Vec<(String, Month)> = monthly.into_iter().collect();
    monthly.sort_by(|a, b| b.0.cmp(&a.0));
    monthly
        .into_iter()
        .map(|(month, m)| {
            json!({
                "month": month, "total_count": m.count, "total_amount": m.total,
                "cash_amount": m.cash, "transfer_amount": m.transfer,
            })
        })
        .collect()
}

fn month_of(paid_at: Option<NaiveDateTime>) -> String {
    paid_at.map_or("unknown".to_owned(), |p| p.format("%Y-%m").to_string())
}

/// `GET /api/collector/my-collections?months=6`: what this collector marked
/// paid, in total, by month and the twenty latest.
pub async fn my_collections(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<Vec<(String, String)>>,
) -> Result<Json<Value>, ApiError> {
    let cookie = cookie_of(&headers);
    // The legacy check answers 401 for every failure, a broken database included.
    let Ok(collector) = state.auth.collector(cookie).await else {
        return Err(ApiError::Rejected(
            axum::http::StatusCode::UNAUTHORIZED,
            "Unauthorized".to_owned(),
        ));
    };

    // NaN months make an invalid date, which Prisma refuses: a 500.
    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(failed(INTERNAL))?;
    let Some(cutoff) = cutoff_for(&clock, months_asked(&query)) else {
        return Err(ApiError::Failed(INTERNAL));
    };

    let invoices = sqlx::query(
        "SELECT id, amount, paymentMethod, paidAt, invoiceNumber, customerName, customerUsername, userId
           FROM invoices WHERE paid_by_id = ? AND status = 'PAID' AND paidAt >= ?
          ORDER BY paidAt DESC",
    )
    .bind(&collector.id)
    .bind(cutoff)
    .fetch_all(&state.pool)
    .await
    .map_err(failed(INTERNAL))?;

    let text = |row: &sqlx::mysql::MySqlRow, name: &str| {
        row.try_get::<Option<String>, _>(name).ok().flatten()
    };
    let users = customers(&state.pool, &invoices).await?;

    let mut monthly: HashMap<String, Month> = HashMap::new();
    let mut total = 0i64;
    let mut recent = Vec::new();
    for (index, row) in invoices.iter().enumerate() {
        let amount = i64::from(row.try_get::<i32, _>("amount").unwrap_or(0));
        let method = text(row, "paymentMethod");
        let paid_at: Option<NaiveDateTime> = row.try_get("paidAt").ok().flatten();
        monthly
            .entry(month_of(paid_at))
            .or_default()
            .add(amount, method.as_deref());
        total += amount;
        if index < 20 {
            let user = text(row, "userId").and_then(|id| users.get(&id));
            let from_user = |name: &str| user.and_then(|u| text(u, name)).unwrap_or_default();
            recent.push(json!({
                "id": text(row, "id"),
                "invoiceNumber": text(row, "invoiceNumber"),
                "amount": amount,
                "paymentMethod": method,
                "paidAt": iso(paid_at),
                "customerName": text(row, "customerName"),
                "customerUsername": text(row, "customerUsername"),
                "customerId": from_user("customer_id"),
                "phone": from_user("phone"),
                "profileName": from_user("profile_name"),
                "areaName": from_user("area_name"),
                "address": from_user("address"),
            }));
        }
    }
    Ok(Json(json!({
        "total_count": invoices.len(),
        "total_amount": total,
        "monthly": months_json(monthly),
        "recent": recent,
    })))
}

/// `?months=` as the legacy routes read it: the first value, `parseInt`,
/// capped at 24, six when absent or empty. `None` is NaN.
fn months_asked(query: &[(String, String)]) -> Option<i64> {
    let asked = query
        .iter()
        .find(|(key, _)| key == "months")
        .map(|(_, value)| value.as_str())
        .filter(|m| !m.is_empty())
        .unwrap_or("6");
    js_parse_int(asked).map(|m| m.min(24))
}

/// `now` is UTC; the month arithmetic is done on the wall clock `offset` ahead of it.
fn cutoff_at(now: NaiveDateTime, offset: chrono::TimeDelta, months: i64) -> Option<NaiveDateTime> {
    months_before(now.checked_add_signed(offset)?, months)?.checked_sub_signed(offset)
}

fn cutoff_for(clock: &CompanyClock, months: Option<i64>) -> Option<NaiveDateTime> {
    months.and_then(|m| cutoff_at(Utc::now().naive_utc(), clock.offset(), m))
}

pub(crate) fn cookie_of(headers: &HeaderMap) -> &str {
    headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

/// `GET /api/collector/history?months=6`: a collector sees their own months;
/// a super admin or finance user sees every active collector.
pub async fn history(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<Vec<(String, String)>>,
) -> Result<Json<Value>, ApiError> {
    let months = months_asked(&query);
    let cookie = cookie_of(&headers);
    if let Ok(collector) = state.auth.collector(cookie).await {
        let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
            .await
            .map_err(failed(INTERNAL))?;
        let Some(cutoff) = cutoff_for(&clock, months) else {
            return Err(ApiError::Failed(INTERNAL));
        };
        let rows = sqlx::query(
            "SELECT amount, paymentMethod, paidAt FROM invoices
              WHERE status = 'PAID' AND paid_by_id = ? AND paidAt >= ? AND paymentMethod <> 'discount'",
        )
        .bind(&collector.id)
        .bind(cutoff)
        .fetch_all(&state.pool)
        .await
        .map_err(failed(INTERNAL))?;
        let mut monthly: HashMap<String, Month> = HashMap::new();
        let mut total = 0i64;
        for row in &rows {
            let amount = i64::from(row.try_get::<i32, _>("amount").unwrap_or(0));
            let method = row
                .try_get::<Option<String>, _>("paymentMethod")
                .ok()
                .flatten();
            let paid_at: Option<NaiveDateTime> = row.try_get("paidAt").ok().flatten();
            monthly
                .entry(month_of(paid_at))
                .or_default()
                .add(amount, method.as_deref());
            total += amount;
        }
        let mut body = json!({
            "collector_id": collector.id,
            "collector_name": collector.name,
            "total_count": rows.len(),
            "total_amount": total,
            "monthly": months_json(monthly),
        });
        // `payload.username` is read from the token and left out when it has none.
        if let PortalToken::Valid(claims) = state.auth.portal_token(cookie, "collector-token")
            && let Some(username) = claims.get("username")
        {
            body["collector_username"] = username.clone();
        }
        return Ok(Json(body));
    }

    let admin = admin_session(&state, &headers).await?;
    if admin.role != "SUPER_ADMIN" && admin.role != "FINANCE" {
        return Err(ApiError::Rejected(
            axum::http::StatusCode::FORBIDDEN,
            "Forbidden".to_owned(),
        ));
    }
    let collectors: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT id, name, username FROM admin_users
          WHERE role = 'COLLECTOR' AND isActive = 1 ORDER BY name ASC",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(failed(INTERNAL))?;
    if collectors.is_empty() {
        return Ok(Json(json!([])));
    }
    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(failed(INTERNAL))?;
    let Some(cutoff) = cutoff_for(&clock, months) else {
        return Err(ApiError::Failed(INTERNAL));
    };
    let mut query = QueryBuilder::new(
        "SELECT paid_by_id, amount, paymentMethod, paidAt FROM invoices
          WHERE status = 'PAID' AND paid_by_id IN (",
    );
    let mut list = query.separated(", ");
    for (id, _, _) in &collectors {
        list.push_bind(id);
    }
    query.push(") AND paidAt >= ").push_bind(cutoff);
    query.push(" AND paymentMethod <> 'discount'");
    let rows = query
        .build()
        .fetch_all(&state.pool)
        .await
        .map_err(failed(INTERNAL))?;
    let result: Vec<Value> = collectors
        .iter()
        .map(|(id, name, username)| {
            let mut monthly: HashMap<String, Month> = HashMap::new();
            for row in &rows {
                if row
                    .try_get::<Option<String>, _>("paid_by_id")
                    .ok()
                    .flatten()
                    .as_deref()
                    != Some(id)
                {
                    continue;
                }
                let amount = i64::from(row.try_get::<i32, _>("amount").unwrap_or(0));
                let method = row
                    .try_get::<Option<String>, _>("paymentMethod")
                    .ok()
                    .flatten();
                let paid_at: Option<NaiveDateTime> = row.try_get("paidAt").ok().flatten();
                monthly
                    .entry(month_of(paid_at))
                    .or_default()
                    .add(amount, method.as_deref());
            }
            json!({
                "collector_id": id,
                "collector_name": name,
                "collector_username": username,
                "monthly": months_json(monthly),
            })
        })
        .collect();
    Ok(Json(json!(result)))
}

/// `GET /api/collector/my-settlements?date=YYYY-MM-DD`: what the collector
/// took on one company-local day, and whether an admin confirmed the setoran.
/// A date that is not a plain `YYYY-MM-DD` day is a 500 here; the legacy
/// route also takes a few unusual spellings that JavaScript can parse.
pub async fn my_settlements(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<Vec<(String, String)>>,
) -> Result<Json<Value>, ApiError> {
    let Ok(collector) = state.auth.collector(cookie_of(&headers)).await else {
        return Err(ApiError::Rejected(
            axum::http::StatusCode::UNAUTHORIZED,
            "Unauthorized".to_owned(),
        ));
    };
    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(failed(INTERNAL))?;
    let asked = query
        .iter()
        .find(|(key, _)| key == "date")
        .map(|(_, value)| value.clone())
        .filter(|d| !d.is_empty());
    let date = asked.unwrap_or_else(|| clock.today(Utc::now()).format("%Y-%m-%d").to_string());
    // The legacy parser takes YYYY-MM-DD only, but rolls 30 February into March.
    let Some((start, end)) = clock.days_lenient(&date, &date) else {
        return Err(ApiError::Failed(INTERNAL));
    };

    let invoices = sqlx::query(
        "SELECT id, invoiceNumber, amount, paymentMethod, paidAt, customerName, customerUsername, userId,
                (collectorProof IS NOT NULL AND collectorProof <> '') AS has_proof
           FROM invoices WHERE paid_by_id = ? AND status = 'PAID' AND paidAt >= ? AND paidAt <= ?
          ORDER BY paidAt DESC",
    )
    .bind(&collector.id)
    .bind(start)
    .bind(end)
    .fetch_all(&state.pool)
    .await
    .map_err(failed(INTERNAL))?;
    let text = |row: &sqlx::mysql::MySqlRow, name: &str| {
        row.try_get::<Option<String>, _>(name).ok().flatten()
    };
    let amount_of =
        |row: &sqlx::mysql::MySqlRow| i64::from(row.try_get::<i32, _>("amount").unwrap_or(0));

    let mut summary = [0i64; 4];
    for row in &invoices {
        let amount = amount_of(row);
        summary[0] += amount;
        match text(row, "paymentMethod").as_deref() {
            None | Some("") | Some("cash") => summary[1] += amount,
            Some("discount") => summary[3] += amount,
            Some(_) => summary[2] += amount,
        }
    }

    let confirmation: Option<(String, NaiveDateTime)> = sqlx::query_as(
        "SELECT confirmed_by, confirmedAt FROM collector_settlement_confirmations
          WHERE collector_id = ? AND date = ?",
    )
    .bind(&collector.id)
    .bind(&date)
    .fetch_optional(&state.pool)
    .await
    .map_err(failed(INTERNAL))?;
    let confirmed_by = match &confirmation {
        Some((admin, _)) => {
            let name: Option<Option<String>> =
                sqlx::query_scalar("SELECT name FROM admin_users WHERE id = ?")
                    .bind(admin)
                    .fetch_optional(&state.pool)
                    .await
                    .map_err(failed(INTERNAL))?;
            Some(
                name.flatten()
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| "Admin".to_owned()),
            )
        }
        None => None,
    };

    let transfers: Vec<&sqlx::mysql::MySqlRow> = invoices
        .iter()
        .filter(|r| text(r, "paymentMethod").as_deref() == Some("transfer"))
        .collect();
    let mut proofs: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
    if !transfers.is_empty() {
        let mut query = QueryBuilder::new(
            "SELECT invoice_id, status, rejectReason FROM payment_proofs WHERE invoice_id IN (",
        );
        let mut list = query.separated(", ");
        for row in &transfers {
            list.push_bind(text(row, "id"));
        }
        query.push(")");
        for row in query
            .build()
            .fetch_all(&state.pool)
            .await
            .map_err(failed(INTERNAL))?
        {
            if let Some(id) = text(&row, "invoice_id") {
                proofs.insert(id, (text(&row, "status"), text(&row, "rejectReason")));
            }
        }
    }
    let users = customers(&state.pool, &invoices).await?;

    let rows: Vec<Value> = invoices
        .iter()
        .map(|row| {
            let user = text(row, "userId").and_then(|id| users.get(&id));
            let from_user = |name: &str| user.and_then(|u| text(u, name)).unwrap_or_default();
            let proof = text(row, "id").and_then(|id| proofs.get(&id));
            json!({
                "id": text(row, "id"),
                "invoiceNumber": text(row, "invoiceNumber"),
                "amount": amount_of(row),
                "paymentMethod": text(row, "paymentMethod"),
                "paidAt": iso(row.try_get("paidAt").ok().flatten()),
                "customerName": text(row, "customerName"),
                "customerUsername": text(row, "customerUsername"),
                "customerId": from_user("customer_id"),
                "phone": from_user("phone"),
                "profileName": from_user("profile_name"),
                "areaName": from_user("area_name"),
                "address": from_user("address"),
                "has_proof": row.try_get::<bool, _>("has_proof").unwrap_or(false),
                "proof_status": proof.and_then(|p| p.0.clone()).filter(|s| !s.is_empty()),
                "proof_reject_reason": proof.and_then(|p| p.1.clone()).filter(|s| !s.is_empty()),
            })
        })
        .collect();
    Ok(Json(json!({
        "date": date,
        "summary": {
            "invoice_count": invoices.len(),
            "total_amount": summary[0],
            "cash_amount": summary[1],
            "transfer_amount": summary[2],
            "discount_amount": summary[3],
        },
        "invoices": rows,
        "confirmation": confirmation.map(|(_, at)| json!({ "confirmed_by": confirmed_by, "confirmed_at": iso(Some(at)) })),
    })))
}

/// The bell's list: the collector's stored notifications of the last 30 days, newest first, and the unread count.
pub async fn notifications(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let Ok(collector) = state.auth.collector(cookie_of(&headers)).await else {
        return Err(ApiError::Rejected(
            axum::http::StatusCode::UNAUTHORIZED,
            "Unauthorized".to_owned(),
        ));
    };
    let now = Utc::now().naive_utc();

    let rows = sqlx::query(
        "SELECT id, type, title, message, link, readAt, createdAt FROM collector_notifications
          WHERE collectorId = ? AND createdAt >= ? ORDER BY createdAt DESC LIMIT 30",
    )
    .bind(&collector.id)
    .bind(now - Duration::days(30))
    .fetch_all(&state.pool)
    .await
    .map_err(failed(INTERNAL))?;
    let (unread,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM collector_notifications WHERE collectorId = ? AND readAt IS NULL",
    )
    .bind(&collector.id)
    .fetch_one(&state.pool)
    .await
    .map_err(failed(INTERNAL))?;

    // The legacy route also tidies this collector's rows older than 60 days, fire and forget; they are
    // outside the 30-day window anyway, so the list never depends on it.
    let pool = state.pool.clone();
    let id = collector.id.clone();
    tokio::spawn(async move {
        let _ = sqlx::query(
            "DELETE FROM collector_notifications WHERE collectorId = ? AND createdAt < ?",
        )
        .bind(id)
        .bind(now - Duration::days(60))
        .execute(&pool)
        .await;
    });

    let events: Vec<Value> = rows
        .iter()
        .map(|row| {
            let text = |name: &str| row.try_get::<Option<String>, _>(name).ok().flatten();
            json!({
                "id": text("id"),
                "type": text("type"),
                "title": text("title"),
                "message": text("message"),
                "link": text("link"),
                "timestamp": iso(row.try_get::<Option<NaiveDateTime>, _>("createdAt").ok().flatten()),
                "read": row.try_get::<Option<NaiveDateTime>, _>("readAt").ok().flatten().is_some(),
            })
        })
        .collect();
    Ok(Json(
        json!({ "success": true, "unread": unread, "events": events }),
    ))
}

/// The signed-in collector, or the legacy 401.
pub(crate) async fn signed_in(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<salfanet_auth::Collector, ApiError> {
    match state.auth.collector(cookie_of(headers)).await {
        Ok(collector) => Ok(collector),
        Err(_) => Err(ApiError::Rejected(
            axum::http::StatusCode::UNAUTHORIZED,
            "Unauthorized".to_owned(),
        )),
    }
}

/// `POST /api/collector/notifications`: mark as read, `{ ids: [...] }` for some or `{ all: true }` for every
/// unread one. An unreadable body counts as an empty one. Another collector's id matches nothing.
pub async fn mark_notifications(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let collector = signed_in(&state, &headers).await?.id;
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let all = body.get("all").is_some_and(truthy);
    let ids: Vec<&str> = body
        .get("ids")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).take(100).collect())
        .unwrap_or_default();
    if !all && ids.is_empty() {
        return Err(ApiError::Rejected(
            axum::http::StatusCode::BAD_REQUEST,
            "ids atau all wajib diisi".to_owned(),
        ));
    }

    let mut sql = QueryBuilder::new("UPDATE collector_notifications SET readAt = ");
    sql.push_bind(Utc::now().naive_utc())
        .push(" WHERE readAt IS NULL AND collectorId = ")
        .push_bind(collector);
    if !all {
        sql.push(" AND id IN (");
        let mut list = sql.separated(", ");
        for id in ids {
            list.push_bind(id);
        }
        sql.push(")");
    }
    let result = sql
        .build()
        .execute(&state.pool)
        .await
        .map_err(failed(INTERNAL))?;
    Ok(Json(
        json!({ "success": true, "updated": result.rows_affected() }),
    ))
}

/// `DELETE /api/collector/notifications`: `?id=` for one, or `?read=true` for every read one; `id` wins.
pub async fn delete_notifications(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<Vec<(String, String)>>,
) -> Result<Json<Value>, ApiError> {
    let collector = signed_in(&state, &headers).await?.id;
    // `searchParams.get`: the first value of a repeated name.
    let first = |name: &str| {
        query
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    let id = first("id").filter(|v| !v.is_empty());
    if first("read") != Some("true") && id.is_none() {
        return Err(ApiError::Rejected(
            axum::http::StatusCode::BAD_REQUEST,
            "id atau read=true wajib diisi".to_owned(),
        ));
    }

    let mut sql = QueryBuilder::new("DELETE FROM collector_notifications WHERE collectorId = ");
    sql.push_bind(collector);
    match id {
        Some(id) => {
            sql.push(" AND id = ").push_bind(id);
        }
        None => {
            sql.push(" AND readAt IS NOT NULL");
        }
    }
    let result = sql
        .build()
        .execute(&state.pool)
        .await
        .map_err(failed(INTERNAL))?;
    Ok(Json(
        json!({ "success": true, "deleted": result.rows_affected() }),
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parse_int_follows_javascript() {
        assert_eq!(js_parse_int("6"), Some(6));
        assert_eq!(js_parse_int("  12abc"), Some(12));
        assert_eq!(js_parse_int("-3"), Some(-3));
        assert_eq!(js_parse_int("0x10"), Some(16));
        assert_eq!(js_parse_int("3.9"), Some(3));
        assert_eq!(js_parse_int("abc"), None);
        assert_eq!(js_parse_int("-"), None);
    }

    #[test]
    fn months_roll_over_like_set_month() {
        let at = |y, m, d| {
            NaiveDate::from_ymd_opt(y, m, d)
                .unwrap()
                .and_hms_opt(10, 0, 0)
                .unwrap()
        };
        assert_eq!(months_before(at(2026, 12, 20), 6), Some(at(2026, 6, 20)));
        assert_eq!(months_before(at(2026, 3, 31), 1), Some(at(2026, 3, 3)));
        assert_eq!(months_before(at(2026, 1, 15), 2), Some(at(2025, 11, 15)));
        assert_eq!(months_before(at(2026, 1, 15), -1), Some(at(2026, 2, 15)));
        // 30 Nov 20:00 UTC is already 1 Dec in Jakarta: one month back is 1 Nov there, 31 Oct in UTC.
        let night =
            |y, m, d| NaiveDate::from_ymd_opt(y, m, d).and_then(|d| d.and_hms_opt(20, 0, 0));
        let jakarta = chrono::TimeDelta::hours(7);
        assert_eq!(
            cutoff_at(night(2026, 11, 30).unwrap_or_default(), jakarta, 1),
            night(2026, 10, 31)
        );
    }
}

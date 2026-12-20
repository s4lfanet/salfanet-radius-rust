//! Collector routes that only read: the admin's list of collectors and a
//! collector's own collection history (`/api/collector/list`,
//! `/api/collector/my-collections`).

use std::{collections::HashMap, sync::Arc};

use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, header},
};
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, Timelike, Utc};
use serde_json::{Value, json};
use sqlx::{QueryBuilder, Row};

use crate::{
    AppState,
    admin::{failed, require},
    error::ApiError,
    portal::router_ids,
};

const INTERNAL: &str = "Internal server error";

fn iso(value: Option<NaiveDateTime>) -> Value {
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
/// target month lacks rolls into the next month. The legacy server's own time
/// zone decides this in JavaScript; here it is UTC.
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

/// `GET /api/collector/my-collections?months=6`: what this collector marked
/// paid, in total, by month and the twenty latest.
pub async fn my_collections(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<Vec<(String, String)>>,
) -> Result<Json<Value>, ApiError> {
    let cookie = headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    // The legacy check answers 401 for every failure, a broken database included.
    let Ok(collector) = state.auth.collector(cookie).await else {
        return Err(ApiError::Rejected(
            axum::http::StatusCode::UNAUTHORIZED,
            "Unauthorized".to_owned(),
        ));
    };

    // The first `months` wins, as `searchParams.get` has it.
    let asked = query
        .iter()
        .find(|(key, _)| key == "months")
        .map(|(_, value)| value.as_str())
        .filter(|m| !m.is_empty())
        .unwrap_or("6");
    // NaN months make an invalid date, which Prisma refuses: a 500.
    let months = js_parse_int(asked).map(|m| m.min(24));
    let cutoff = months.and_then(|m| months_before(Utc::now().naive_utc(), m));
    let Some(cutoff) = cutoff else {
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
    let mut user_ids: Vec<String> = invoices.iter().filter_map(|r| text(r, "userId")).collect();
    user_ids.sort();
    user_ids.dedup();
    let mut users: HashMap<String, sqlx::mysql::MySqlRow> = HashMap::new();
    if !user_ids.is_empty() {
        let mut query = QueryBuilder::new(
            "SELECT u.id, u.customer_id, u.phone, u.address, p.name AS profile_name, a.name AS area_name
               FROM pppoe_users u
               LEFT JOIN pppoe_profiles p ON p.id = u.profileId
               LEFT JOIN pppoe_areas a ON a.id = u.areaId
              WHERE u.id IN (",
        );
        let mut list = query.separated(", ");
        for id in &user_ids {
            list.push_bind(id);
        }
        query.push(")");
        for row in query
            .build()
            .fetch_all(&state.pool)
            .await
            .map_err(failed(INTERNAL))?
        {
            if let Some(id) = text(&row, "id") {
                users.insert(id, row);
            }
        }
    }

    #[derive(Default)]
    struct Month {
        count: u64,
        total: i64,
        cash: i64,
        transfer: i64,
    }
    let mut monthly: HashMap<String, Month> = HashMap::new();
    let mut total = 0i64;
    let mut recent = Vec::new();
    for (index, row) in invoices.iter().enumerate() {
        let amount = i64::from(row.try_get::<i32, _>("amount").unwrap_or(0));
        let method = text(row, "paymentMethod");
        let paid_at: Option<NaiveDateTime> = row.try_get("paidAt").ok().flatten();
        let key = paid_at.map_or("unknown".to_owned(), |p| p.format("%Y-%m").to_string());
        let month = monthly.entry(key).or_default();
        month.count += 1;
        month.total += amount;
        match method.as_deref() {
            None | Some("") | Some("cash") => month.cash += amount,
            Some("discount") => {}
            Some(_) => month.transfer += amount,
        }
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
    let mut monthly: Vec<(String, Month)> = monthly.into_iter().collect();
    monthly.sort_by(|a, b| b.0.cmp(&a.0));
    Ok(Json(json!({
        "total_count": invoices.len(),
        "total_amount": total,
        "monthly": monthly.into_iter().map(|(month, m)| json!({
            "month": month, "total_count": m.count, "total_amount": m.total,
            "cash_amount": m.cash, "transfer_amount": m.transfer,
        })).collect::<Vec<_>>(),
        "recent": recent,
    })))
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
    }
}

//! `GET /api/pppoe/users/{id}/activity`: a customer's latest sessions, sign-in attempts or invoices.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, StatusCode},
};
use chrono::NaiveDateTime;
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row};

use crate::{AppState, admin, collector::iso, error::ApiError, query::Params};

type Answer = (StatusCode, Json<Value>);

fn refused(status: StatusCode, message: &str) -> Answer {
    (status, Json(json!({ "success": false, "error": message })))
}

/// The leading whole number, as the legacy route reads `limit`.
fn leading(text: &str) -> Option<i64> {
    let text = text.trim_start();
    let (sign, rest) = match text.as_bytes().first() {
        Some(b'-') => (-1, &text[1..]),
        Some(b'+') => (1, &text[1..]),
        _ => (1, text),
    };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<i64>().ok().map(|n| sign * n)
}

/// Two decimals with halves rounded up, or whole bytes below a kilobyte.
fn size(bytes: i64) -> String {
    for (unit, name) in [(1_i64 << 30, "GB"), (1 << 20, "MB"), (1 << 10, "KB")] {
        if bytes >= unit {
            let unit = i128::from(unit);
            let hundredths = (i128::from(bytes) * 100 + unit / 2) / unit;
            return format!("{}.{:02} {name}", hundredths / 100, hundredths % 100);
        }
    }
    format!("{bytes} B")
}

fn length(seconds: Option<i64>) -> String {
    match seconds {
        None | Some(0) => "-".to_owned(),
        Some(s) => format!("{}h {}m {}s", s / 3600, s % 3600 / 60, s % 60),
    }
}

/// The newest `limit` rows. A negative limit means the oldest ones, still listed newest first.
fn ordered(statement: &str, column: &str, limit: i64) -> String {
    let order = if limit < 0 { "ASC" } else { "DESC" };
    format!("{statement} ORDER BY {column} {order} LIMIT ?")
}

async fn sessions(pool: &MySqlPool, username: &str, limit: i64) -> Result<Vec<Value>, sqlx::Error> {
    let statement = ordered(
        "SELECT CAST(radacctid AS SIGNED) AS id, acctsessionid, acctstarttime, acctstoptime,
                CAST(acctsessiontime AS SIGNED) AS seconds, CAST(acctinputoctets AS SIGNED) AS received,
                CAST(acctoutputoctets AS SIGNED) AS sent, nasipaddress, acctterminatecause, callingstationid
           FROM radacct WHERE username = ?",
        "acctstarttime",
        limit,
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(statement))
        .bind(username)
        .bind(limit.unsigned_abs())
        .fetch_all(pool)
        .await?;
    rows.iter()
        .map(|row| {
            let download: i64 = row.try_get::<Option<i64>, _>("received")?.unwrap_or(0);
            let upload: i64 = row.try_get::<Option<i64>, _>("sent")?.unwrap_or(0);
            let seconds: Option<i64> = row.try_get("seconds")?;
            let stop: Option<NaiveDateTime> = row.try_get("acctstoptime")?;
            let mac: String = row.try_get("callingstationid")?;
            Ok(json!({
                "id": row.try_get::<i64, _>("id")?.to_string(),
                "sessionId": row.try_get::<String, _>("acctsessionid")?,
                "startTime": iso(row.try_get::<Option<NaiveDateTime>, _>("acctstarttime")?),
                "stopTime": iso(stop),
                "duration": seconds,
                "durationFormatted": length(seconds),
                "download": size(download),
                "upload": size(upload),
                "total": size(download.saturating_add(upload)),
                "nasIp": row.try_get::<String, _>("nasipaddress")?,
                "terminateCause": row.try_get::<String, _>("acctterminatecause")?,
                "macAddress": if mac.is_empty() { "-".to_owned() } else { mac },
                "isOnline": stop.is_none(),
            }))
        })
        .collect()
}

async fn sign_ins(pool: &MySqlPool, username: &str, limit: i64) -> Result<Vec<Value>, sqlx::Error> {
    let statement = ordered(
        "SELECT CAST(id AS SIGNED) AS id, username, reply, authdate FROM radpostauth WHERE username = ?",
        "authdate",
        limit,
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(statement))
        .bind(username)
        .bind(limit.unsigned_abs())
        .fetch_all(pool)
        .await?;
    rows.iter()
        .map(|row| {
            let reply: String = row.try_get("reply")?;
            Ok(json!({
                "id": row.try_get::<i64, _>("id")?,
                "username": row.try_get::<String, _>("username")?,
                "reply": reply,
                "authdate": iso(row.try_get::<Option<NaiveDateTime>, _>("authdate")?),
                "success": reply == "Access-Accept",
            }))
        })
        .collect()
}

async fn invoices(pool: &MySqlPool, id: &str, limit: i64) -> Result<Vec<Value>, sqlx::Error> {
    let statement = ordered(
        "SELECT id, invoiceNumber, CAST(amount AS SIGNED) AS amount, CAST(status AS CHAR) AS status,
                dueDate, paidAt, createdAt FROM invoices WHERE userId = ?",
        "createdAt",
        limit,
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(statement))
        .bind(id)
        .bind(limit.unsigned_abs())
        .fetch_all(pool)
        .await?;
    let date = |row: &sqlx::mysql::MySqlRow, column: &str| {
        row.try_get::<Option<NaiveDateTime>, _>(column).map(iso)
    };
    rows.iter()
        .map(|row| {
            Ok(json!({
                "id": row.try_get::<String, _>("id")?,
                "invoiceNumber": row.try_get::<String, _>("invoiceNumber")?,
                "amount": row.try_get::<i64, _>("amount")?,
                "status": row.try_get::<String, _>("status")?,
                "dueDate": date(row, "dueDate")?,
                "paidAt": date(row, "paidAt")?,
                "createdAt": date(row, "createdAt")?,
            }))
        })
        .collect()
}

pub async fn activity(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<Answer, ApiError> {
    admin::require(&state, &headers, &["customers.view"]).await?;
    let params = Params::parse(raw.as_deref());
    let kind = params
        .non_empty("type")
        .unwrap_or_else(|| "sessions".to_owned());
    let limit = leading(&params.non_empty("limit").unwrap_or_else(|| "20".to_owned()));
    Ok(answer(&state.pool, &id, &kind, limit)
        .await
        .unwrap_or_else(|error| {
            tracing::error!(%error, "customer activity failed");
            refused(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
        }))
}

async fn answer(
    pool: &MySqlPool,
    id: &str,
    kind: &str,
    limit: Option<i64>,
) -> Result<Answer, sqlx::Error> {
    let username: Option<String> =
        sqlx::query_scalar("SELECT username FROM pppoe_users WHERE id = ?")
            .bind(id)
            .fetch_optional(pool)
            .await?;
    let Some(username) = username else {
        return Ok(refused(StatusCode::NOT_FOUND, "User not found"));
    };
    if !["sessions", "auth", "invoices"].contains(&kind) {
        return Ok(refused(StatusCode::BAD_REQUEST, "Invalid type parameter"));
    }
    let Some(limit) = limit else {
        return Ok(refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Invalid limit parameter",
        ));
    };
    let mut data = match kind {
        "sessions" => sessions(pool, &username, limit).await?,
        "auth" => sign_ins(pool, &username, limit).await?,
        _ => invoices(pool, id, limit).await?,
    };
    if limit < 0 {
        data.reverse();
    }
    Ok((
        StatusCode::OK,
        Json(json!({ "success": true, "data": data })),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves_round_up() {
        assert_eq!(size(1023), "1023 B");
        assert_eq!(size(1152), "1.13 KB");
        assert_eq!(size(5_368_709_120), "5.00 GB");
        assert_eq!(leading("5x"), Some(5));
        assert_eq!(leading("x"), None);
    }
}

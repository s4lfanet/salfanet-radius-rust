//! The hooks FreeRADIUS's `rlm_rest` calls on every login and accounting packet: `/api/radius/authorize`,
//! `/api/radius/post-auth` and `/api/radius/accounting`. Only this machine may call them. They never fail a login by
//! being broken: on any error the answer is 204 and FreeRADIUS carries on with its SQL tables, as the legacy routes do.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::{Duration, NaiveDateTime};
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row, mysql::MySqlRow};

use crate::{AppState, collector_setoran::now_ms};

fn pass() -> Response {
    StatusCode::NO_CONTENT.into_response()
}

fn reject(message: &str) -> Response {
    Json(json!({ "control:Auth-Type": "Reject", "reply:Reply-Message": message })).into_response()
}

/// `rlm_rest` may send the quotes escaped (`\\"`), which is not JSON until they are undone.
fn parse(body: &[u8]) -> Option<Value> {
    serde_json::from_slice(body).ok().or_else(|| {
        let cleaned = String::from_utf8_lossy(body).replace("\\\"", "\"");
        serde_json::from_str(&cleaned).ok()
    })
}

fn username(body: &Value) -> Option<&str> {
    body.get("username")
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty())
}

async fn voucher(pool: &MySqlPool, code: &str) -> Result<Option<MySqlRow>, sqlx::Error> {
    sqlx::query(
        "SELECT v.id, v.code, CAST(v.status AS CHAR) AS status, v.expiresAt, v.firstLoginAt, v.orderId, v.agentId,
                p.name AS plan, p.costPrice, p.sellingPrice, p.resellerFee, p.validityValue,
                CAST(p.validityUnit AS CHAR) AS validityUnit
           FROM hotspot_vouchers v JOIN hotspot_profiles p ON p.id = v.profileId
          WHERE v.code = ?",
    )
    .bind(code)
    .fetch_optional(pool)
    .await
}

fn time(row: &MySqlRow, column: &str) -> Result<Option<NaiveDateTime>, sqlx::Error> {
    row.try_get(column)
}

async fn expire(pool: &MySqlPool, id: &str) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE hotspot_vouchers SET status = 'EXPIRED', updatedAt = ? WHERE id = ?")
        .bind(now_ms())
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Shows the reason in the auth log; a failure here changes nothing for the login.
async fn log_rejection(pool: &MySqlPool, username: &str, message: &str) {
    let written = sqlx::query(
        "INSERT INTO radpostauth (username, pass, reply, authdate) VALUES (?, ?, 'Access-Reject', ?)",
    )
    .bind(username)
    .bind(message)
    .bind(now_ms())
    .execute(pool)
    .await;
    if let Err(error) = written {
        tracing::warn!(%error, "radius rejection not logged");
    }
}

/// `POST /api/radius/authorize`
pub async fn authorize(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let Some(body) = parse(&body) else {
        return pass();
    };
    let Some(name) = username(&body) else {
        return pass();
    };
    decide(&state.pool, name).await.unwrap_or_else(|error| {
        tracing::error!(%error, "radius authorize failed");
        pass()
    })
}

async fn decide(pool: &MySqlPool, name: &str) -> Result<Response, sqlx::Error> {
    let Some(voucher) = voucher(pool, name).await? else {
        let status: Option<(String,)> =
            sqlx::query_as("SELECT CAST(status AS CHAR) FROM pppoe_users WHERE username = ?")
                .bind(name)
                .fetch_optional(pool)
                .await?;
        // Isolated and expired customers are let in: their RADIUS group already limits them to the payment page.
        let message = match status.as_ref().map(|s| s.0.as_str()) {
            Some("blocked" | "BLOCKED") => "Akun Diblokir - Hubungi Admin",
            Some("stop" | "suspended" | "SUSPENDED") => "Langganan Dihentikan - Hubungi Admin",
            Some(_) => return Ok(pass()),
            None => "User Tidak Terdaftar",
        };
        log_rejection(pool, name, message).await;
        return Ok(reject(message));
    };
    let now = now_ms();
    let expires = time(&voucher, "expiresAt")?;
    let status: String = voucher.try_get("status")?;
    let expired = status == "EXPIRED";
    if expired || expires.is_some_and(|at| now > at) {
        if !expired {
            expire(pool, voucher.try_get("id")?).await?;
        }
        log_rejection(pool, name, "Kode Voucher Kadaluarsa").await;
        return Ok(reject("Kode Voucher Kadaluarsa"));
    }
    // The voucher code is also the password; the time left goes with it, so that a reconnect does not start over.
    let mut answer = json!({ "control:Cleartext-Password": name });
    let left = expires.map_or(0, |at| (at - now).num_seconds());
    if left > 0 {
        answer["reply:Session-Timeout"] = json!(left.to_string());
    }
    Ok(Json(answer).into_response())
}

/// `POST /api/radius/post-auth`: the first login starts a voucher's validity and books the sale.
pub async fn post_auth(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return pass();
    };
    if body.get("reply").and_then(Value::as_str) != Some("Access-Accept") {
        return pass();
    }
    let Some(name) = username(&body) else {
        return pass();
    };
    accepted(&state.pool, name).await.unwrap_or_else(|error| {
        tracing::error!(%error, "radius post-auth failed");
        pass()
    })
}

async fn accepted(pool: &MySqlPool, name: &str) -> Result<Response, sqlx::Error> {
    let Some(voucher) = voucher(pool, name).await? else {
        return Ok(pass());
    };
    let now = now_ms();
    let id: String = voucher.try_get("id")?;
    if time(&voucher, "expiresAt")?.is_some_and(|at| now > at) {
        expire(pool, &id).await?;
        return Ok(reject("Voucher Kadaluarsa"));
    }
    if time(&voucher, "firstLoginAt")?.is_some() {
        return Ok(pass());
    }
    let value = voucher.try_get::<i64, _>("validityValue")?;
    let unit: String = voucher.try_get("validityUnit")?;
    let length = match unit.as_str() {
        "MINUTES" => Duration::minutes(value),
        "HOURS" => Duration::hours(value),
        "DAYS" => Duration::days(value),
        // The legacy code counts a month as thirty days.
        "MONTHS" => Duration::days(value * 30),
        _ => Duration::zero(),
    };
    // Only the request that starts the clock books the sale, so two packets at once cannot book it twice.
    let started = sqlx::query(
        "UPDATE hotspot_vouchers SET firstLoginAt = ?, expiresAt = ?, status = 'ACTIVE', updatedAt = ?
          WHERE id = ? AND firstLoginAt IS NULL",
    )
    .bind(now)
    .bind(now + length)
    .bind(now)
    .bind(&id)
    .execute(pool)
    .await?
    .rows_affected();
    let online_order = voucher
        .try_get::<Option<String>, _>("orderId")?
        .is_some_and(|order| !order.is_empty());
    if started > 0
        && !online_order
        && let Err(error) = book_sale(pool, &voucher, now).await
    {
        tracing::error!(%error, "voucher sale not booked");
    }
    Ok(pass())
}

async fn category(pool: &MySqlPool, id: &str) -> Result<bool, sqlx::Error> {
    Ok(
        sqlx::query("SELECT id FROM transaction_categories WHERE id = ?")
            .bind(id)
            .fetch_optional(pool)
            .await?
            .is_some(),
    )
}

struct Entry<'a> {
    category: &'a str,
    kind: &'a str,
    amount: i64,
    description: String,
    reference: String,
    notes: String,
}

async fn enter(pool: &MySqlPool, entry: Entry<'_>, at: NaiveDateTime) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO transactions (id, categoryId, type, amount, description, date, reference, notes, createdAt, updatedAt)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(entry.category)
    .bind(entry.kind)
    .bind(entry.amount)
    .bind(entry.description)
    .bind(at)
    .bind(entry.reference)
    .bind(entry.notes)
    .bind(at)
    .bind(at)
    .execute(pool)
    .await?;
    Ok(())
}

/// The voucher's price as income and, for an agent's voucher, the commission as an expense.
async fn book_sale(
    pool: &MySqlPool,
    voucher: &MySqlRow,
    now: NaiveDateTime,
) -> Result<(), sqlx::Error> {
    const INCOME: &str = "cat-income-hotspot";
    const COMMISSION: &str = "cat-expense-komisi";
    let code: String = voucher.try_get("code")?;
    let reference = format!("VOUCHER-{code}");
    if !category(pool, INCOME).await? {
        return Ok(());
    }
    let booked = sqlx::query("SELECT id FROM transactions WHERE reference = ? LIMIT 1")
        .bind(&reference)
        .fetch_optional(pool)
        .await?;
    if booked.is_some() {
        return Ok(());
    }
    let plan: String = voucher.try_get("plan")?;
    let price: i64 = voucher.try_get("sellingPrice")?;
    let cost: i64 = voucher.try_get("costPrice")?;
    let fee: i64 = voucher.try_get("resellerFee")?;
    let agent: Option<String> = voucher.try_get("agentId")?;
    let by_agent = if agent.is_some() { " (Agent)" } else { "" };
    let income = Entry {
        category: INCOME,
        kind: "INCOME",
        amount: price,
        description: format!("Voucher {plan} - {code}{by_agent}"),
        reference,
        notes: format!(
            "Pendapatan voucher hotspot (Harga Jual: Rp {price}, Harga Modal: Rp {cost})"
        ),
    };
    enter(pool, income, now).await?;
    let Some(agent) = agent else {
        return Ok(());
    };
    if fee <= 0 || !category(pool, COMMISSION).await? {
        return Ok(());
    }
    let agent: Option<(String,)> = sqlx::query_as("SELECT name FROM agents WHERE id = ?")
        .bind(agent)
        .fetch_optional(pool)
        .await?;
    let agent = agent
        .map(|a| a.0)
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Unknown".to_owned());
    let commission = Entry {
        category: COMMISSION,
        kind: "EXPENSE",
        amount: fee,
        description: format!("Komisi Agent {agent} - Voucher {code}"),
        reference: format!("COMMISSION-{code}"),
        notes: format!(
            "Komisi agent untuk voucher {plan} (Net Profit: Rp {})",
            price - fee
        ),
    };
    enter(pool, commission, now).await
}

/// `POST /api/radius/accounting`: FreeRADIUS's SQL module records the sessions; there is nothing left to do here.
pub async fn accounting() -> Response {
    pass()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaped_quotes_are_undone() {
        let body = parse(br#"{\"username\": \"a\"}"#);
        assert_eq!(body.as_ref().and_then(username), Some("a"));
        assert!(parse(b"nonsense").is_none());
        assert_eq!(username(&json!({ "username": 5 })), None);
    }
}

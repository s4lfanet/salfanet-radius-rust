//! A customer's add-ons: `GET`/`POST /api/pppoe/users/{id}/addons` and
//! `DELETE /api/customer-addons/{id}`. A recurring add-on also changes the customer's
//! unpaid invoices due from the first day of the month it starts or stops in.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime};
use serde_json::{Value, json};
use sqlx::{MySql, MySqlPool, Row, Transaction, mysql::MySqlRow};

use crate::{
    AppState, admin, body::Body, body::truthy, collector::iso, collector_setoran::now_ms,
    error::ApiError, invoice_generate::row_id,
};

type Answer = (StatusCode, Json<Value>);

const UNPAID: &str = "SELECT id, CAST(amount AS SIGNED) AS amount, CAST(addonAmount AS SIGNED) AS extra
    FROM invoices WHERE userId = ? AND status IN ('PENDING', 'OVERDUE') AND dueDate >= ? FOR UPDATE";

fn refused(status: StatusCode, message: &str) -> Answer {
    (status, Json(json!({ "error": message })))
}

fn or_internal(result: Result<Answer, sqlx::Error>) -> Answer {
    result.unwrap_or_else(|error| {
        tracing::error!(%error, "customer add-on request failed");
        refused(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
    })
}

fn month_start(at: NaiveDateTime) -> Option<NaiveDateTime> {
    at.date().with_day(1)?.and_hms_opt(0, 0, 0)
}

/// An ISO timestamp with offset, or a date meaning midnight UTC.
fn instant(text: &str) -> Option<NaiveDateTime> {
    DateTime::parse_from_rfc3339(text)
        .map(|t| t.naive_utc())
        .ok()
        .or_else(|| {
            NaiveDate::parse_from_str(text, "%Y-%m-%d")
                .ok()?
                .and_hms_opt(0, 0, 0)
        })
}

fn addon_type(row: &MySqlRow) -> Result<Value, sqlx::Error> {
    Ok(json!({
        "id": row.try_get::<String, _>("type_id")?,
        "name": row.try_get::<String, _>("name")?,
        "description": row.try_get::<Option<String>, _>("description")?,
        "price": row.try_get::<i64, _>("price")?,
        "isRecurring": row.try_get::<i64, _>("recurring")? != 0,
        "isActive": row.try_get::<i64, _>("active")? != 0,
    }))
}

async fn listed(pool: &MySqlPool, id: &str) -> Result<Answer, sqlx::Error> {
    if sqlx::query("SELECT id FROM pppoe_users WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .is_none()
    {
        return Ok(refused(StatusCode::NOT_FOUND, "User not found"));
    }
    let rows = sqlx::query(
        "SELECT c.id, c.pppoe_user_id, c.addon_type_id, CAST(c.priceOverride AS SIGNED) AS own,
                c.startDate, c.endDate, c.notes, c.createdAt, t.id AS type_id, t.name, t.description,
                CAST(t.price AS SIGNED) AS price, CAST(t.isRecurring AS SIGNED) AS recurring,
                CAST(t.isActive AS SIGNED) AS active
           FROM customer_addons c JOIN addon_types t ON t.id = c.addon_type_id
          WHERE c.pppoe_user_id = ? ORDER BY c.startDate DESC",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    let addons = rows
        .iter()
        .map(|row| {
            let own: Option<i64> = row.try_get("own")?;
            let price: i64 = row.try_get("price")?;
            Ok(json!({
                "id": row.try_get::<String, _>("id")?,
                "pppoeUserId": row.try_get::<String, _>("pppoe_user_id")?,
                "addonTypeId": row.try_get::<String, _>("addon_type_id")?,
                "priceOverride": own,
                "effective_price": own.unwrap_or(price),
                "startDate": iso(row.try_get::<Option<NaiveDateTime>, _>("startDate")?),
                "endDate": iso(row.try_get::<Option<NaiveDateTime>, _>("endDate")?),
                "notes": row.try_get::<Option<String>, _>("notes")?,
                "createdAt": iso(row.try_get::<Option<NaiveDateTime>, _>("createdAt")?),
                "addonType": addon_type(row)?,
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    Ok((StatusCode::OK, Json(json!({ "addons": addons }))))
}

/// What `POST` was asked to add; `None` where the legacy handler would fail on the value.
struct Wanted {
    type_id: String,
    own_price: Option<i64>,
    start: NaiveDateTime,
    notes: Option<String>,
}

fn wanted(body: &Body, type_id: &str, now: NaiveDateTime) -> Option<Wanted> {
    let own_price = match body.get("priceOverride") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_i64().filter(|n| i32::try_from(*n).is_ok())?),
    };
    let start = match body.get("startDate") {
        Some(value) if truthy(value) => instant(value.as_str()?)?,
        _ => now,
    };
    let notes = match body.get("notes") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_str()?.trim().to_owned()).filter(|s| !s.is_empty()),
    };
    Some(Wanted {
        type_id: type_id.to_owned(),
        own_price,
        start,
        notes,
    })
}

async fn bill(
    tx: &mut Transaction<'_, MySql>,
    user: &str,
    want: &Wanted,
    name: &str,
    price: i64,
    now: NaiveDateTime,
) -> Result<(), sqlx::Error> {
    let Some(from) = month_start(want.start) else {
        return Ok(());
    };
    let invoices = sqlx::query(UNPAID)
        .bind(user)
        .bind(from)
        .fetch_all(&mut **tx)
        .await?;
    for invoice in invoices {
        let invoice: String = invoice.try_get("id")?;
        let billed = sqlx::query(
            "SELECT id FROM invoice_addons WHERE invoice_id = ? AND addon_type_id = ? LIMIT 1",
        )
        .bind(&invoice)
        .bind(&want.type_id)
        .fetch_optional(&mut **tx)
        .await?;
        if billed.is_some() {
            continue;
        }
        sqlx::query(
            "INSERT INTO invoice_addons (id, invoice_id, addon_type_id, addonName, amount) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(row_id()?)
        .bind(&invoice)
        .bind(&want.type_id)
        .bind(name)
        .bind(price)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "UPDATE invoices SET addonAmount = addonAmount + ?, amount = amount + ?, updatedAt = ? WHERE id = ?",
        )
        .bind(price)
        .bind(price)
        .bind(now)
        .bind(&invoice)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

async fn added(
    pool: &MySqlPool,
    user: &str,
    admin: &str,
    bytes: &[u8],
) -> Result<Answer, sqlx::Error> {
    let failed = || refused(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error");
    if sqlx::query("SELECT id FROM pppoe_users WHERE id = ?")
        .bind(user)
        .fetch_optional(pool)
        .await?
        .is_none()
    {
        return Ok(refused(StatusCode::NOT_FOUND, "User not found"));
    }
    let Some(body) = Body::parse(bytes) else {
        return Ok(failed());
    };
    let type_id = match body.get("addonTypeId") {
        Some(value) if truthy(value) => value.as_str(),
        _ => {
            return Ok(refused(StatusCode::BAD_REQUEST, "addonTypeId is required"));
        }
    };
    let Some(type_id) = type_id else {
        return Ok(failed());
    };
    let Some(kind) = sqlx::query(
        "SELECT id AS type_id, name, description, CAST(price AS SIGNED) AS price,
                CAST(isRecurring AS SIGNED) AS recurring, CAST(isActive AS SIGNED) AS active,
                createdAt, updatedAt
           FROM addon_types WHERE id = ?",
    )
    .bind(type_id)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(refused(StatusCode::NOT_FOUND, "Addon type not found"));
    };
    if kind.try_get::<i64, _>("active")? == 0 {
        return Ok(refused(StatusCode::BAD_REQUEST, "Addon type is not active"));
    }
    let now = now_ms();
    let Some(want) = wanted(&body, type_id, now) else {
        return Ok(failed());
    };
    let price = match want.own_price {
        Some(own) => own,
        None => kind.try_get("price")?,
    };
    let id = row_id()?;
    let admin = Some(admin).filter(|a| !a.is_empty());

    // One transaction, so an invoice is never left changed without its add-on.
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO customer_addons (id, pppoe_user_id, addon_type_id, priceOverride, startDate, notes,
                                      created_by_admin_id, createdAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(user)
    .bind(&want.type_id)
    .bind(want.own_price)
    .bind(want.start)
    .bind(&want.notes)
    .bind(admin)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    if kind.try_get::<i64, _>("recurring")? != 0 {
        let name: String = kind.try_get("name")?;
        bill(&mut tx, user, &want, &name, price, now).await?;
    }
    tx.commit().await?;

    let mut described = addon_type(&kind)?;
    if let Value::Object(fields) = &mut described {
        for column in ["createdAt", "updatedAt"] {
            fields.insert(
                column.to_owned(),
                json!(iso(kind.try_get::<Option<NaiveDateTime>, _>(column)?)),
            );
        }
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({ "addon": {
            "id": id,
            "pppoeUserId": user,
            "addonTypeId": want.type_id,
            "priceOverride": want.own_price,
            "startDate": iso(Some(want.start)),
            "endDate": Value::Null,
            "notes": want.notes,
            "createdByAdminId": admin,
            "createdAt": iso(Some(now)),
            "addonType": described,
            "effective_price": price,
        } })),
    ))
}

async fn stopped(pool: &MySqlPool, id: &str) -> Result<Answer, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let Some(addon) = sqlx::query(
        "SELECT c.pppoe_user_id, c.addon_type_id, c.endDate, CAST(t.isRecurring AS SIGNED) AS recurring
           FROM customer_addons c JOIN addon_types t ON t.id = c.addon_type_id
          WHERE c.id = ? FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(refused(StatusCode::NOT_FOUND, "Customer addon not found"));
    };
    if addon
        .try_get::<Option<NaiveDateTime>, _>("endDate")?
        .is_some()
    {
        return Ok(refused(StatusCode::BAD_REQUEST, "Addon is already stopped"));
    }
    let now = now_ms();
    sqlx::query("UPDATE customer_addons SET endDate = ? WHERE id = ?")
        .bind(now)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    if addon.try_get::<i64, _>("recurring")? != 0
        && let Some(from) = month_start(now)
    {
        let type_id: String = addon.try_get("addon_type_id")?;
        let invoices = sqlx::query(UNPAID)
            .bind(addon.try_get::<String, _>("pppoe_user_id")?)
            .bind(from)
            .fetch_all(&mut *tx)
            .await?;
        for invoice in invoices {
            let key: String = invoice.try_get("id")?;
            let lines = sqlx::query(
                "SELECT CAST(amount AS SIGNED) AS amount FROM invoice_addons WHERE invoice_id = ? AND addon_type_id = ?",
            )
            .bind(&key)
            .bind(&type_id)
            .fetch_all(&mut *tx)
            .await?;
            if lines.is_empty() {
                continue;
            }
            let mut total = 0_i64;
            for line in &lines {
                total += line.try_get::<i64, _>("amount")?;
            }
            sqlx::query("DELETE FROM invoice_addons WHERE invoice_id = ? AND addon_type_id = ?")
                .bind(&key)
                .bind(&type_id)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "UPDATE invoices SET addonAmount = ?, amount = ?, updatedAt = ? WHERE id = ?",
            )
            .bind((invoice.try_get::<i64, _>("extra")? - total).max(0))
            .bind((invoice.try_get::<i64, _>("amount")? - total).max(0))
            .bind(now)
            .bind(&key)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    Ok((
        StatusCode::OK,
        Json(json!({ "success": true, "message": "Addon stopped successfully." })),
    ))
}

pub async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Answer, ApiError> {
    admin::require(&state, &headers, &["customers.view"]).await?;
    Ok(or_internal(listed(&state.pool, &id).await))
}

pub async fn add(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Result<Answer, ApiError> {
    let (admin, _) = admin::require_admin(&state, &headers, &["customers.edit"]).await?;
    Ok(or_internal(
        added(&state.pool, &id, &admin.id, &bytes).await,
    ))
}

pub async fn stop(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Answer, ApiError> {
    admin::require(&state, &headers, &["customers.edit"]).await?;
    Ok(or_internal(stopped(&state.pool, &id).await))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_body_like_the_legacy_route() {
        let now = instant("2026-03-15").unwrap_or_default();
        let read = |json: &str| Body::parse(json.as_bytes()).and_then(|b| wanted(&b, "t", now));
        let plain = read(r#"{"notes":"  "}"#);
        assert!(
            plain.is_some_and(|w| w.notes.is_none() && w.own_price.is_none() && w.start == now)
        );
        assert!(read(r#"{"priceOverride":"5000"}"#).is_none());
        assert!(read(r#"{"startDate":"nanti"}"#).is_none());
        assert_eq!(month_start(now), instant("2026-03-01"));
    }
}

//! `/api/admin/pppoe/users/{id}/deposit`: tops up a customer's balance and lists the earlier top-ups.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::NaiveDateTime;
use serde_json::{Map, Value, json};
use sqlx::{MySqlPool, Row, mysql::MySqlRow};

use crate::{
    AppState, admin::require, collector::iso, collector_setoran::now_ms,
    collector_users::thousands, error::ApiError, push,
};

const FAILED: ApiError = ApiError::Failed("Internal server error");
const CATEGORY: &str = "Deposit Saldo";

fn failed(error: impl std::fmt::Display) -> ApiError {
    tracing::error!(%error, "deposit failed");
    FAILED
}

#[derive(Debug, PartialEq)]
struct Deposit {
    amount: i64,
    method: Option<String>,
    note: Option<String>,
}

fn kind(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

/// An optional text of at most `max` UTF-16 units, empty counted as absent.
fn optional(
    body: &Map<String, Value>,
    key: &str,
    max: usize,
    errors: &mut Map<String, Value>,
) -> Option<String> {
    let problem = match body.get(key) {
        None => return None,
        Some(Value::String(text)) if text.encode_utf16().count() <= max => {
            return Some(text.clone()).filter(|t| !t.is_empty());
        }
        Some(Value::String(_)) => {
            format!("Too big: expected string to have <={max} characters")
        }
        other => format!("Invalid input: expected string, received {}", kind(other)),
    };
    errors.insert(key.to_owned(), json!([problem]));
    None
}

/// The legacy schema; `Err` holds its `fieldErrors`.
fn asked(body: &Value) -> Result<Deposit, Map<String, Value>> {
    let mut errors = Map::new();
    let Some(body) = body.as_object() else {
        return Err(errors);
    };
    let mut amount = 0;
    match body.get("amount") {
        Some(Value::Number(number)) => {
            let value = number.as_f64().unwrap_or(0.0);
            // A fraction is refused before the sign is looked at.
            let problem = if value.fract() != 0.0 {
                Some("Invalid input: expected int, received number")
            } else if value <= 0.0 {
                Some("Amount harus lebih dari 0")
            } else {
                None
            };
            if let Some(problem) = problem {
                errors.insert("amount".to_owned(), json!([problem]));
            } else {
                #[allow(clippy::cast_possible_truncation)] // whole and positive; too big saturates
                let whole = value as i64;
                amount = whole;
            }
        }
        other => {
            let problem = format!("Invalid input: expected number, received {}", kind(other));
            errors.insert("amount".to_owned(), json!([problem]));
        }
    }
    let method = optional(body, "paymentMethod", 50, &mut errors);
    let note = optional(body, "note", 500, &mut errors);
    if errors.is_empty() {
        Ok(Deposit {
            amount,
            method,
            note,
        })
    } else {
        Err(errors)
    }
}

/// The balance and the ledger row, both or neither. Returns the new balance.
async fn book(
    pool: &MySqlPool,
    id: &str,
    username: &str,
    deposit: &Deposit,
) -> Result<i64, sqlx::Error> {
    let now = now_ms();
    let mut tx = pool.begin().await?;
    let category: Option<String> =
        sqlx::query_scalar("SELECT id FROM transaction_categories WHERE name = ? LIMIT 1")
            .bind(CATEGORY)
            .fetch_optional(&mut *tx)
            .await?;
    let category = if let Some(category) = category {
        category
    } else {
        let category = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO transaction_categories (id, name, type, description, isActive, createdAt, updatedAt)
             VALUES (?, ?, 'INCOME', 'Top up saldo user', 1, ?, ?)",
        )
        .bind(&category)
        .bind(CATEGORY)
        .bind(now)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        category
    };
    sqlx::query("UPDATE pppoe_users SET balance = balance + ?, updatedAt = ? WHERE id = ?")
        .bind(deposit.amount)
        .bind(now)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let balance: i64 =
        sqlx::query_scalar("SELECT CAST(balance AS SIGNED) FROM pppoe_users WHERE id = ?")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    let description = deposit
        .note
        .clone()
        .unwrap_or_else(|| format!("Top up saldo deposit untuk user {username}"));
    let notes = format!(
        "Payment Method: {}",
        deposit.method.as_deref().unwrap_or("MANUAL")
    );
    sqlx::query(
        "INSERT INTO transactions (id, categoryId, amount, type, description, date, reference, notes, createdBy, createdAt, updatedAt)
         VALUES (?, ?, ?, 'INCOME', ?, ?, ?, ?, 'admin', ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(&category)
    .bind(deposit.amount)
    .bind(description)
    .bind(now)
    .bind(format!("DEPOSIT-{id}-{}", now.and_utc().timestamp_millis()))
    .bind(notes)
    .bind(now)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(balance)
}

/// `toLocaleString('id-ID')` of a whole number.
fn grouped(amount: i64) -> String {
    let sign = if amount < 0 { "-" } else { "" };
    format!("{sign}{}", thousands(amount.saturating_abs()))
}

pub async fn top_up(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["customers.edit"]).await?;
    let refused = |status: StatusCode, body: Value| (status, Json(body)).into_response();
    let Ok(body) = serde_json::from_slice::<Value>(&bytes) else {
        let error = json!({ "error": "Invalid JSON body" });
        return Ok(refused(StatusCode::BAD_REQUEST, error));
    };
    let deposit = match asked(&body) {
        Ok(deposit) => deposit,
        Err(errors) => {
            let error = json!({ "error": "Validation failed", "errors": errors });
            return Ok(refused(StatusCode::UNPROCESSABLE_ENTITY, error));
        }
    };
    let user = sqlx::query(
        "SELECT username, CAST(balance AS SIGNED) AS balance FROM pppoe_users WHERE id = ?",
    )
    .bind(&id)
    .fetch_optional(&state.pool)
    .await
    .map_err(failed)?;
    let Some(user) = user else {
        let error = json!({ "error": "User tidak ditemukan" });
        return Ok(refused(StatusCode::NOT_FOUND, error));
    };
    let username: String = user.try_get("username").map_err(failed)?;
    let previous: i64 = user.try_get("balance").map_err(failed)?;
    let balance = book(&state.pool, &id, &username, &deposit)
        .await
        .map_err(failed)?;
    push::customer_info(
        &state,
        &id,
        "Saldo Bertambah",
        &format!(
            "Saldo Anda bertambah Rp {}. Saldo sekarang Rp {}.",
            grouped(deposit.amount),
            grouped(balance)
        ),
    )
    .await;
    Ok(Json(json!({
        "message": "Top up berhasil",
        "data": {
            "username": username,
            "previousBalance": previous,
            "amount": deposit.amount,
            "newBalance": balance,
        }
    }))
    .into_response())
}

fn entry(row: &MySqlRow) -> Result<Value, sqlx::Error> {
    let text = |name: &str| row.try_get::<Option<String>, _>(name);
    let at = |name: &str| row.try_get::<Option<NaiveDateTime>, _>(name).map(iso);
    Ok(json!({
        "id": text("id")?,
        "categoryId": text("categoryId")?,
        "type": text("kind")?,
        "amount": row.try_get::<i64, _>("amount")?,
        "description": text("description")?,
        "date": at("date")?,
        "reference": text("reference")?,
        "notes": text("notes")?,
        "createdBy": text("createdBy")?,
        "createdAt": at("createdAt")?,
        "updatedAt": at("updatedAt")?,
        "pppoeUserId": text("pppoe_user_id")?,
        "customerLinkedAt": at("customer_linked_at")?,
        "category": {
            "id": text("categoryId")?,
            "name": text("c_name")?,
            "type": text("c_kind")?,
            "description": text("c_description")?,
            "isActive": row.try_get::<i64, _>("c_active")? != 0,
            "createdAt": at("c_created")?,
            "updatedAt": at("c_updated")?,
        },
    }))
}

async fn read(pool: &MySqlPool, id: &str) -> Result<Value, sqlx::Error> {
    let prefix = format!("DEPOSIT-{id}");
    let transactions = sqlx::query(
        "SELECT t.id, t.categoryId, CAST(t.type AS CHAR) AS kind, CAST(t.amount AS SIGNED) AS amount, t.description,
                t.date, t.reference, t.notes, t.createdBy, t.createdAt, t.updatedAt, t.pppoe_user_id,
                t.customer_linked_at, c.name AS c_name, CAST(c.type AS CHAR) AS c_kind,
                c.description AS c_description, CAST(c.isActive AS SIGNED) AS c_active, c.createdAt AS c_created,
                c.updatedAt AS c_updated
           FROM transactions t JOIN transaction_categories c ON c.id = t.categoryId
          WHERE c.name = ? AND LEFT(t.reference, CHAR_LENGTH(?)) = ?
          ORDER BY t.createdAt DESC LIMIT 50",
    )
    .bind(CATEGORY)
    .bind(&prefix)
    .bind(&prefix)
    .fetch_all(pool)
    .await?
    .iter()
    .map(entry)
    .collect::<Result<Vec<_>, _>>()?;
    let user = sqlx::query(
        "SELECT u.id, u.username, u.name, u.phone, CAST(u.balance AS SIGNED) AS balance,
                CAST(u.autoRenewal AS SIGNED) AS renews, p.id AS plan, p.name AS plan_name,
                CAST(p.price AS SIGNED) AS price
           FROM pppoe_users u LEFT JOIN pppoe_profiles p ON p.id = u.profileId
          WHERE u.id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    let user = match user {
        None => Value::Null,
        Some(row) => {
            let profile = match row.try_get::<Option<String>, _>("plan")? {
                None => Value::Null,
                Some(plan) => json!({
                    "id": plan,
                    "name": row.try_get::<String, _>("plan_name")?,
                    "price": row.try_get::<i64, _>("price")?,
                }),
            };
            json!({
                "id": row.try_get::<String, _>("id")?,
                "username": row.try_get::<String, _>("username")?,
                "name": row.try_get::<String, _>("name")?,
                "phone": row.try_get::<String, _>("phone")?,
                "balance": row.try_get::<i64, _>("balance")?,
                "autoRenewal": row.try_get::<i64, _>("renews")? != 0,
                "profile": profile,
            })
        }
    };
    Ok(json!({ "user": user, "transactions": transactions }))
}

pub async fn history(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["customers.view"]).await?;
    Ok(Json(read(&state.pool, &id).await.map_err(failed)?))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{asked, grouped};

    #[test]
    fn the_body_is_checked_like_the_legacy_schema() {
        let ok = asked(&json!({ "amount": 5000.0, "note": "" })).map(|d| (d.amount, d.note));
        assert_eq!(ok, Ok((5000, None)));
        let errors = asked(&json!({ "amount": -1.5, "paymentMethod": null })).err();
        assert_eq!(
            errors.map(serde_json::Value::Object),
            Some(json!({
                "amount": ["Invalid input: expected int, received number"],
                "paymentMethod": ["Invalid input: expected string, received null"],
            }))
        );
        assert_eq!(grouped(-1_250_000), "-1.250.000");
    }
}

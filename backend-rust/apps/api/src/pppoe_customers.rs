//! `/api/pppoe/customers`: the people behind the PPPoE subscriptions. Messages and status codes are the legacy ones.

use std::{collections::HashSet, sync::Arc};

use axum::{
    Json,
    body::Bytes,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
};
use chrono::NaiveDateTime;
use serde_json::{Value, json};
use sqlx::{MySqlPool, QueryBuilder, Row, mysql::MySqlRow};
use uuid::Uuid;

use crate::{
    AppState,
    admin::{self, failed},
    body::{Body, text, truthy},
    collector::iso,
    collector_setoran::now_ms,
    error::ApiError,
    query::Params,
};

const INTERNAL: &str = "Internal server error";
const COLUMNS: &str =
    "c.id, c.customerId, c.name, c.phone, c.email, c.address, c.idCardNumber, c.idCardPhoto,
    c.isActive, c.areaId, c.createdAt, c.updatedAt";

fn rejected(status: StatusCode, message: impl Into<String>) -> ApiError {
    ApiError::Rejected(status, message.into())
}

fn broken() -> ApiError {
    ApiError::Failed(INTERNAL)
}

/// The row as the legacy ORM serialises it.
fn customer(row: &MySqlRow) -> Result<Value, sqlx::Error> {
    let optional = |column: &str| row.try_get::<Option<String>, _>(column);
    Ok(json!({
        "id": row.try_get::<String, _>("id")?,
        "customerId": row.try_get::<String, _>("customerId")?,
        "name": row.try_get::<String, _>("name")?,
        "phone": row.try_get::<String, _>("phone")?,
        "email": optional("email")?,
        "address": optional("address")?,
        "idCardNumber": optional("idCardNumber")?,
        "idCardPhoto": optional("idCardPhoto")?,
        "isActive": row.try_get::<bool, _>("isActive")?,
        "areaId": optional("areaId")?,
        "createdAt": iso(row.try_get("createdAt")?),
        "updatedAt": iso(row.try_get("updatedAt")?),
    }))
}

async fn find(pool: &MySqlPool, id: &str) -> Result<Option<Value>, sqlx::Error> {
    let mut query = QueryBuilder::new("SELECT ");
    query
        .push(COLUMNS)
        .push(" FROM pppoe_customers c WHERE c.id = ")
        .push_bind(id);
    query
        .build()
        .fetch_optional(pool)
        .await?
        .as_ref()
        .map(customer)
        .transpose()
}

/// One customer with their subscriptions, newest first.
async fn detail(pool: &MySqlPool, id: &str) -> Result<Option<Value>, sqlx::Error> {
    let Some(mut found) = find(pool, id).await? else {
        return Ok(None);
    };
    let rows = sqlx::query(
        "SELECT u.id, u.username, u.status, u.customer_id AS number, u.expiredAt,
                p.name AS profile, p.downloadSpeed, p.uploadSpeed
           FROM pppoe_users u JOIN pppoe_profiles p ON p.id = u.profileId
          WHERE u.pppoe_customer_id = ? ORDER BY u.createdAt DESC",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    let mut users = Vec::new();
    for row in &rows {
        users.push(json!({
            "id": row.try_get::<String, _>("id")?,
            "username": row.try_get::<String, _>("username")?,
            "status": row.try_get::<String, _>("status")?,
            "customerId": row.try_get::<Option<String>, _>("number")?,
            "expiredAt": iso(row.try_get::<Option<NaiveDateTime>, _>("expiredAt")?),
            "profile": {
                "name": row.try_get::<String, _>("profile")?,
                "downloadSpeed": row.try_get::<i32, _>("downloadSpeed")?,
                "uploadSpeed": row.try_get::<i32, _>("uploadSpeed")?,
            },
        }));
    }
    found["pppoeUsers"] = Value::Array(users);
    Ok(Some(found))
}

/// The list with area, subscriptions and how many of them are online.
async fn all(pool: &MySqlPool, params: &Params) -> Result<Vec<Value>, sqlx::Error> {
    let given = |name: &str| params.get(name).filter(|v| !v.is_empty());
    let mut query = QueryBuilder::new("SELECT ");
    query.push(COLUMNS).push(
        ", a.id AS area_id, a.name AS area_name
           FROM pppoe_customers c LEFT JOIN pppoe_areas a ON a.id = c.areaId WHERE 1 = 1",
    );
    if let Some(search) = given("search") {
        // As the legacy ORM does, `%` and `_` in the search stay wildcards.
        let pattern = format!("%{search}%");
        query.push(" AND (");
        let mut any = query.separated(" OR ");
        for column in ["c.name", "c.phone", "c.email", "c.customerId"] {
            any.push(column)
                .push_unseparated(" LIKE ")
                .push_bind_unseparated(pattern.clone());
        }
        any.push_unseparated(")");
    }
    match given("status") {
        Some("active") => {
            query.push(" AND c.isActive = 1");
        }
        Some("inactive") => {
            query.push(" AND c.isActive = 0");
        }
        _ => {}
    }
    query.push(" ORDER BY c.createdAt DESC");
    let rows = query.build().fetch_all(pool).await?;

    let subscriptions: Vec<(String, String)> = sqlx::query_as(
        "SELECT pppoe_customer_id, username FROM pppoe_users WHERE pppoe_customer_id IS NOT NULL",
    )
    .fetch_all(pool)
    .await?;
    // Exact names, as the legacy set compares them.
    let online: HashSet<String> = sqlx::query_scalar(
        "SELECT DISTINCT a.username FROM radacct a JOIN pppoe_users u ON u.username = a.username
          WHERE a.acctstoptime IS NULL AND u.pppoe_customer_id IS NOT NULL",
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect();

    let session = given("session");
    let mut list = Vec::new();
    for row in &rows {
        let mut one = customer(row)?;
        let id: String = row.try_get("id")?;
        let names: Vec<&String> = subscriptions
            .iter()
            .filter(|(owner, _)| *owner == id)
            .map(|(_, name)| name)
            .collect();
        let count = names.iter().filter(|name| online.contains(**name)).count();
        if (session == Some("online") && count == 0) || (session == Some("offline") && count > 0) {
            continue;
        }
        let status = match count {
            0 => "offline",
            n if n == names.len() => "online",
            _ => "partial",
        };
        one["_count"] = json!({ "pppoeUsers": names.len() });
        one["area"] = match row.try_get::<Option<String>, _>("area_id")? {
            Some(area) => json!({ "id": area, "name": row.try_get::<String, _>("area_name")? }),
            None => Value::Null,
        };
        one["pppoeUsers"] = names
            .iter()
            .map(|name| json!({ "username": name }))
            .collect();
        one["sessionStatus"] = json!(status);
        one["onlineCount"] = json!(count);
        list.push(one);
    }
    Ok(list)
}

pub async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    admin::require(&state, &headers, &["customers.view"]).await?;
    let internal = failed(INTERNAL);
    let params = Params::parse(raw.as_deref());
    if let Some(id) = params.non_empty("id") {
        let found = detail(&state.pool, &id)
            .await
            .map_err(&internal)?
            .ok_or_else(|| rejected(StatusCode::NOT_FOUND, "Not found"))?;
        return Ok(Json(json!({ "customer": found })));
    }
    let customers = all(&state.pool, &params).await.map_err(&internal)?;
    Ok(Json(json!({ "customers": customers })))
}

/// `value?.trim() || null`: anything that is neither text nor absent makes the legacy handler fail.
fn trimmed(body: &Body, name: &str) -> Result<Option<String>, ApiError> {
    match body.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.trim().to_owned()).filter(|s| !s.is_empty())),
        Some(_) => Err(broken()),
    }
}

/// A truthy field that must be text.
fn wanted(body: &Body, name: &str) -> Result<Option<String>, ApiError> {
    text(body, name).map_err(|_| broken())
}

/// `prefix` and eight digits.
fn number(prefix: &str) -> String {
    format!(
        "{prefix}{}",
        10_000_000 + Uuid::new_v4().as_u128() % 90_000_000
    )
}

pub(crate) async fn unused_number(
    pool: &MySqlPool,
    given: Option<String>,
) -> Result<String, sqlx::Error> {
    let prefix: Option<Option<String>> =
        sqlx::query_scalar("SELECT customerIdPrefix FROM companies LIMIT 1")
            .fetch_optional(pool)
            .await?;
    let prefix = prefix.flatten().unwrap_or_default();
    let prefix = prefix.trim();
    let mut candidate = given.unwrap_or_else(|| number(prefix));
    for _ in 0..10 {
        let taken: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pppoe_customers WHERE customerId = ?)")
                .bind(&candidate)
                .fetch_one(pool)
                .await?;
        if !taken {
            break;
        }
        candidate = number(prefix);
    }
    Ok(candidate)
}

/// Whether another customer (not `except`) has this phone number.
async fn phone_taken(pool: &MySqlPool, phone: &str, except: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pppoe_customers WHERE phone = ? AND id <> ?)")
        .bind(phone)
        .bind(except)
        .fetch_one(pool)
        .await
}

pub async fn create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    admin::require(&state, &headers, &["customers.create"]).await?;
    let internal = failed(INTERNAL);
    let body = Body::parse(&bytes).ok_or_else(broken)?;
    if !body.has("name") || !body.has("phone") {
        return Err(rejected(
            StatusCode::BAD_REQUEST,
            "Nama dan No. HP wajib diisi",
        ));
    }
    let phone = wanted(&body, "phone")?.ok_or_else(broken)?;
    if phone_taken(&state.pool, &phone, "")
        .await
        .map_err(&internal)?
    {
        return Err(rejected(StatusCode::CONFLICT, "No. HP sudah terdaftar"));
    }
    let customer_id = unused_number(&state.pool, wanted(&body, "customerId")?)
        .await
        .map_err(&internal)?;
    let name = wanted(&body, "name")?.ok_or_else(broken)?;
    let id = Uuid::new_v4().to_string();
    let now = now_ms();
    sqlx::query(
        "INSERT INTO pppoe_customers
           (id, customerId, name, phone, email, address, idCardNumber, areaId, isActive, createdAt, updatedAt)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, 1, ?, ?)",
    )
    .bind(&id)
    .bind(&customer_id)
    .bind(name.trim())
    .bind(phone.trim())
    .bind(trimmed(&body, "email")?)
    .bind(trimmed(&body, "address")?)
    .bind(trimmed(&body, "idCardNumber")?)
    .bind(wanted(&body, "areaId")?)
    .bind(now)
    .bind(now)
    .execute(&state.pool)
    .await
    .map_err(&internal)?;
    let created = find(&state.pool, &id).await.map_err(&internal)?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "success": true, "customer": created })),
    ))
}

pub async fn update(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    admin::require(&state, &headers, &["customers.edit"]).await?;
    let internal = failed(INTERNAL);
    let body = Body::parse(&bytes).ok_or_else(broken)?;
    if !body.has("id") {
        return Err(rejected(StatusCode::BAD_REQUEST, "Customer ID wajib diisi"));
    }
    let id = wanted(&body, "id")?.ok_or_else(broken)?;
    let phone = wanted(&body, "phone")?;
    if let Some(phone) = &phone
        && phone_taken(&state.pool, phone, &id)
            .await
            .map_err(&internal)?
    {
        return Err(rejected(
            StatusCode::CONFLICT,
            "No. HP sudah dipakai customer lain",
        ));
    }
    let name = wanted(&body, "name")?;
    let email = trimmed(&body, "email")?;
    let address = trimmed(&body, "address")?;
    let card = trimmed(&body, "idCardNumber")?;
    let area = match body.get("areaId") {
        None => None,
        Some(v) if !truthy(v) => Some(None),
        Some(Value::String(s)) => Some(Some(s.clone())),
        Some(_) => return Err(broken()),
    };
    let active = match body.get("isActive") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err(broken()),
    };
    if find(&state.pool, &id).await.map_err(&internal)?.is_none() {
        return Err(rejected(StatusCode::NOT_FOUND, "Customer tidak ditemukan"));
    }

    let mut query = QueryBuilder::new("UPDATE pppoe_customers SET updatedAt = ");
    query.push_bind(now_ms());
    if let Some(name) = name {
        query.push(", name = ").push_bind(name.trim().to_owned());
    }
    if let Some(phone) = phone {
        query.push(", phone = ").push_bind(phone.trim().to_owned());
    }
    query.push(", email = ").push_bind(email);
    query.push(", address = ").push_bind(address);
    query.push(", idCardNumber = ").push_bind(card);
    if let Some(area) = area {
        query.push(", areaId = ").push_bind(area);
    }
    if let Some(active) = active {
        query.push(", isActive = ").push_bind(active);
    }
    query.push(" WHERE id = ").push_bind(&id);
    query
        .build()
        .execute(&state.pool)
        .await
        .map_err(&internal)?;
    let updated = find(&state.pool, &id).await.map_err(&internal)?;
    Ok(Json(json!({ "success": true, "customer": updated })))
}

pub async fn delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    admin::require(&state, &headers, &["customers.delete"]).await?;
    let internal = failed(INTERNAL);
    let id = Params::parse(raw.as_deref())
        .non_empty("id")
        .ok_or_else(|| rejected(StatusCode::BAD_REQUEST, "Customer ID wajib diisi"))?;
    let subscriptions: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM pppoe_users WHERE pppoe_customer_id = ?")
            .bind(&id)
            .fetch_one(&state.pool)
            .await
            .map_err(&internal)?;
    if subscriptions > 0 {
        return Err(rejected(
            StatusCode::BAD_REQUEST,
            format!(
                "Customer memiliki {subscriptions} langganan PPPoE aktif. Hapus atau pindahkan langganan terlebih dahulu."
            ),
        ));
    }
    let gone = sqlx::query("DELETE FROM pppoe_customers WHERE id = ?")
        .bind(&id)
        .execute(&state.pool)
        .await
        .map_err(&internal)?;
    if gone.rows_affected() == 0 {
        return Err(rejected(StatusCode::NOT_FOUND, "Customer tidak ditemukan"));
    }
    Ok(Json(json!({ "success": true })))
}

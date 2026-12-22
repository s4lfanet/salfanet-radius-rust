//! What a customer asks of the provider: trouble tickets and a pause of the subscription.
//!
//! Not in Rust yet: the web push to the technicians' browsers when a ticket is made.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{Datelike, Utc};
use salfanet_domain::period::CompanyClock;
use salfanet_platform::time::now_utc_ms;
use serde_json::{Map, Value, json};
use sqlx::{MySqlPool, Row, mysql::MySqlRow};

use crate::{
    AppState,
    body::{Body, truthy},
    collector::iso,
    collector_ont::clip80,
    collector_pay::{text, when},
    customer_auth::{float, session_customer},
    customer_reads::{Reply, Says, filled},
    js_date::parse_js_date,
    push::{Audience, Message, notify_admins, send},
    push_token::js_trim,
    query::Params,
};

fn reply(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

/// Here any bad token is a plain "Unauthorized".
async fn customer_id(state: &AppState, headers: &HeaderMap) -> Result<String, Response> {
    let says = Says::Message;
    session_customer(&state.pool, headers)
        .await
        .map_err(says.sql())?
        .map_err(|_| says.refuse(StatusCode::UNAUTHORIZED, "Unauthorized"))
}

// ------------------------------------------------------------------ tickets

fn ticket_failed(message: &'static str) -> impl Fn(sqlx::Error) -> Response {
    move |error| {
        tracing::error!(%error, "customer ticket query failed");
        reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": message }),
        )
    }
}

async fn contact(pool: &MySqlPool, id: &str) -> Result<Option<MySqlRow>, sqlx::Error> {
    sqlx::query("SELECT name, phone, email FROM pppoe_users WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// Every column of `tickets`, in the order of the legacy model.
fn ticket_json(row: &MySqlRow) -> Map<String, Value> {
    let mut out = Map::new();
    for name in [
        "id",
        "ticketNumber",
        "customerId",
        "customerName",
        "customerEmail",
        "customerPhone",
        "subject",
        "description",
        "categoryId",
        "priority",
        "status",
        "assignedToId",
        "assignedToType",
        "createdAt",
        "updatedAt",
        "closedAt",
        "resolvedAt",
        "lastResponseAt",
        "estimatedRepair",
        "latitude",
        "longitude",
        "locationTag",
        "attachments",
        "areaId",
        "areaName",
        "targetTechnicianIds",
    ] {
        let value = match name {
            "createdAt" | "updatedAt" | "closedAt" | "resolvedAt" | "lastResponseAt" => {
                iso(when(row, name))
            }
            "latitude" | "longitude" => float(row, name),
            _ => json!(text(row, name)),
        };
        out.insert(name.to_owned(), value);
    }
    out
}

/// `GET /api/customer/tickets`: by account, and by phone number for tickets from before the two were linked.
pub async fn tickets(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Reply {
    let fail = ticket_failed("Failed to fetch tickets");
    let id = customer_id(&state, &headers).await?;
    let Some(user) = contact(&state.pool, &id).await.map_err(&fail)? else {
        return Err(Says::Message.refuse(StatusCode::NOT_FOUND, "User not found"));
    };
    let phone = filled(&user, "phone");
    let rows = sqlx::query(
        "SELECT t.*, c.id AS category_id, c.name AS category_name, c.description AS category_description,
                c.color AS category_color,
                (SELECT COUNT(*) FROM ticket_messages m WHERE m.ticketId = t.id AND m.isInternal = 0) AS replies
           FROM tickets t LEFT JOIN ticket_categories c ON c.id = t.categoryId
          WHERE t.customerId = ? OR (? IS NOT NULL AND t.customerId IS NULL AND t.customerPhone = ?)
          ORDER BY t.createdAt DESC",
    )
    .bind(&id)
    .bind(&phone)
    .bind(&phone)
    .fetch_all(&state.pool)
    .await
    .map_err(&fail)?;
    let list: Vec<Value> = rows
        .iter()
        .map(|row| {
            let mut ticket = ticket_json(row);
            let category = text(row, "category_id").map(|id| {
                json!({
                    "id": id,
                    "name": text(row, "category_name"),
                    "description": text(row, "category_description"),
                    "color": text(row, "category_color"),
                })
            });
            ticket.insert("category".to_owned(), json!(category));
            let replies: i64 = row.try_get("replies").unwrap_or(0);
            ticket.insert("_count".to_owned(), json!({ "messages": replies }));
            Value::Object(ticket)
        })
        .collect();
    Ok(reply(StatusCode::OK, json!(list)))
}

/// `value ? parseFloat(value) : null`; what is not a number is stored as null.
fn coordinate(value: Option<&Value>) -> Option<f64> {
    match value.filter(|v| truthy(v))? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => parse_float(s),
        _ => None,
    }
}

/// JavaScript `parseFloat`: the longest decimal number at the start.
fn parse_float(text: &str) -> Option<f64> {
    let text = js_trim(text);
    let bytes = text.as_bytes();
    let digits = |mut at: usize| {
        while bytes.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
        at
    };
    let sign = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    let whole = digits(sign);
    let mut end = whole;
    let mut count = whole - sign;
    if bytes.get(whole) == Some(&b'.') {
        let fraction = digits(whole + 1);
        count += fraction - whole - 1;
        end = fraction;
    }
    if count == 0 {
        return None;
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let start = end + 1 + usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
        let exponent = digits(start);
        if exponent > start {
            end = exponent;
        }
    }
    text[..end].parse().ok()
}

/// `TKT` + year + month + four random digits, not in use yet if ten tries find one.
async fn ticket_number(pool: &MySqlPool, clock: &CompanyClock) -> Result<String, sqlx::Error> {
    let today = clock.today(Utc::now());
    let make = || {
        let random = uuid::Uuid::new_v4().as_u128() % 10_000;
        format!(
            "TKT{:02}{:02}{random:04}",
            today.year().rem_euclid(100),
            today.month()
        )
    };
    let mut number = make();
    for _ in 0..10 {
        let used: Option<i32> = sqlx::query_scalar("SELECT 1 FROM tickets WHERE ticketNumber = ?")
            .bind(&number)
            .fetch_optional(pool)
            .await?;
        if used.is_none() {
            break;
        }
        number = make();
    }
    Ok(number)
}

/// `POST /api/customer/tickets`
pub async fn create_ticket(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Reply {
    let fail = ticket_failed("Failed to create ticket");
    let refused = || {
        reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": "Failed to create ticket" }),
        )
    };
    let user_id = customer_id(&state, &headers).await?;
    let Some(user) = contact(&state.pool, &user_id).await.map_err(&fail)? else {
        return Err(Says::Message.refuse(StatusCode::NOT_FOUND, "User not found"));
    };
    let body = Body::parse(&bytes).ok_or_else(refused)?;
    if !body.has("subject") || !body.has("description") {
        return Err(reply(
            StatusCode::BAD_REQUEST,
            json!({ "error": "Subject and description are required" }),
        ));
    }
    // A truthy value that is not a string is refused by the legacy database layer.
    let string = |name: &str| match body.get(name).filter(|v| truthy(v)) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(refused()),
    };
    let subject = string("subject")?.unwrap_or_default();
    let description = string("description")?;
    let category = string("categoryId")?;
    let priority = string("priority")?.unwrap_or_else(|| "MEDIUM".to_owned());
    let location = string("locationTag")?;
    let attachments = match body.get("attachments") {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Array(list)) if !list.is_empty() => Some(json!(list).to_string()),
        _ => None,
    };

    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(&fail)?;
    let number = ticket_number(&state.pool, &clock).await.map_err(&fail)?;
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_utc_ms();
    let name = filled(&user, "name");
    sqlx::query(
        "INSERT INTO tickets (id, ticketNumber, customerId, customerName, customerEmail, customerPhone, subject,
                              description, categoryId, priority, status, latitude, longitude, locationTag, attachments,
                              createdAt, updatedAt)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'OPEN', ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&number)
    .bind(&user_id)
    .bind(name.as_deref().unwrap_or("Customer"))
    .bind(text(&user, "email").unwrap_or_default())
    .bind(text(&user, "phone").unwrap_or_default())
    .bind(&subject)
    .bind(description)
    .bind(category)
    .bind(priority)
    .bind(coordinate(body.get("latitude")))
    .bind(coordinate(body.get("longitude")))
    .bind(location)
    .bind(attachments)
    .bind(now)
    .bind(now)
    .execute(&state.pool)
    .await
    .map_err(&fail)?;

    notify_admins(
        &state,
        "new_ticket",
        "Tiket Baru dari Pelanggan",
        &format!(
            "{} membuat tiket: \"{subject}\" (#{number})",
            name.as_deref().unwrap_or("Pelanggan")
        ),
        &format!("/admin/tickets/{id}"),
    )
    .await;
    send(
        &state,
        Audience::AllTechnicians,
        Message {
            title: "🎫 Tiket Baru dari Pelanggan".to_owned(),
            body: format!(
                "{}: \"{subject}\" (#{number})",
                name.as_deref().unwrap_or("Pelanggan")
            ),
            url: Some("/technician/tickets".to_owned()),
            tag: Some("new-ticket".to_owned()),
            data: Vec::new(),
        },
    );

    let row = sqlx::query(
        "SELECT t.*, c.id AS category_id, c.name AS category_name, c.description AS category_description,
                c.color AS category_color, c.isActive AS category_active, c.createdAt AS category_created,
                c.updatedAt AS category_updated
           FROM tickets t LEFT JOIN ticket_categories c ON c.id = t.categoryId WHERE t.id = ?",
    )
    .bind(&id)
    .fetch_one(&state.pool)
    .await
    .map_err(&fail)?;
    let mut ticket = ticket_json(&row);
    let category = text(&row, "category_id").map(|id| {
        json!({
            "id": id,
            "name": text(&row, "category_name"),
            "description": text(&row, "category_description"),
            "color": text(&row, "category_color"),
            "isActive": row.try_get::<bool, _>("category_active").unwrap_or(false),
            "createdAt": iso(when(&row, "category_created")),
            "updatedAt": iso(when(&row, "category_updated")),
        })
    });
    ticket.insert("category".to_owned(), json!(category));
    Ok(reply(StatusCode::CREATED, Value::Object(ticket)))
}

// ------------------------------------------------------- pause of the subscription

fn suspension_json(row: &MySqlRow) -> Value {
    json!({
        "id": text(row, "id"),
        "userId": text(row, "userId"),
        "status": text(row, "status"),
        "reason": text(row, "reason"),
        "startDate": iso(when(row, "startDate")),
        "endDate": iso(when(row, "endDate")),
        "adminNotes": text(row, "adminNotes"),
        "requestedAt": iso(when(row, "requestedAt")),
        "approvedAt": iso(when(row, "approvedAt")),
        "approvedBy": text(row, "approvedBy"),
        "updatedAt": iso(when(row, "updatedAt")),
    })
}

const SUSPENSION: &str =
    "SELECT id, userId, status, reason, startDate, endDate, adminNotes, requestedAt, approvedAt,
        approvedBy, updatedAt FROM suspend_requests WHERE id = ?";

/// `GET /api/customer/suspend-request`: the latest one, or null.
pub async fn suspension(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Reply {
    let user = customer_id(&state, &headers).await?;
    let latest = sqlx::query(
        "SELECT id, userId, status, reason, startDate, endDate, adminNotes, requestedAt, approvedAt, approvedBy,
                updatedAt FROM suspend_requests WHERE userId = ? ORDER BY requestedAt DESC LIMIT 1",
    )
    .bind(&user)
    .fetch_optional(&state.pool)
    .await
    .map_err(Says::Message.sql())?;
    Ok(reply(
        StatusCode::OK,
        json!({ "success": true, "data": latest.as_ref().map(suspension_json) }),
    ))
}

/// `POST /api/customer/suspend-request`: `{ startDate, endDate, reason? }`
pub async fn request_suspension(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Reply {
    const MOST_DAYS: i64 = 90;
    let says = Says::Message;
    let bad = |message: &str| says.refuse(StatusCode::BAD_REQUEST, message);
    // The legacy route shows the thrown error's own text.
    let failed = || says.refuse(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error");
    let fail = |error: sqlx::Error| {
        tracing::error!(%error, "suspend request query failed");
        failed()
    };
    let user = customer_id(&state, &headers).await?;
    let body = Body::parse(&bytes).ok_or_else(failed)?;
    let (Some(start), Some(end)) = (
        body.get("startDate").filter(|v| truthy(v)),
        body.get("endDate").filter(|v| truthy(v)),
    ) else {
        return Err(bad("startDate dan endDate wajib diisi"));
    };
    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(fail)?;
    let (Some(start), Some(end)) = (
        parse_js_date(start, clock.offset()),
        parse_js_date(end, clock.offset()),
    ) else {
        return Err(bad("Format tanggal tidak valid"));
    };
    if start < Utc::now() {
        return Err(bad("Tanggal mulai tidak boleh di masa lalu"));
    }
    if end <= start {
        return Err(bad("Tanggal selesai harus setelah tanggal mulai"));
    }
    if (end - start).num_milliseconds() > MOST_DAYS * 86_400_000 {
        return Err(bad("Maksimum suspend 90 hari"));
    }
    let open: Option<String> = sqlx::query_scalar(
        "SELECT status FROM suspend_requests WHERE userId = ? AND status IN ('PENDING', 'APPROVED') LIMIT 1",
    )
    .bind(&user)
    .fetch_optional(&state.pool)
    .await
    .map_err(fail)?;
    if let Some(status) = open {
        return Err(says.refuse(
            StatusCode::CONFLICT,
            if status == "PENDING" {
                "Anda sudah memiliki permintaan suspend yang menunggu persetujuan"
            } else {
                "Anda sudah memiliki suspend yang disetujui"
            },
        ));
    }
    // `reason?.trim() || null`: a value that has no trim() throws.
    let reason = match body.get("reason") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(js_trim(s)).filter(|s| !s.is_empty()),
        Some(_) => return Err(failed()),
    };
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_utc_ms();
    sqlx::query(
        "INSERT INTO suspend_requests (id, userId, reason, startDate, endDate, status, requestedAt, updatedAt)
         VALUES (?, ?, ?, ?, ?, 'PENDING', ?, ?)",
    )
    .bind(&id)
    .bind(&user)
    .bind(reason)
    .bind(start.naive_utc())
    .bind(end.naive_utc())
    .bind(now)
    .bind(now)
    .execute(&state.pool)
    .await
    .map_err(fail)?;

    let who = sqlx::query("SELECT name, username FROM pppoe_users WHERE id = ?")
        .bind(&user)
        .fetch_optional(&state.pool)
        .await
        .map_err(fail)?;
    let name = who
        .and_then(|row| filled(&row, "name").or_else(|| filled(&row, "username")))
        .unwrap_or_else(|| "Pelanggan".to_owned());
    let why = reason.map_or_else(String::new, |r| format!(": {}", clip80(r)));
    notify_admins(
        &state,
        "suspend_request",
        "Permintaan Suspend Baru",
        &format!("{name} meminta cuti langganan{why}"),
        "/admin/suspend-requests",
    )
    .await;
    let row = sqlx::query(SUSPENSION)
        .bind(&id)
        .fetch_one(&state.pool)
        .await
        .map_err(fail)?;
    Ok(reply(
        StatusCode::CREATED,
        json!({ "success": true, "data": suspension_json(&row) }),
    ))
}

/// `DELETE /api/customer/suspend-request?id=`: only while it is pending.
pub async fn cancel_suspension(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Reply {
    const ONLY_PENDING: &str = "Hanya permintaan PENDING yang bisa dibatalkan";
    let says = Says::Message;
    let user = customer_id(&state, &headers).await?;
    let Some(id) = Params::parse(raw.as_deref()).non_empty("id") else {
        return Err(says.refuse(StatusCode::BAD_REQUEST, "ID diperlukan"));
    };
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM suspend_requests WHERE id = ? AND userId = ?")
            .bind(&id)
            .bind(&user)
            .fetch_optional(&state.pool)
            .await
            .map_err(says.sql())?;
    match status.as_deref() {
        None => {
            return Err(says.refuse(StatusCode::NOT_FOUND, "Permintaan tidak ditemukan"));
        }
        Some("PENDING") => {}
        Some(_) => return Err(says.refuse(StatusCode::BAD_REQUEST, ONLY_PENDING)),
    }
    // Still pending in the same statement, so an approval at the same moment is not undone.
    let cancelled = sqlx::query(
        "UPDATE suspend_requests SET status = 'CANCELLED', updatedAt = ?
          WHERE id = ? AND userId = ? AND status = 'PENDING'",
    )
    .bind(now_utc_ms())
    .bind(&id)
    .bind(&user)
    .execute(&state.pool)
    .await
    .map_err(says.sql())?;
    if cancelled.rows_affected() == 0 {
        return Err(says.refuse(StatusCode::BAD_REQUEST, ONLY_PENDING));
    }
    Ok(reply(
        StatusCode::OK,
        json!({ "success": true, "message": "Permintaan suspend dibatalkan" }),
    ))
}

#[cfg(test)]
mod tests {
    use super::parse_float;

    #[test]
    fn floats_are_read_like_javascript() {
        for (text, value) in [
            (" -6.25abc", Some(-6.25)),
            ("106", Some(106.0)),
            (".5", Some(0.5)),
            ("5.", Some(5.0)),
            ("1e2x", Some(100.0)),
            ("1e", Some(1.0)),
            ("+3", Some(3.0)),
            ("abc", None),
            (".", None),
            ("-", None),
            ("", None),
        ] {
            assert_eq!(parse_float(text), value, "{text}");
        }
    }
}

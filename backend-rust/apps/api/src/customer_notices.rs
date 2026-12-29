//! `/api/customer/notifications`: the bell of the customer app. The events are made up on each request from bills,
//! manual payments, tickets and stored pushes; only which ones were read is kept.

use std::{collections::HashSet, sync::Arc};

use axum::{
    Json,
    body::Bytes,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use chrono::{Duration, NaiveDateTime, Utc};
use salfanet_domain::period::CompanyClock;
use salfanet_platform::time::now_utc_ms;
use serde_json::{Value, json};
use sqlx::{MySql, QueryBuilder};

use crate::{
    AppState,
    body::{Body, truthy},
    collector::iso,
    collector_pay::{text, when},
    collector_users::thousands,
    customer_reads::{Reply, Says, int, known_customer, ok},
    js_date::parse_js_date,
    push_token::js_trim,
    query::Params,
};

struct Event {
    id: String,
    kind: &'static str,
    title: String,
    message: String,
    at: NaiveDateTime,
}

/// `Intl.NumberFormat('id-ID', { currency: 'IDR' })`: a no-break space after the sign.
pub(crate) fn rupiah(amount: i64) -> String {
    let sign = if amount < 0 { "-" } else { "" };
    format!("{sign}Rp\u{a0}{}", thousands(amount.abs()))
}

/// The new plan's name when `additionalFees` says the bill was for a change of plan.
fn new_plan(fees: Option<String>) -> Option<String> {
    let fees: Value = serde_json::from_str(&fees?).ok()?;
    let metadata = &fees["items"][0]["metadata"];
    if metadata["type"] != "package_change" && metadata["type"] != "package_upgrade" {
        return None;
    }
    Some(match &metadata["newPackageName"] {
        Value::String(name) => name.clone(),
        other if truthy(other) => other.to_string(),
        _ => String::new(),
    })
}

/// Without the emoji and signs in front; the whole title when nothing else is in it.
fn plain_title(title: &str) -> String {
    let plain = js_trim(title.trim_start_matches(|c: char| !c.is_alphanumeric()));
    if plain.is_empty() { title } else { plain }.to_owned()
}

/// Pushes about things the other parts of the list already show.
fn is_repeated(title: &str, url: Option<&str>) -> bool {
    let title = title.to_lowercase();
    [
        "pembayaran berhasil",
        "pembayaran ditolak",
        "tiket diselesaikan",
        "tiket ditutup",
        "balasan baru di tiket",
    ]
    .iter()
    .any(|t| title.contains(t))
        || url.is_some_and(|u| u.contains("/tickets"))
}

/// `GET /api/customer/notifications?since=`: thirty days when no time is given.
pub async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Reply {
    let says = Says::Error;
    let user = known_customer(&state, &headers).await?;
    let user = text(&user, "id").unwrap_or_default();
    let since = match Params::parse(raw.as_deref()).non_empty("since") {
        None => now_utc_ms() - Duration::days(30),
        Some(given) => {
            let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
                .await
                .map_err(says.sql())?;
            // An unreadable date fails the legacy query.
            parse_js_date(&json!(given), clock.offset())
                .ok_or_else(|| says.failed())?
                .naive_utc()
        }
    };
    let pool = &state.pool;
    let mut events: Vec<Event> = Vec::new();

    let paid = sqlx::query(
        "SELECT id, invoiceNumber, amount, paidAt, CAST(additionalFees AS CHAR) AS fees FROM invoices
          WHERE userId = ? AND status = 'PAID' AND paidAt >= ? ORDER BY paidAt DESC LIMIT 10",
    )
    .bind(&user)
    .bind(since)
    .fetch_all(pool)
    .await
    .map_err(says.sql())?;
    let mut paid_numbers = HashSet::new();
    for row in &paid {
        let (id, number) = (
            text(row, "id").unwrap_or_default(),
            text(row, "invoiceNumber").unwrap_or_default(),
        );
        let amount = rupiah(int(row, "amount"));
        let at = when(row, "paidAt").unwrap_or_else(now_utc_ms);
        events.push(match new_plan(text(row, "fees")) {
            Some(plan) => Event {
                id: format!("pkg-{id}"),
                kind: "package_changed",
                title: "Paket Berhasil Diperbarui!".to_owned(),
                message: format!("Paket internet Anda telah berubah ke {plan}. Invoice {number} sebesar {amount} telah dikonfirmasi."),
                at,
            },
            None => Event {
                id: format!("paid-{id}"),
                kind: "payment_success",
                title: "Pembayaran Berhasil".to_owned(),
                message: format!("Invoice {number} sebesar {amount} telah dikonfirmasi."),
                at,
            },
        });
        paid_numbers.insert(number);
    }

    for status in ["REJECTED", "APPROVED"] {
        let rows = sqlx::query(
            "SELECT m.id, m.rejectionReason, m.approvedAt, i.invoiceNumber, i.amount
               FROM manual_payments m JOIN invoices i ON i.id = m.invoiceId
              WHERE m.userId = ? AND m.status = ? AND m.approvedAt >= ? ORDER BY m.approvedAt DESC LIMIT 10",
        )
        .bind(&user)
        .bind(status)
        .bind(since)
        .fetch_all(pool)
        .await
        .map_err(says.sql())?;
        for row in &rows {
            let (id, number) = (
                text(row, "id").unwrap_or_default(),
                text(row, "invoiceNumber").unwrap_or_default(),
            );
            let at = when(row, "approvedAt").unwrap_or_else(now_utc_ms);
            if status == "REJECTED" {
                let reason = text(row, "rejectionReason")
                    .filter(|r| !r.is_empty())
                    .unwrap_or_else(|| "-".to_owned());
                events.push(Event {
                    id: format!("rejected-{id}"),
                    kind: "payment_rejected",
                    title: "Pembayaran Ditolak".to_owned(),
                    message: format!("Pembayaran untuk invoice {number} ditolak. Alasan: {reason}"),
                    at,
                });
            } else if !paid_numbers.contains(&number) {
                events.push(Event {
                    id: format!("approved-{id}"),
                    kind: "payment_success",
                    title: "Pembayaran Disetujui".to_owned(),
                    message: format!(
                        "Pembayaran manual untuk invoice {number} sebesar {} telah disetujui.",
                        rupiah(int(row, "amount"))
                    ),
                    at,
                });
            }
        }
    }

    let replies = sqlx::query(
        "SELECT m.id, m.senderName, m.createdAt, t.ticketNumber, t.subject
           FROM ticket_messages m JOIN tickets t ON t.id = m.ticketId
          WHERE m.senderType IN ('ADMIN', 'TECHNICIAN', 'STAFF') AND m.isInternal = 0 AND m.createdAt >= ?
            AND t.customerId = ? ORDER BY m.createdAt DESC LIMIT 10",
    )
    .bind(since)
    .bind(&user)
    .fetch_all(pool)
    .await
    .map_err(says.sql())?;
    for row in &replies {
        let field = |name: &str| text(row, name).unwrap_or_default();
        events.push(Event {
            id: format!("reply-{}", field("id")),
            kind: "ticket_reply",
            title: "Balasan Tiket".to_owned(),
            message: format!(
                "Ada balasan baru dari {} pada tiket #{}: \"{}\"",
                field("senderName"),
                field("ticketNumber"),
                field("subject")
            ),
            at: when(row, "createdAt").unwrap_or_else(now_utc_ms),
        });
    }

    let closed = sqlx::query(
        "SELECT id, ticketNumber, subject, status, resolvedAt FROM tickets
          WHERE customerId = ? AND status IN ('RESOLVED', 'CLOSED') AND resolvedAt >= ?
          ORDER BY resolvedAt DESC LIMIT 10",
    )
    .bind(&user)
    .bind(since)
    .fetch_all(pool)
    .await
    .map_err(says.sql())?;
    for row in &closed {
        let field = |name: &str| text(row, name).unwrap_or_default();
        let (title, word) = if field("status") == "RESOLVED" {
            ("Tiket Diselesaikan", "diselesaikan")
        } else {
            ("Tiket Ditutup", "ditutup")
        };
        events.push(Event {
            id: format!("ticket-status-{}", field("id")),
            kind: "ticket_resolved",
            title: title.to_owned(),
            message: format!(
                "Tiket #{} \"{}\" telah {word}.",
                field("ticketNumber"),
                field("subject")
            ),
            at: when(row, "resolvedAt").unwrap_or_else(now_utc_ms),
        });
    }

    let notices = sqlx::query(
        "SELECT id, title, body, url, createdAt FROM customer_app_notices
          WHERE userId = ? AND createdAt >= ? ORDER BY createdAt DESC LIMIT 30",
    )
    .bind(&user)
    .bind(since)
    .fetch_all(pool)
    .await
    .map_err(says.sql())?;
    for row in &notices {
        let title = text(row, "title").unwrap_or_default();
        if is_repeated(&title, text(row, "url").as_deref()) {
            continue;
        }
        events.push(Event {
            id: format!("notice-{}", text(row, "id").unwrap_or_default()),
            kind: if title.to_lowercase().contains("ganti paket") {
                "package_invoice"
            } else {
                "notice"
            },
            title: plain_title(&title),
            message: text(row, "body").unwrap_or_default(),
            at: when(row, "createdAt").unwrap_or_else(now_utc_ms),
        });
    }

    // Stable, like JavaScript's sort: events of the same instant keep the order above.
    events.sort_by_key(|e| std::cmp::Reverse(e.at));

    let mut read: HashSet<String> = HashSet::new();
    if !events.is_empty() {
        let mut query = QueryBuilder::<MySql>::new(
            "SELECT eventKey FROM customer_notification_reads WHERE userId = ",
        );
        query.push_bind(&user).push(" AND eventKey IN (");
        let mut keys = query.separated(", ");
        for event in &events {
            keys.push_bind(event.id.clone());
        }
        query.push(")");
        let keys: Vec<String> = query
            .build_query_scalar()
            .fetch_all(pool)
            .await
            .map_err(says.sql())?;
        read.extend(keys);
    }
    let unread = events.iter().filter(|e| !read.contains(&e.id)).count();
    let events: Vec<Value> = events
        .iter()
        .map(|e| {
            json!({
                "id": e.id, "type": e.kind, "title": e.title, "message": e.message, "timestamp": iso(Some(e.at)),
                "isRead": read.contains(&e.id),
            })
        })
        .collect();
    ok(json!({ "success": true, "events": events, "unreadCount": unread }))
}

/// `PATCH /api/customer/notifications`: `{ eventKeys: [...] }`, all or none.
pub async fn mark_read(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Reply {
    let says = Says::Error;
    let user = known_customer(&state, &headers).await?;
    let user = text(&user, "id").unwrap_or_default();
    let body = Body::parse(&bytes).ok_or_else(|| says.failed())?;
    let Some(keys) = body
        .get("eventKeys")
        .and_then(Value::as_array)
        .filter(|k| !k.is_empty())
    else {
        return Err(says.refuse(StatusCode::BAD_REQUEST, "eventKeys required"));
    };
    let keys: Vec<&str> = keys
        .iter()
        .map(Value::as_str)
        .collect::<Option<_>>()
        .ok_or_else(|| says.failed())?;
    let now = Utc::now().naive_utc();
    let mut tx = state.pool.begin().await.map_err(says.sql())?;
    for key in &keys {
        sqlx::query(
            "INSERT INTO customer_notification_reads (id, userId, eventKey, readAt) VALUES (?, ?, ?, ?)
             ON DUPLICATE KEY UPDATE readAt = ?",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(&user)
        .bind(key)
        .bind(now)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(says.sql())?;
    }
    tx.commit().await.map_err(says.sql())?;
    Ok(Json(json!({ "success": true, "marked": keys.len() })).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_and_amounts() {
        assert_eq!(plain_title("📢 Info: libur"), "Info: libur");
        assert_eq!(plain_title("🎉🎉"), "🎉🎉");
        assert_eq!(rupiah(1_250_000), "Rp\u{a0}1.250.000");
        assert_eq!(rupiah(-5), "-Rp\u{a0}5");
        assert!(is_repeated("✅ PEMBAYARAN berhasil", None));
        assert!(is_repeated("x", Some("/customer/tickets/1")));
        assert!(!is_repeated("Tagihan baru", None));
    }
}

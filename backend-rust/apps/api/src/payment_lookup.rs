//! What the pay pages look up, without a sign-in: `GET /api/payment/check-order` and
//! `GET /api/payment/duitku-methods`.

use std::sync::Arc;

use axum::{
    Json,
    extract::{RawQuery, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Duration};
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row, mysql::MySqlRow};

use crate::{
    AppState,
    collector::iso,
    collector_pay::{text, when},
    collector_setoran::now_ms,
    query::Params,
};

fn reply(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

/// The bill number inside an order id: without the random tail and the time a payment link adds.
fn invoice_number(order: &str) -> String {
    let mut rest = order;
    if let Some((head, tail)) = rest.rsplit_once('-')
        && tail.len() == 8
        && tail.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        rest = head;
    }
    if let Some((head, tail)) = rest.rsplit_once('-')
        && tail.len() >= 10
        && tail.bytes().all(|b| b.is_ascii_digit())
    {
        return head.to_owned();
    }
    if rest.starts_with("TOPUP-") {
        return rest.split('-').take(3).collect::<Vec<_>>().join("-");
    }
    rest.to_owned()
}

pub async fn check_order(State(state): State<Arc<AppState>>, RawQuery(raw): RawQuery) -> Response {
    let Some(order) = Params::parse(raw.as_deref()).non_empty("orderId") else {
        return reply(
            StatusCode::BAD_REQUEST,
            json!({ "error": "orderId is required" }),
        );
    };
    match found(&state.pool, &order).await {
        Ok(Some(body)) => reply(StatusCode::OK, body),
        Ok(None) => reply(StatusCode::NOT_FOUND, json!({ "error": "Order not found" })),
        Err(error) => {
            tracing::error!(%error, "order status not read");
            reply(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({ "error": "Failed to check order status" }),
            )
        }
    }
}

const DEPOSIT: &str =
    "SELECT d.id, d.amount, d.status, d.paidAt, a.name, CAST(a.balance AS SIGNED) AS balance
   FROM agent_deposits d JOIN agents a ON a.id = d.agentId WHERE d.id = ?";

macro_rules! bill {
    ($filter:literal) => {
        concat!(
            "SELECT i.id, i.invoiceNumber, i.amount, CAST(i.status AS CHAR) AS status, i.paidAt, i.dueDate,
                    i.paymentToken, i.paymentLink, i.customerName, i.customerPhone, i.customerUsername,
                    CAST(i.invoiceType AS CHAR) AS kind, u.id AS user_id, u.name, u.phone, u.username, u.expiredAt
               FROM invoices i LEFT JOIN pppoe_users u ON u.id = i.userId WHERE ",
            $filter
        )
    };
}

async fn found(pool: &MySqlPool, order: &str) -> Result<Option<Value>, sqlx::Error> {
    if let Some(row) = sqlx::query(DEPOSIT)
        .bind(order)
        .fetch_optional(pool)
        .await?
    {
        let status: String = row.try_get("status")?;
        let shown = match status.as_str() {
            "PAID" => "settlement",
            "FAILED" => "cancel",
            _ => "pending",
        };
        return Ok(Some(json!({
            "success": true,
            "type": "agent_deposit",
            "status": shown,
            "deposit": {
                "id": row.try_get::<String, _>("id")?,
                "amount": row.try_get::<i64, _>("amount")?,
                "status": status,
                "paidAt": iso(when(&row, "paidAt")),
                "agentName": row.try_get::<String, _>("name")?,
                "newBalance": row.try_get::<i64, _>("balance")?,
            },
        })));
    }

    let mut invoice = sqlx::query(bill!("i.invoiceNumber = ? LIMIT 1"))
        .bind(invoice_number(order))
        .fetch_optional(pool)
        .await?;
    // Order ids of old top-ups carry only the time the bill was made.
    if invoice.is_none()
        && let Some(at) = order
            .strip_prefix("TOPUP-TEMP-")
            .and_then(|rest| {
                let digits = rest
                    .find(|c: char| !c.is_ascii_digit())
                    .unwrap_or(rest.len());
                rest[..digits].parse::<i64>().ok()
            })
            .and_then(DateTime::from_timestamp_millis)
    {
        invoice = sqlx::query(bill!(
            "i.invoiceType = 'TOPUP' AND i.createdAt >= ? ORDER BY i.createdAt DESC LIMIT 1"
        ))
        .bind(at.naive_utc() - Duration::minutes(5))
        .fetch_optional(pool)
        .await?;
    }
    if let Some(row) = invoice {
        return Ok(Some(bill_of(&row)?));
    }

    // Only the gateway's own word, when nothing else knows the order.
    let logged: Option<String> = sqlx::query_scalar(
        "SELECT status FROM webhook_logs WHERE orderId = ? ORDER BY createdAt DESC LIMIT 1",
    )
    .bind(order)
    .fetch_optional(pool)
    .await?;
    Ok(logged.map(
        |status| json!({ "success": true, "type": "unknown", "status": status, "orderId": order }),
    ))
}

fn bill_of(row: &MySqlRow) -> Result<Value, sqlx::Error> {
    let status = text(row, "status").unwrap_or_default();
    let shown = match status.as_str() {
        "PAID" => "settlement",
        "CANCELLED" | "OVERDUE" => "cancel",
        _ => "pending",
    };
    let known = text(row, "user_id").is_some();
    // The customer's own, else what the bill was made with.
    let either = |own: &str, billed: &str| {
        text(row, own)
            .filter(|v| !v.is_empty())
            .or_else(|| text(row, billed))
    };
    let user = if known {
        json!({
            "name": text(row, "name"),
            "phone": text(row, "phone"),
            "username": text(row, "username"),
            "expiredAt": iso(when(row, "expiredAt")),
        })
    } else {
        Value::Null
    };
    Ok(json!({
        "success": true,
        "type": if text(row, "kind").as_deref() == Some("TOPUP") { "topup" } else { "invoice" },
        "status": shown,
        "invoice": {
            "id": row.try_get::<String, _>("id")?,
            "invoiceNumber": row.try_get::<String, _>("invoiceNumber")?,
            "amount": row.try_get::<i64, _>("amount")?,
            "status": status,
            "paidAt": iso(when(row, "paidAt")),
            "dueDate": iso(when(row, "dueDate")),
            "paymentToken": text(row, "paymentToken"),
            "paymentLink": text(row, "paymentLink"),
            "customerName": either("name", "customerName"),
            "customerPhone": either("phone", "customerPhone"),
            "customerUsername": either("username", "customerUsername"),
            "user": user,
        },
    }))
}

/// Offered when Duitku does not list its channels: code, name, group, least amount.
const DEFAULTS: [(&str, &str, &str, i64); 8] = [
    ("SP", "ShopeePay (QRIS)", "qris", 100),
    ("OV", "OVO", "ewallet", 100),
    ("BC", "BCA Virtual Account", "va", 10_000),
    ("M2", "Mandiri Virtual Account", "va", 10_000),
    ("I1", "BNI Virtual Account", "va", 10_000),
    ("B1", "CIMB VA", "va", 10_000),
    ("BV", "BSI Virtual Account", "va", 10_000),
    ("A1", "ATM Bersama", "va", 10_000),
];

/// `amount` `None` is the legacy `NaN`, which no channel accepts.
fn defaults(amount: Option<i64>) -> Value {
    let methods: Vec<Value> = DEFAULTS
        .iter()
        .filter(|(.., least)| amount.is_some_and(|a| a >= *least))
        .map(|(code, name, group, _)| json!({ "code": code, "name": name, "group": group }))
        .collect();
    json!({ "methods": methods })
}

fn group(code: &str) -> &'static str {
    match code {
        "SP" | "NQ" | "QRIS" => "qris",
        "OV" | "LK" | "SA" | "SL" | "DA" | "AT" => "ewallet",
        "FT" | "IR" | "CE" => "retail",
        "BC" | "BV" | "M2" | "I1" | "B1" | "A1" | "BT" | "VA" | "DK" => "va",
        _ => "other",
    }
}

/// One channel as Duitku lists it.
fn method(listed: &Value) -> Value {
    let mut method = serde_json::Map::new();
    if let Some(code) = listed.get("paymentMethod") {
        method.insert("code".to_owned(), code.clone());
    }
    if let Some(name) = listed.get("paymentName") {
        method.insert("name".to_owned(), name.clone());
    }
    let fee = match listed.get("totalFee") {
        None | Some(Value::Null | Value::Bool(false)) => json!(0),
        Some(Value::String(fee)) if fee.is_empty() => json!(0),
        Some(fee) => fee.clone(),
    };
    method.insert("fee".to_owned(), fee);
    let code = listed.get("paymentMethod").and_then(Value::as_str);
    method.insert("group".to_owned(), json!(group(code.unwrap_or_default())));
    Value::Object(method)
}

pub async fn duitku_methods(
    State(state): State<Arc<AppState>>,
    RawQuery(raw): RawQuery,
) -> Response {
    let params = Params::parse(raw.as_deref());
    let amount = match params.non_empty("amount") {
        None => Some(10_000),
        Some(_) => params.number("amount"),
    };
    let gateway = sqlx::query(
        "SELECT duitkuMerchantCode, duitkuApiKey, duitkuEnvironment FROM payment_gateways
          WHERE provider = 'duitku' AND isActive = 1",
    )
    .fetch_optional(&state.pool)
    .await;
    let gateway = match gateway {
        Ok(Some(row)) => row,
        Ok(None) => return reply(StatusCode::OK, json!({ "methods": [] })),
        Err(error) => {
            tracing::error!(%error, "Duitku setting not read");
            return reply(StatusCode::OK, defaults(Some(10_000)));
        }
    };
    let own = |column: &str| text(&gateway, column).unwrap_or_default();
    let listed = state
        .gateways
        .duitku_methods(
            own("duitkuEnvironment") != "sandbox",
            &own("duitkuMerchantCode"),
            &own("duitkuApiKey"),
            amount,
            &now_ms().format("%Y-%m-%d %H:%M:%S").to_string(),
        )
        .await;
    match listed {
        Ok(listed) => reply(
            StatusCode::OK,
            json!({ "methods": listed.iter().map(method).collect::<Vec<_>>() }),
        ),
        Err(details) => {
            tracing::warn!(details, "Duitku listed no channels");
            reply(StatusCode::OK, defaults(amount))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_bill_number_in_an_order_id() {
        assert_eq!(invoice_number("INV-1-1700000000000-0a1b2c3d"), "INV-1");
        assert_eq!(invoice_number("INV-1-1700000000000"), "INV-1");
        assert_eq!(invoice_number("TOPUP-abc-12-extra"), "TOPUP-abc-12");
        assert_eq!(invoice_number("INV-12345"), "INV-12345");
    }
}

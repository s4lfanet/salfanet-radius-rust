//! `POST /api/whatsapp/broadcast-invoice`: the chosen bills over WhatsApp. Nothing is sent or written without
//! `RUST_WHATSAPP_ENABLED=true`.
//!
//! The legacy route also sends by e-mail, and does so when no channel is named, as the web page does. There is no
//! e-mail sender here yet: with `both` the WhatsApp messages go out and the e-mails are reported as skipped, and
//! `email` alone is refused.

use std::{sync::Arc, time::Duration};

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{Datelike, NaiveDateTime, Utc};
use salfanet_auth::Admin;
use salfanet_domain::period::CompanyClock;
use salfanet_integrations::whatsapp::Client;
use serde_json::{Map, Value, json};
use sqlx::{MySql, MySqlPool, QueryBuilder, Row, mysql::MySqlRow};

use crate::{
    AppState,
    admin::require_admin,
    collector_pay::text,
    collector_send::payment_token,
    collector_setoran::now_ms,
    collector_users::{MONTHS, bank_accounts_text, render, thousands},
    error::ApiError,
    whatsapp::{send_message, template},
};

const DAY_MS: f64 = 86_400_000.0;
const NO_EMAIL: &str = "Pengiriman email belum tersedia di backend ini";
// The legacy rate limiter: five at a time, half a second apart, ten seconds between the fives.
const BATCH: usize = 5;
const BETWEEN_MESSAGES: Duration = Duration::from_millis(500);
const BETWEEN_BATCHES: Duration = Duration::from_secs(10);

fn reply(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn refused(status: StatusCode, message: &str) -> Response {
    reply(status, json!({ "success": false, "error": message }))
}

struct Bill {
    id: String,
    number: String,
    phone: String,
    email: String,
    message: String,
}

enum Problem {
    Refused(&'static str),
    Database(sqlx::Error),
}

impl From<sqlx::Error> for Problem {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

pub async fn broadcast_invoice(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    let (admin, _) = require_admin(&state, &headers, &["whatsapp.broadcast"]).await?;
    let failed = || {
        refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to send invoice broadcast",
        )
    };
    let Some(body) = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(Value::is_object)
    else {
        return Ok(failed());
    };
    let ids = body.get("invoiceIds").and_then(Value::as_array);
    if ids.is_none_or(Vec::is_empty) {
        return Ok(refused(StatusCode::BAD_REQUEST, "No invoices selected"));
    }
    let Some(ids) = ids.and_then(|list| {
        list.iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
    }) else {
        return Ok(failed());
    };
    let channel = match body.get("channel") {
        None => "both".to_owned(),
        Some(channel) => channel.as_str().unwrap_or_default().to_owned(),
    };
    if channel == "email" {
        return Ok(refused(StatusCode::SERVICE_UNAVAILABLE, NO_EMAIL));
    }
    if state.whatsapp.is_none() {
        return Ok(refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "Pengiriman WhatsApp belum diaktifkan di backend ini. Hubungi admin.",
        ));
    }
    let address = ["x-forwarded-for", "x-real-ip"]
        .iter()
        .find_map(|name| {
            headers
                .get(*name)
                .and_then(|v| v.to_str().ok())
                .filter(|v| !v.is_empty())
        })
        .unwrap_or("unknown")
        .to_owned();
    let task = state.clone();
    // On its own task, so that a client that hangs up does not leave a broadcast half sent and unrecorded.
    let done = tokio::spawn(async move {
        let bills = prepare(&task, &ids).await?;
        let Some(client) = task.whatsapp.as_ref() else {
            return Err(Problem::Refused("WhatsApp is off"));
        };
        Ok(deliver(&task.pool, client, &admin, &address, &channel, bills).await)
    })
    .await;
    Ok(match done {
        Ok(Ok(answer)) => reply(StatusCode::OK, answer),
        Ok(Err(Problem::Refused(message))) => refused(StatusCode::BAD_REQUEST, message),
        Ok(Err(Problem::Database(error))) => {
            tracing::error!(%error, "invoice broadcast failed");
            failed()
        }
        Err(_) => failed(),
    })
}

/// The chosen invoices with the text of each. A missing payment link is made and stored first.
async fn prepare(state: &AppState, ids: &[String]) -> Result<Vec<Bill>, Problem> {
    let pool = &state.pool;
    let mut query: QueryBuilder<MySql> = QueryBuilder::new(
        "SELECT i.id, i.invoiceNumber, CAST(i.amount AS SIGNED) AS amount, i.dueDate, i.paymentLink,
                i.customerName, i.customerPhone, i.customerUsername, i.customerEmail,
                u.customer_id AS customerId, u.username, u.email, p.name AS profileName, a.name AS areaName
           FROM invoices i
           LEFT JOIN pppoe_users u ON u.id = i.userId
           LEFT JOIN pppoe_profiles p ON p.id = u.profileId
           LEFT JOIN pppoe_areas a ON a.id = u.areaId
          WHERE i.id IN (",
    );
    let mut list = query.separated(", ");
    for id in ids {
        list.push_bind(id);
    }
    query.push(") ORDER BY i.id");
    let invoices = query.build().fetch_all(pool).await?;
    if invoices.is_empty() {
        return Err(Problem::Refused("No valid invoices found"));
    }
    let Some(company) = sqlx::query(
        "SELECT name, phone, email, baseUrl, CAST(bankAccounts AS CHAR) AS bankAccounts FROM companies LIMIT 1",
    )
    .fetch_optional(pool)
    .await?
    else {
        return Err(Problem::Refused("Company info not found"));
    };
    let reminder = template(pool, "invoice-reminder").await;
    let overdue = template(pool, "invoice-overdue").await;
    let clock = CompanyClock::load(pool, state.fallback_timezone).await?;
    let now = Utc::now().naive_utc();
    let base = text(&company, "baseUrl")
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| "http://localhost:3000".to_owned());
    let banks = bank_accounts_text(text(&company, "bankAccounts")).unwrap_or_default();
    let mut bills = Vec::with_capacity(invoices.len());
    for invoice in &invoices {
        let id = text(invoice, "id").unwrap_or_default();
        let mut link = text(invoice, "paymentLink").unwrap_or_default();
        if link.is_empty() {
            let token = payment_token();
            link = format!("{base}/pay/{token}");
            sqlx::query(
                "UPDATE invoices SET paymentToken = ?, paymentLink = ?, updatedAt = ? WHERE id = ?",
            )
            .bind(&token)
            .bind(&link)
            .bind(now_ms())
            .bind(&id)
            .execute(pool)
            .await?;
        }
        let due = invoice
            .try_get::<Option<NaiveDateTime>, _>("dueDate")
            .ok()
            .flatten()
            .unwrap_or(now);
        let days = days_until(due, now);
        let chosen = if days < 0 {
            overdue.as_ref().or(reminder.as_ref())
        } else {
            reminder.as_ref().or(overdue.as_ref())
        };
        let message = write(
            chosen.map(String::as_str),
            invoice,
            &company,
            &Facts {
                days,
                due: &date_text(&clock, due),
                link: &link,
                banks: &banks,
            },
        );
        bills.push(Bill {
            number: text(invoice, "invoiceNumber").unwrap_or_default(),
            phone: text(invoice, "customerPhone").unwrap_or_default(),
            email: first(invoice, &["customerEmail", "email"], ""),
            message,
            id,
        });
    }
    Ok(bills)
}

/// Whole days until the due date, rounded up; negative once a full day has passed.
fn days_until(due: NaiveDateTime, now: NaiveDateTime) -> i64 {
    ((due - now).num_milliseconds() as f64 / DAY_MS).ceil() as i64
}

/// `formatWIB(date, 'dd MMMM yyyy')`.
fn date_text(clock: &CompanyClock, at: NaiveDateTime) -> String {
    let day = clock.today(at.and_utc());
    let month = MONTHS.get(day.month0() as usize).copied().unwrap_or("");
    format!("{:02} {month} {}", day.day(), day.year())
}

/// The first of the columns that holds something.
fn first(row: &MySqlRow, columns: &[&str], fallback: &str) -> String {
    columns
        .iter()
        .find_map(|c| text(row, c).filter(|v| !v.is_empty()))
        .unwrap_or_else(|| fallback.to_owned())
}

struct Facts<'a> {
    days: i64,
    due: &'a str,
    link: &'a str,
    banks: &'a str,
}

fn write(template: Option<&str>, invoice: &MySqlRow, company: &MySqlRow, facts: &Facts) -> String {
    let number = first(invoice, &["invoiceNumber"], "");
    let amount = format!(
        "Rp {}",
        thousands(invoice.try_get::<i64, _>("amount").unwrap_or_default())
    );
    let company_name = first(company, &["name"], "");
    let Some(template) = template else {
        let name = first(invoice, &["customerName"], "Pelanggan");
        let link = facts.link;
        let due = facts.due;
        return format!(
            "📄 *Tagihan Internet*\n\nHalo *{name}*,\n\nNo. Invoice: *{number}*\nJumlah: *{amount}*\nJatuh Tempo: *{due}*\n\nBayar: {link}\n\n{company_name}"
        );
    };
    render(
        template,
        &[
            (
                "customerName",
                first(invoice, &["customerName", "customerUsername"], "Pelanggan"),
            ),
            ("customerId", first(invoice, &["customerId"], "-")),
            (
                "username",
                first(invoice, &["customerUsername", "username"], "-"),
            ),
            ("profileName", first(invoice, &["profileName"], "-")),
            ("area", first(invoice, &["areaName"], "-")),
            ("invoiceNumber", number),
            ("amount", amount),
            ("dueDate", facts.due.to_owned()),
            ("daysRemaining", facts.days.max(0).to_string()),
            ("daysOverdue", (-facts.days).max(0).to_string()),
            ("paymentLink", facts.link.to_owned()),
            ("bankAccounts", facts.banks.to_owned()),
            ("companyName", company_name),
            ("companyPhone", first(company, &["phone"], "")),
            ("companyEmail", first(company, &["email"], "")),
        ],
    )
}

/// The error of each message, `None` when delivered, sent at the pace of the legacy rate limiter.
async fn send_paced(pool: &MySqlPool, client: &Client, bills: &[&Bill]) -> Vec<Option<String>> {
    let mut results = Vec::with_capacity(bills.len());
    for (i, bill) in bills.iter().enumerate() {
        if i > 0 && i % BATCH == 0 {
            tokio::time::sleep(BETWEEN_BATCHES).await;
        }
        let error = send_message(pool, client, &bill.phone, &bill.message)
            .await
            .err();
        // The legacy pause follows only a delivered message that has another one behind it in its five.
        let pause = error.is_none() && (i + 1) % BATCH != 0 && i + 1 < bills.len();
        results.push(error);
        if pause {
            tokio::time::sleep(BETWEEN_MESSAGES).await;
        }
    }
    results
}

/// Sends, records the activity and builds the answer.
async fn deliver(
    pool: &MySqlPool,
    client: &Client,
    admin: &Admin,
    address: &str,
    channel: &str,
    bills: Vec<Bill>,
) -> Value {
    let total = bills.len();
    let whatsapp = channel == "whatsapp" || channel == "both";
    let mut sent = 0;
    let mut failed = 0;
    let mut skipped = 0;
    let mut details: Vec<Value> = Vec::new();
    if whatsapp {
        let with: Vec<&Bill> = bills.iter().filter(|b| !b.phone.is_empty()).collect();
        skipped = total - with.len();
        let results = send_paced(pool, client, &with).await;
        sent = results.iter().filter(|r| r.is_none()).count();
        failed = results.len() - sent;
        for (bill, error) in with.iter().zip(&results) {
            // A number shared by several invoices names the first of them.
            let owner = with.iter().find(|b| b.phone == bill.phone).unwrap_or(bill);
            let mut detail = Map::new();
            detail.insert("invoiceId".to_owned(), json!(owner.id));
            detail.insert("invoiceNumber".to_owned(), json!(owner.number));
            detail.insert("phone".to_owned(), json!(bill.phone));
            detail.insert("success".to_owned(), json!(error.is_none()));
            if let Some(error) = error {
                detail.insert("error".to_owned(), json!(error));
            }
            details.push(Value::Object(detail));
        }
    }
    let wa = json!({ "sent": sent, "failed": failed, "skipped": skipped, "details": details });
    let mails: Vec<Value> = bills
        .iter()
        .filter(|b| channel == "both" && !b.email.is_empty())
        .map(|b| {
            json!({
                "invoiceId": b.id, "invoiceNumber": b.number, "email": b.email,
                "success": false, "error": NO_EMAIL,
            })
        })
        .collect();
    let unsent = if channel == "both" { total } else { 0 };
    let email = json!({ "sent": 0, "failed": 0, "skipped": unsent, "details": mails });
    let metadata = json!({ "channel": channel, "total": total, "whatsapp": wa, "email": email });
    let logged = sqlx::query(
        "INSERT INTO activity_logs (id, userId, username, userRole, action, description, module, status, ipAddress, metadata, createdAt)
         VALUES (?, ?, ?, ?, 'INVOICE_BROADCAST', ?, 'whatsapp', ?, ?, ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(&admin.id)
    .bind(Some(admin.username.as_str()).filter(|u| !u.is_empty()).unwrap_or("Admin"))
    .bind(&admin.role)
    .bind(format!("Sent invoice broadcast: WA {sent}/{total}, Email 0/{total}"))
    .bind(if failed > 0 { "warning" } else { "success" })
    .bind(address)
    .bind(metadata.to_string())
    .bind(now_ms())
    .execute(pool)
    .await;
    if let Err(error) = logged {
        tracing::warn!(%error, "could not write the activity log");
    }
    let summary = format!("WhatsApp: {sent} sent, {failed} failed, {skipped} skipped");
    let (summary, results) = match channel {
        "whatsapp" => (summary, json!({ "whatsapp": wa })),
        "both" => (
            format!("{summary} | Email: 0 sent, 0 failed, {unsent} skipped (belum tersedia)"),
            json!({ "whatsapp": wa, "email": email }),
        ),
        // Any other channel sends nothing, as in the legacy route.
        _ => (String::new(), json!({ "whatsapp": wa, "email": email })),
    };
    json!({
        "success": true, "message": summary, "total": total,
        "successCount": sent, "failCount": failed, "results": results,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bill_is_overdue_only_after_a_full_day() {
        let at = |text: &str| text.parse::<NaiveDateTime>().unwrap_or_default();
        let now = at("2026-12-26T12:00:00");
        assert_eq!(days_until(at("2026-12-26T11:00:00"), now), 0);
        assert_eq!(days_until(at("2026-12-25T11:00:00"), now), -1);
        assert_eq!(days_until(at("2026-12-26T13:00:00"), now), 1);
    }
}

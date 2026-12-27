//! `POST /api/whatsapp/broadcast`: one text, filled in per customer, over WhatsApp. Nothing is sent without
//! `RUST_WHATSAPP_ENABLED=true`.
//!
//! The legacy route can also send by e-mail. There is no e-mail sender here yet, so `email` and `both` are refused
//! before anything goes out.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{NaiveDateTime, Utc};
use salfanet_auth::Admin;
use salfanet_domain::period::CompanyClock;
use salfanet_integrations::whatsapp::{Client, clean_phone};
use serde_json::{Value, json};
use sqlx::{MySql, MySqlPool, QueryBuilder, Row, mysql::MySqlRow};

use crate::{
    AppState,
    admin::require_admin,
    collector_pay::text,
    collector_setoran::now_ms,
    collector_users::{bank_accounts_text, js_replace_all_any_case, long_date, thousands},
    error::ApiError,
    whatsapp::{provider_of, send_message},
};

const DAY_MS: f64 = 86_400_000.0;

fn reply(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn refused(status: StatusCode, message: &str) -> Response {
    reply(status, json!({ "success": false, "error": message }))
}

/// One customer to write to.
struct Target {
    id: String,
    name: Option<String>,
    username: Option<String>,
    phone: String,
    message: String,
}

pub async fn broadcast(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    let (admin, _) = require_admin(&state, &headers, &["whatsapp.broadcast"]).await?;
    let failed = || {
        refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to send broadcast",
        )
    };
    let Some(body) = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(Value::is_object)
    else {
        return Ok(failed());
    };
    let ids = body.get("userIds").and_then(Value::as_array);
    if ids.is_none_or(Vec::is_empty) {
        return Ok(refused(StatusCode::BAD_REQUEST, "No users selected"));
    }
    let Some(ids) = ids.and_then(|list| {
        list.iter()
            .map(|v| v.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
    }) else {
        return Ok(failed());
    };
    let message = match body.get("message") {
        Some(Value::String(message)) if !message.is_empty() => message.clone(),
        None | Some(Value::Null | Value::String(_)) => {
            return Ok(refused(StatusCode::BAD_REQUEST, "Message is required"));
        }
        Some(_) => return Ok(failed()),
    };
    let channel = match body.get("channel") {
        None => "whatsapp".to_owned(),
        Some(channel) => channel.as_str().unwrap_or_default().to_owned(),
    };
    if channel == "email" || channel == "both" {
        return Ok(refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "Pengiriman email belum tersedia di backend ini. Pilih kanal WhatsApp.",
        ));
    }
    let targets = match targets(&state, &ids, &message).await {
        Ok(targets) => targets,
        Err(error) => {
            tracing::error!(%error, "could not read the customers of a broadcast");
            return Ok(failed());
        }
    };
    if targets.is_empty() {
        return Ok(refused(StatusCode::BAD_REQUEST, "No valid users found"));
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
    let units = message.encode_utf16().count();
    let task = state.clone();
    // On its own task, so that a client that hangs up does not leave a broadcast half sent and unrecorded.
    let done = tokio::spawn(async move {
        let client = task.whatsapp.as_ref()?;
        Some(
            deliver(
                &task.pool, client, &admin, &address, &channel, units, targets,
            )
            .await,
        )
    })
    .await;
    Ok(match done {
        Ok(Some(answer)) => reply(StatusCode::OK, answer),
        _ => failed(),
    })
}

/// The chosen customers, each with the text as they will get it.
async fn targets(
    state: &AppState,
    ids: &[String],
    template: &str,
) -> Result<Vec<Target>, sqlx::Error> {
    let pool = &state.pool;
    let mut query: QueryBuilder<MySql> = QueryBuilder::new(
        "SELECT u.id, u.name, u.username, u.customer_id AS customerId, u.phone, u.email, u.address, u.expiredAt,
                p.name AS profileName, CAST(p.price AS SIGNED) AS price, a.name AS areaName
           FROM pppoe_users u
           LEFT JOIN pppoe_profiles p ON p.id = u.profileId
           LEFT JOIN pppoe_areas a ON a.id = u.areaId
          WHERE u.id IN (",
    );
    let mut list = query.separated(", ");
    for id in ids {
        list.push_bind(id);
    }
    query.push(") ORDER BY u.id");
    let users = query.build().fetch_all(pool).await?;
    let company = sqlx::query(
        "SELECT name, phone, email, address, CAST(bankAccounts AS CHAR) AS bankAccounts FROM companies LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    let clock = CompanyClock::load(pool, state.fallback_timezone).await?;
    let now = Utc::now().naive_utc();
    let mut targets = Vec::with_capacity(users.len());
    for user in &users {
        let id = text(user, "id").unwrap_or_default();
        let invoice = sqlx::query(
            "SELECT invoiceNumber, CAST(amount AS SIGNED) AS amount, dueDate, paymentLink
               FROM invoices WHERE userId = ? ORDER BY dueDate DESC LIMIT 1",
        )
        .bind(&id)
        .fetch_optional(pool)
        .await?;
        let message = fill(
            template,
            user,
            invoice.as_ref(),
            company.as_ref(),
            &clock,
            now,
        );
        targets.push(Target {
            name: text(user, "name"),
            username: text(user, "username"),
            phone: text(user, "phone").unwrap_or_default(),
            message,
            id,
        });
    }
    Ok(targets)
}

/// Whole days until a due date and past it, both rounded up as the legacy `Math.ceil` does.
fn days(due: NaiveDateTime, now: NaiveDateTime) -> (i64, i64) {
    let ms = (due - now).num_milliseconds() as f64;
    let days = (ms / DAY_MS).ceil() as i64;
    if ms > 0.0 { (days, 0) } else { (0, days.abs()) }
}

fn fill(
    template: &str,
    user: &MySqlRow,
    invoice: Option<&MySqlRow>,
    company: Option<&MySqlRow>,
    clock: &CompanyClock,
    now: NaiveDateTime,
) -> String {
    let or = |row: Option<&MySqlRow>, column: &str, fallback: &str| {
        row.and_then(|r| text(r, column))
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| fallback.to_owned())
    };
    let of_user = |column: &str, fallback: &str| or(Some(user), column, fallback);
    let of_company = |column: &str| or(company, column, "");
    let date = |row: &MySqlRow, column: &str| {
        row.try_get::<Option<NaiveDateTime>, _>(column)
            .ok()
            .flatten()
    };
    let number =
        |row: &MySqlRow, column: &str| row.try_get::<Option<i64>, _>(column).ok().flatten();
    let due = invoice.and_then(|r| date(r, "dueDate"));
    let (remaining, overdue) = due.map_or((0, 0), |due| days(due, now));
    let price = number(user, "price")
        .filter(|p| *p != 0)
        .map_or_else(|| "-".to_owned(), |p| format!("Rp {}", thousands(p)));
    let amount = invoice
        .and_then(|r| number(r, "amount"))
        .map_or_else(|| "-".to_owned(), |a| format!("Rp {}", thousands(a)));
    let day =
        |at: Option<NaiveDateTime>| at.map_or_else(|| "-".to_owned(), |at| long_date(clock, at));
    let banks = bank_accounts_text(company.and_then(|r| text(r, "bankAccounts")))
        .filter(|lines| !lines.is_empty())
        .unwrap_or_default();
    let variables: [(&str, String); 30] = [
        ("customerName", of_user("name", "")),
        ("name", of_user("name", "")),
        ("username", of_user("username", "")),
        ("customerUsername", of_user("username", "")),
        ("customerId", of_user("customerId", "-")),
        ("profileName", of_user("profileName", "-")),
        ("paket", of_user("profileName", "-")),
        ("price", price.clone()),
        ("harga", price),
        ("phone", of_user("phone", "")),
        ("email", of_user("email", "")),
        ("address", of_user("address", "")),
        ("alamat", of_user("address", "")),
        ("area", of_user("areaName", "-")),
        ("invoiceNumber", or(invoice, "invoiceNumber", "-")),
        ("amount", amount),
        ("dueDate", day(due)),
        ("daysRemaining", remaining.to_string()),
        ("daysOverdue", overdue.to_string()),
        ("paymentLink", or(invoice, "paymentLink", "-")),
        ("paymentToken", "-".to_owned()),
        ("bankAccounts", banks),
        ("expiredDate", day(date(user, "expiredAt"))),
        ("companyName", of_company("name")),
        ("namaPerusahaan", of_company("name")),
        ("companyPhone", of_company("phone")),
        ("teleponPerusahaan", of_company("phone")),
        ("companyEmail", of_company("email")),
        ("companyAddress", of_company("address")),
        ("alamatPerusahaan", of_company("address")),
    ];
    variables
        .iter()
        .fold(template.to_owned(), |message, (key, value)| {
            js_replace_all_any_case(&message, &format!("{{{{{key}}}}}"), value)
        })
}

/// Each target's position and its error, `None` for a delivered one, in the order the legacy code reports them:
/// Kirimi.id's broadcast goes text by text.
async fn send_all(
    pool: &MySqlPool,
    client: &Client,
    targets: &[&Target],
) -> Vec<(usize, Option<String>)> {
    let provider = sqlx::query(
        "SELECT name, type, apiKey, apiUrl, senderNumber, templateName, templateLang
           FROM whatsapp_providers WHERE isActive = 1 ORDER BY priority ASC LIMIT 1",
    )
    .fetch_optional(pool)
    .await;
    let all = |error: &str| {
        (0..targets.len())
            .map(|i| (i, Some(error.to_owned())))
            .collect()
    };
    let provider = match provider {
        Ok(Some(row)) => provider_of(&row),
        Ok(None) => return all("No active WhatsApp providers"),
        Err(error) => {
            tracing::error!(%error, "could not read the WhatsApp providers");
            return all("Internal server error");
        }
    };
    if provider.kind != "kirimi" {
        let mut results = Vec::with_capacity(targets.len());
        for (i, target) in targets.iter().enumerate() {
            let sent = send_message(pool, client, &target.phone, &target.message).await;
            results.push((i, sent.err()));
        }
        return results;
    }
    if let [target] = targets {
        let sent = client.send(&provider, &target.phone, &target.message).await;
        return vec![(0, sent.err().map(|error| error.message))];
    }
    let mut parts = provider.api_key.split(':');
    if parts.next().is_none_or(str::is_empty) || parts.next().is_none_or(str::is_empty) {
        return all("Kirimi.id API Key harus format \"user_code:secret\"");
    }
    if provider.sender.as_deref().is_none_or(str::is_empty) {
        return all("Kirimi.id membutuhkan Device ID");
    }
    // One call for each distinct text, in the order the texts first appear.
    let mut groups: Vec<(&str, Vec<usize>)> = Vec::new();
    for (i, target) in targets.iter().enumerate() {
        match groups.iter_mut().find(|(text, _)| *text == target.message) {
            Some((_, members)) => members.push(i),
            None => groups.push((&target.message, vec![i])),
        }
    }
    let mut results = Vec::with_capacity(targets.len());
    for (message, members) in groups {
        let numbers: Vec<String> = members
            .iter()
            .filter_map(|i| targets.get(*i))
            .map(|t| clean_phone(&t.phone))
            .collect();
        let label = format!("Broadcast-{}", Utc::now().timestamp_millis());
        let sent = client
            .kirimi_broadcast(&provider, &numbers, message, &label)
            .await;
        let error = sent.err();
        results.extend(members.into_iter().map(|i| (i, error.clone())));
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
    units: usize,
    targets: Vec<Target>,
) -> Value {
    let total = targets.len();
    let whatsapp = channel == "whatsapp";
    let mut sent = 0;
    let mut failed = 0;
    let mut skipped = 0;
    let mut details: Vec<Value> = Vec::new();
    if whatsapp {
        let with: Vec<&Target> = targets.iter().filter(|t| !t.phone.is_empty()).collect();
        let without = targets.iter().filter(|t| t.phone.is_empty());
        skipped = total - with.len();
        if !with.is_empty() {
            let results = send_all(pool, client, &with).await;
            sent = results.iter().filter(|(_, error)| error.is_none()).count();
            failed = results.len() - sent;
            // Delivered ones first. A number shared by several customers names the first of them.
            for delivered in [true, false] {
                for (i, error) in &results {
                    let Some(target) = with.get(*i) else {
                        continue;
                    };
                    if error.is_none() != delivered {
                        continue;
                    }
                    let owner = with
                        .iter()
                        .find(|t| t.phone == target.phone)
                        .unwrap_or(target);
                    let mut detail = json!({
                        "userId": owner.id, "name": owner.name, "username": owner.username,
                        "phone": target.phone, "success": delivered,
                    });
                    if let (Some(error), Some(detail)) = (error, detail.as_object_mut()) {
                        detail.insert("error".to_owned(), json!(error));
                    }
                    details.push(detail);
                }
            }
            details.extend(without.map(|t| {
                json!({
                    "userId": t.id, "name": t.name, "username": t.username,
                    "phone": null, "success": false, "error": "No phone number",
                })
            }));
        }
    }
    let wa = json!({ "sent": sent, "failed": failed, "skipped": skipped, "details": details });
    let email = json!({ "sent": 0, "failed": 0, "skipped": 0, "details": [] });
    let metadata = json!({
        "channel": channel, "total": total, "whatsapp": wa, "email": email, "messageLength": units,
    });
    let logged = sqlx::query(
        "INSERT INTO activity_logs (id, userId, username, userRole, action, description, module, status, ipAddress, metadata, createdAt)
         VALUES (?, ?, ?, ?, 'BROADCAST', ?, 'whatsapp', ?, ?, ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(&admin.id)
    .bind(Some(admin.username.as_str()).filter(|u| !u.is_empty()).unwrap_or("Admin"))
    .bind(&admin.role)
    .bind(format!("Sent broadcast via {channel}: WA {sent}, Email 0"))
    .bind(if failed > 0 { "warning" } else { "success" })
    .bind(address)
    .bind(metadata.to_string())
    .bind(now_ms())
    .execute(pool)
    .await;
    if let Err(error) = logged {
        tracing::warn!(%error, "could not write the activity log");
    }
    let (summary, results) = if whatsapp {
        (
            format!("WhatsApp: {sent} sent, {failed} failed, {skipped} skipped"),
            json!({ "whatsapp": wa }),
        )
    } else {
        // Any other channel sends nothing, as in the legacy route.
        (String::new(), json!({ "whatsapp": wa, "email": email }))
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
    fn days_are_rounded_up_on_both_sides_of_the_due_date() {
        let at = |text: &str| text.parse::<NaiveDateTime>().unwrap_or_default();
        let now = at("2026-12-26T12:00:00");
        assert_eq!(days(at("2026-12-26T13:00:00"), now), (1, 0));
        assert_eq!(days(at("2026-12-24T11:00:00"), now), (0, 2));
        assert_eq!(days(at("2026-12-26T11:00:00"), now), (0, 0));
    }

    #[test]
    fn placeholders_match_in_any_case() {
        assert_eq!(
            js_replace_all_any_case(
                "Hai {{CustomerName}} é {{customername}}",
                "{{customerName}}",
                "Budi"
            ),
            "Hai Budi é Budi"
        );
    }
}

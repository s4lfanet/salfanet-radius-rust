//! `POST /api/collector/send-invoice`: the bill of one customer over WhatsApp, a receipt when it is paid and the
//! admin's reminder template when it is not.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Datelike, NaiveDateTime, Utc};
use salfanet_domain::period::CompanyClock;
use serde_json::json;
use sqlx::{MySqlPool, Row, mysql::MySqlRow};

use crate::{
    AppState,
    body::{Body, text as body_text},
    collector::signed_in,
    collector_pay::{scope_allows, text, when},
    collector_setoran::now_ms,
    collector_users::{MONTHS, bank_accounts_text, long_date, render, thousands},
    error::ApiError,
    whatsapp::send_message,
};

const DAY_MS: i64 = 86_400_000;
/// The legacy route passes the thrown error's own text on; where that text is Prisma's or V8's, this stands in.
const FAILED: &str = "Gagal mengirim invoice";

fn rejected(status: StatusCode, message: &str) -> ApiError {
    ApiError::Rejected(status, message.to_owned())
}

/// `{ success: false, error }`
fn unsuccessful(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "success": false, "error": message }))).into_response()
}

fn filled(row: &MySqlRow, name: &str) -> Option<String> {
    text(row, name).filter(|v| !v.is_empty())
}

/// `Math.ceil(ms / 86400000)`
fn days_up(ms: i64) -> i64 {
    -((-ms).div_euclid(DAY_MS))
}

/// 64 hex digits, like `randomBytes(32)`: a hash over three random UUIDs (366 random bits).
fn payment_token() -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    for _ in 0..3 {
        hash.update(uuid::Uuid::new_v4().as_bytes());
    }
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// `POST /api/collector/send-invoice`: `{ invoiceId }`
pub async fn send_invoice(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    let collector = signed_in(&state, &headers).await?;
    let failed = || ApiError::Message(FAILED.to_owned());
    let fail = |error: sqlx::Error| {
        tracing::error!(%error, "send-invoice query failed");
        ApiError::Message(FAILED.to_owned())
    };
    let body = Body::parse(&bytes).ok_or_else(failed)?;
    let Some(invoice_id) = body_text(&body, "invoiceId").map_err(|_| failed())? else {
        return Err(rejected(StatusCode::BAD_REQUEST, "Invoice ID is required"));
    };

    let invoice = sqlx::query(
        "SELECT i.id, i.invoiceNumber, i.amount, CAST(i.status AS CHAR) AS status, i.dueDate, i.paidAt,
                i.paymentMethod, i.paymentLink, i.customerPhone, i.customerName, i.customerUsername,
                u.id AS user_id, u.name, u.phone, u.username, u.customer_id, u.areaId, u.routerId, u.address,
                a.name AS area_name, p.name AS profile_name
           FROM invoices i
           LEFT JOIN pppoe_users u ON u.id = i.userId
           LEFT JOIN pppoe_areas a ON a.id = u.areaId
           LEFT JOIN pppoe_profiles p ON p.id = u.profileId
          WHERE i.id = ?",
    )
    .bind(&invoice_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(fail)?;
    let Some(invoice) = invoice else {
        return Err(rejected(StatusCode::NOT_FOUND, "Invoice tidak ditemukan"));
    };
    let allowed = text(&invoice, "user_id").is_some()
        && scope_allows(
            &state.pool,
            &collector.id,
            text(&invoice, "areaId").as_deref(),
            text(&invoice, "routerId").as_deref(),
        )
        .await
        .map_err(fail)?;
    if !allowed {
        return Err(rejected(
            StatusCode::FORBIDDEN,
            "Pelanggan ini bukan di area atau router Anda",
        ));
    }
    let Some(phone) = filled(&invoice, "phone").or_else(|| filled(&invoice, "customerPhone"))
    else {
        return Err(rejected(
            StatusCode::BAD_REQUEST,
            "Nomor telepon pelanggan tidak ditemukan",
        ));
    };

    let active: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM whatsapp_providers WHERE isActive = 1")
            .fetch_one(&state.pool)
            .await
            .map_err(fail)?;
    if active == 0 {
        return Ok(unsuccessful(
            StatusCode::BAD_REQUEST,
            "Layanan WhatsApp belum dikonfigurasi. Hubungi admin.",
        ));
    }
    // Before the first write, so that a backend that may not send leaves nothing behind.
    if state.whatsapp.is_none() {
        return Ok(unsuccessful(
            StatusCode::SERVICE_UNAVAILABLE,
            "Pengiriman WhatsApp belum diaktifkan di backend ini. Hubungi admin.",
        ));
    }

    // On its own task: a client that hangs up, or the request time limit, must not stop a message halfway and leave
    // it without a history row.
    let name = collector.name;
    tokio::spawn(async move { deliver(&state, &invoice, &phone, &name).await })
        .await
        .map_err(|_| failed())
}

async fn deliver(state: &AppState, invoice: &MySqlRow, phone: &str, collector: &str) -> Response {
    let error = |message: String| unsuccessful(StatusCode::INTERNAL_SERVER_ERROR, &message);
    let Some(client) = &state.whatsapp else {
        return error(FAILED.to_owned());
    };
    let paid = text(invoice, "status").as_deref() == Some("PAID");
    let message = match message_for(state, invoice, paid, collector).await {
        Ok(Some(message)) => message,
        Ok(None) => {
            return unsuccessful(
                StatusCode::BAD_REQUEST,
                "Template pengingat tagihan belum aktif. Hubungi admin.",
            );
        }
        Err(cause) => {
            tracing::error!(error = %cause, "send-invoice could not write the message");
            return error(FAILED.to_owned());
        }
    };
    if let Err(cause) = send_message(&state.pool, client, phone, &message).await {
        return error(cause);
    }
    let what = if paid {
        "Bukti pembayaran lunas"
    } else {
        "Pengingat tagihan"
    };
    Json(json!({
        "success": true,
        "message": format!("{what} terkirim ke {phone} via WhatsApp"),
    }))
    .into_response()
}

/// The text to send; `None` when the admin has no active reminder template.
async fn message_for(
    state: &AppState,
    invoice: &MySqlRow,
    paid: bool,
    collector: &str,
) -> Result<Option<String>, sqlx::Error> {
    let clock = CompanyClock::load(&state.pool, state.fallback_timezone).await?;
    let company = sqlx::query(
        "SELECT name, phone, baseUrl, CAST(bankAccounts AS CHAR) AS bank_accounts FROM companies LIMIT 1",
    )
    .fetch_optional(&state.pool)
    .await?;
    let of_company = |name: &str| company.as_ref().and_then(|c| filled(c, name));
    let company_name = of_company("name").unwrap_or_else(|| "SALFANET RADIUS".to_owned());
    let company_phone = of_company("phone").unwrap_or_default();
    let amount = i64::from(invoice.try_get::<i32, _>("amount")?);
    let number = text(invoice, "invoiceNumber").unwrap_or_default();
    let customer = filled(invoice, "name").or_else(|| filled(invoice, "customerName"));
    let dash = |name: &str| filled(invoice, name).unwrap_or_else(|| "-".to_owned());

    if paid {
        let received = if collector.is_empty() {
            String::new()
        } else {
            format!("\n*Dikumpulkan oleh:* {collector}")
        };
        return Ok(Some(format!(
            "*BUKTI PEMBAYARAN LUNAS*\n\n*Nama:* {}\n*ID Pelanggan:* {}\n*No Invoice:* {number}\n*Tanggal Bayar:* {}\n*Jumlah:* Rp {}\n*Metode:* {}{received}\n\nTerima kasih atas pembayaran Anda.\n{company_name}\nTelp: {company_phone}",
            customer.unwrap_or_else(|| "-".to_owned()),
            dash("customer_id"),
            when(invoice, "paidAt").map_or_else(|| "-".to_owned(), |at| padded_date(&clock, at)),
            thousands(amount),
            filled(invoice, "paymentMethod").unwrap_or_else(|| "Tunai".to_owned()),
        )));
    }

    // Stored before the template is read, as in the legacy route.
    let link = match filled(invoice, "paymentLink") {
        Some(link) => link,
        None => {
            let token = payment_token();
            let base = of_company("baseUrl").unwrap_or_else(|| "http://localhost:3000".to_owned());
            let link = format!("{base}/pay/{token}");
            sqlx::query(
                "UPDATE invoices SET paymentToken = ?, paymentLink = ?, updatedAt = ? WHERE id = ?",
            )
            .bind(&token)
            .bind(&link)
            .bind(now_ms())
            .bind(text(invoice, "id"))
            .execute(&state.pool)
            .await?;
            link
        }
    };
    let due: NaiveDateTime = invoice.try_get("dueDate")?;
    let now = Utc::now().naive_utc();
    let overdue = text(invoice, "status").as_deref() == Some("OVERDUE") || due < now;
    let late = if overdue {
        template(&state.pool, "invoice-overdue").await
    } else {
        None
    };
    let chosen = match late {
        Some(template) => Some(template),
        None => template(&state.pool, "invoice-reminder").await,
    };
    let banks = bank_accounts_text(company.as_ref().and_then(|c| text(c, "bank_accounts")))
        .ok_or_else(|| sqlx::Error::Protocol("bankAccounts holds a null account".into()))?;
    let Some(chosen) = chosen else {
        return Ok(None);
    };
    let left = (due - now).num_milliseconds();
    Ok(Some(render(
        &chosen,
        &[
            (
                "customerName",
                customer.unwrap_or_else(|| "Customer".to_owned()),
            ),
            ("customerId", dash("customer_id")),
            (
                "username",
                filled(invoice, "username").unwrap_or_else(|| dash("customerUsername")),
            ),
            ("profileName", dash("profile_name")),
            ("area", dash("area_name")),
            ("address", dash("address")),
            ("invoiceNumber", number),
            ("amount", format!("Rp {}", thousands(amount))),
            ("dueDate", long_date(&clock, due)),
            ("daysRemaining", days_up(left).max(0).to_string()),
            (
                "daysOverdue",
                if overdue { days_up(-left) } else { 0 }.to_string(),
            ),
            ("paymentLink", link),
            ("bankAccounts", banks),
            ("companyName", company_name),
            ("companyPhone", company_phone),
        ],
    )))
}

/// `getTemplate`: an unreadable or empty template counts as none.
async fn template(pool: &MySqlPool, kind: &str) -> Option<String> {
    sqlx::query_scalar::<_, String>(
        "SELECT message FROM whatsapp_templates WHERE type = ? AND isActive = 1 LIMIT 1",
    )
    .bind(kind)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .filter(|m| !m.is_empty())
}

/// `toLocaleDateString('id-ID', { day: '2-digit', month: 'long', year: 'numeric' })` in company time.
fn padded_date(clock: &CompanyClock, instant: NaiveDateTime) -> String {
    let day = clock.today(DateTime::from_naive_utc_and_offset(instant, Utc));
    let month = MONTHS.get(day.month0() as usize).copied().unwrap_or("");
    format!("{:02} {month} {}", day.day(), day.year())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_round_up_like_math_ceil() {
        for (ms, days) in [
            (1, 1),
            (DAY_MS, 1),
            (DAY_MS + 1, 2),
            (0, 0),
            (-1, 0),
            (-DAY_MS - 1, -1),
        ] {
            assert_eq!(days_up(ms), days, "{ms}");
        }
    }

    #[test]
    fn tokens_are_64_hex_digits_and_differ() {
        let (a, b) = (payment_token(), payment_token());
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn receipt_dates_have_two_digit_days_in_company_time() {
        let clock = CompanyClock::new(chrono_tz::Asia::Jakarta);
        let at = DateTime::from_timestamp(1_796_490_000, 0).unwrap_or_default();
        // 5 December 2026 17:00 UTC is midnight on the 6th in Jakarta.
        assert_eq!(padded_date(&clock, at.naive_utc()), "06 Desember 2026");
    }
}

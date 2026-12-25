//! A paid e-voucher order (`EVC-`): the vouchers are made, put in RADIUS and on the routers, and their codes sent to
//! the buyer.
//!
//! Meant to differ from the legacy route: the order, its vouchers and the ledger line are written together. The legacy
//! code marks the order paid first, so a failure after that leaves a buyer who paid without vouchers for good.
//!
//! Not in Rust yet: the e-mail.

use chrono::{DateTime, Datelike, NaiveDateTime, Timelike, Utc};
use salfanet_domain::period::CompanyClock;
use sqlx::{MySqlPool, Row, mysql::MySqlRow};

use crate::{
    AppState,
    collector_pay::{text, when},
    collector_setoran::now_ms,
    collector_users::{MONTHS, thousands},
    gateway_callback::Callback,
    hotspot_vouchers, push,
    webhook_balance::{Failure, book},
    whatsapp,
};

/// Without the characters that are read as each other.
const ALPHABET: &str = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// How long an unpaid order can be paid, as the message says it.
const ORDER_HOURS: i64 = 24;

const PURCHASE: &str = "Halo {{customerName}},

Pembayaran pesanan {{orderNumber}} sudah kami terima. Ini kode voucher Anda:

*{{voucherCodes}}*

Paket: {{profileName}}
Masa aktif: {{duration}}, dihitung sejak pertama login
Total dibayar: {{totalAmount}}

Cara pakai:
1. Sambungkan HP atau laptop ke WiFi hotspot kami.
2. Tunggu halaman login muncul. Kalau tidak muncul, buka browser.
3. Masukkan kode voucher, lalu tekan Login.

Simpan pesan ini. Kode juga bisa dilihat lagi di:
{{paymentLink}}

Butuh bantuan? Hubungi {{companyPhone}}.
{{companyName}}";

/// The order's number inside an order id: its first three parts.
fn order_number(order: &str) -> String {
    order.split('-').take(3).collect::<Vec<_>>().join("-")
}

const ORDER: &str = "SELECT o.id, o.orderNumber, o.profileId, o.quantity, o.customerName, o.customerPhone, o.customerEmail,
        o.totalAmount, o.paymentLink, o.createdAt, p.name AS profile, p.validityValue,
        CAST(p.validityUnit AS CHAR) AS validityUnit
   FROM voucher_orders o JOIN hotspot_profiles p ON p.id = o.profileId
  WHERE o.orderNumber = ? LIMIT 1";

pub(crate) async fn order(
    state: &AppState,
    callback: &Callback,
    amount: Option<i64>,
) -> Result<(), Failure> {
    let pool = &state.pool;
    let number = order_number(&callback.order_id);
    let Some(order) = sqlx::query(ORDER)
        .bind(&number)
        .fetch_optional(pool)
        .await?
    else {
        return Err(Failure::NoOrder(number));
    };
    if callback.status != "settlement" && callback.status != "capture" {
        return Ok(());
    }
    let total: i64 = order.try_get("totalAmount")?;
    if amount.is_some_and(|reported| reported != total) {
        return Err(Failure::AmountMismatch);
    }
    let id: String = order.try_get("id")?;
    let quantity: i64 = order.try_get("quantity")?;
    let buyer = text(&order, "customerName").unwrap_or_default();
    let profile = text(&order, "profile").unwrap_or_default();
    let profile_id: String = order.try_get("profileId")?;
    let now = now_ms();
    let paid_at = callback.paid_at.map_or(now, |at| at.naive_utc());

    let mut tx = pool.begin().await?;
    let flipped = sqlx::query(
        "UPDATE voucher_orders SET status = 'PAID', paidAt = ?, updatedAt = ? WHERE id = ? AND status <> 'PAID'",
    )
    .bind(paid_at)
    .bind(now)
    .bind(&id)
    .execute(&mut *tx)
    .await?;
    if flipped.rows_affected() == 0 {
        return Ok(());
    }
    let mut vouchers: Vec<(String, String)> =
        sqlx::query_as("SELECT id, code FROM hotspot_vouchers WHERE orderId = ?")
            .bind(&id)
            .fetch_all(&mut *tx)
            .await?;
    if vouchers.is_empty() {
        let alphabet: Vec<char> = ALPHABET.chars().collect();
        for _ in 0..quantity {
            let code = loop {
                let code = hotspot_vouchers::draw(&alphabet, 8)?;
                let taken = sqlx::query("SELECT 1 FROM hotspot_vouchers WHERE code = ?")
                    .bind(&code)
                    .fetch_optional(&mut *tx)
                    .await?;
                if taken.is_none() {
                    break code;
                }
            };
            let voucher = uuid::Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO hotspot_vouchers (id, code, batchCode, profileId, orderId, status, createdAt, updatedAt)
                 VALUES (?, ?, ?, ?, ?, 'WAITING', ?, ?)",
            )
            .bind(&voucher)
            .bind(&code)
            .bind(&number)
            .bind(&profile_id)
            .bind(&id)
            .bind(now)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            vouchers.push((voucher, code));
        }
    }
    let category: Option<String> = sqlx::query_scalar(
        "SELECT id FROM transaction_categories WHERE name = 'Pembayaran Hotspot' AND type = 'INCOME' LIMIT 1",
    )
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(category) = category {
        book(
            &mut tx,
            &category,
            total,
            &format!("Voucher {profile} ({quantity}x) - {buyer}"),
            &number,
            "Auto-synced from voucher order payment",
            None,
            now,
        )
        .await?;
    }
    tx.commit().await?;

    // Paid and made; nothing from here on fails the callback.
    push::notify_admins(
        state,
        "payment_received",
        "Pembayaran Diterima",
        &format!(
            "{}Pembayaran Rp {} diterima lewat {}",
            if buyer.is_empty() {
                String::new()
            } else {
                format!("{buyer} - ")
            },
            thousands(total),
            callback.gateway
        ),
        "/admin/invoices",
    )
    .await;
    let ids: Vec<String> = vouchers.iter().map(|(id, _)| id.clone()).collect();
    hotspot_vouchers::publish(state, ids).await;
    let codes: Vec<String> = vouchers.into_iter().map(|(_, code)| code).collect();
    send_codes(state, &order, &codes).await;
    Ok(())
}

/// `{{name}}` filled in, with or without spaces inside; a name nobody knows is taken out.
fn fill(template: &str, values: &[(&str, String)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let inside = &rest[start + 2..];
        let name = inside.find("}}").map(|end| (inside[..end].trim(), end));
        match name {
            Some((name, end))
                if !name.is_empty()
                    && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') =>
            {
                if let Some((_, value)) = values.iter().find(|(key, _)| *key == name) {
                    out.push_str(value);
                }
                rest = &inside[end + 2..];
            }
            // Not a placeholder: the first brace is text.
            _ => {
                out.push('{');
                rest = &rest[start + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `25 Desember 2026 pukul 14.30`, company time.
fn moment(clock: &CompanyClock, instant: NaiveDateTime) -> String {
    let local = clock.local(DateTime::<Utc>::from_naive_utc_and_offset(instant, Utc));
    let month = MONTHS.get(local.month0() as usize).copied().unwrap_or("");
    format!(
        "{:02} {month} {} pukul {:02}.{:02}",
        local.day(),
        local.year(),
        local.hour(),
        local.minute()
    )
}

async fn chosen(pool: &MySqlPool) -> Result<String, sqlx::Error> {
    // Installs seeded at different times named it differently.
    for kind in ["voucher-purchase-success", "voucher-purchase"] {
        let message: Option<String> = sqlx::query_scalar(
            "SELECT message FROM whatsapp_templates WHERE type = ? AND isActive = 1 LIMIT 1",
        )
        .bind(kind)
        .fetch_optional(pool)
        .await?;
        if let Some(message) = message.filter(|m| !m.is_empty()) {
            return Ok(message);
        }
    }
    Ok(PURCHASE.to_owned())
}

async fn send_codes(state: &AppState, order: &MySqlRow, codes: &[String]) {
    let pool = &state.pool;
    let own = |column: &str| text(order, column).unwrap_or_default();
    let phone = own("customerPhone");
    let Some(client) = state.whatsapp.clone().filter(|_| !phone.is_empty()) else {
        return;
    };
    let message = match written(state, order, codes).await {
        Ok(message) => message,
        Err(error) => {
            tracing::warn!(%error, "voucher codes not written for WhatsApp");
            return;
        }
    };
    let pool = pool.clone();
    // The callback never waits for the WhatsApp gateway.
    tokio::spawn(async move {
        if let Err(error) = whatsapp::send_message(&pool, &client, &phone, &message).await {
            tracing::warn!(%error, "voucher codes not sent");
        }
    });
}

async fn written(
    state: &AppState,
    order: &MySqlRow,
    codes: &[String],
) -> Result<String, sqlx::Error> {
    let pool = &state.pool;
    let own = |column: &str| text(order, column).unwrap_or_default();
    let clock = CompanyClock::load(pool, state.fallback_timezone).await?;
    let company = sqlx::query("SELECT name, phone, email, address FROM companies LIMIT 1")
        .fetch_optional(pool)
        .await?;
    let of = |column: &str| {
        company
            .as_ref()
            .and_then(|row| text(row, column))
            .filter(|v| !v.is_empty())
    };
    let value: i32 = order.try_get("validityValue")?;
    let unit = own("validityUnit");
    let label = match unit.as_str() {
        "MINUTES" => "menit",
        "HOURS" => "jam",
        "DAYS" => "hari",
        "MONTHS" => "bulan",
        other => other,
    };
    let duration = format!("{value} {}", label.to_lowercase());
    let total: i64 = order.try_get("totalAmount")?;
    let quantity: i64 = order.try_get("quantity")?;
    let each = (2 * total + quantity.max(1)) / (2 * quantity.max(1));
    let listed = match codes {
        [one] => one.clone(),
        _ => codes
            .iter()
            .enumerate()
            .map(|(i, code)| format!("{}. {code}", i + 1))
            .collect::<Vec<_>>()
            .join("\n"),
    };
    let ends = when(order, "createdAt")
        .map(|made| moment(&clock, made + chrono::Duration::hours(ORDER_HOURS)))
        .unwrap_or_default();
    let number = own("orderNumber");
    Ok(fill(
        &chosen(pool).await?,
        &[
            ("customerName", own("customerName")),
            ("phone", own("customerPhone")),
            ("email", own("customerEmail")),
            ("orderNumber", number.clone()),
            ("orderToken", number),
            ("profileName", own("profile")),
            ("duration", duration.clone()),
            ("validity", duration.clone()),
            ("quantity", quantity.to_string()),
            ("price", format!("Rp {}", thousands(each))),
            ("totalAmount", format!("Rp {}", thousands(total))),
            ("paymentLink", own("paymentLink")),
            ("expiryTime", ends),
            ("purchaseDate", moment(&clock, now_ms())),
            // A voucher's clock starts at first login, so there is no fixed date.
            ("expiryDate", format!("{duration} sejak pertama login")),
            ("voucherCodes", listed),
            (
                "companyName",
                of("name").unwrap_or_else(|| "ISP".to_owned()),
            ),
            (
                "companyPhone",
                of("phone").unwrap_or_else(|| "-".to_owned()),
            ),
            ("companyEmail", of("email").unwrap_or_default()),
            ("companyAddress", of("address").unwrap_or_default()),
            ("customerId", String::new()),
            ("username", String::new()),
            ("address", String::new()),
        ],
    ))
}

#[cfg(test)]
mod tests {
    use super::{fill, order_number};

    #[test]
    fn finds_the_order_in_an_order_id() {
        assert_eq!(
            order_number("EVC-20261225-0001-1798000000000"),
            "EVC-20261225-0001"
        );
        assert_eq!(order_number("EVC-20261225-0001"), "EVC-20261225-0001");
    }

    #[test]
    fn fills_known_names_and_drops_unknown_ones() {
        let values = [("a", "1".to_owned())];
        assert_eq!(
            fill("{{a}} {{ a }} {{b}}. {{ x y }} {{{a}}}", &values),
            "1 1 . {{ x y }} {1}"
        );
    }
}

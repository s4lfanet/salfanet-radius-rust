//! `runAutoRenewal`: a prepaid customer with auto-renewal on, whose expiry is at most three days away, pays the next
//! period from their balance. Charge, expiry, invoices and ledger go in one transaction; a customer who was isolated
//! is let back in afterwards.
//!
//! Every unpaid monthly, renewal and installation bill is charged at its own amount, plus the package price when none
//! of them bills the coming period. A balance that does not cover all of it pays nothing. Top-up and package-change
//! invoices are left alone.

use chrono::{NaiveDateTime, Utc};
use salfanet_domain::period::CompanyClock;
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row, mysql::MySqlRow};

use crate::{
    AppState,
    collector_pay::{after_validity, text},
    collector_setoran::now_ms,
    collector_users::{long_date, render, thousands},
    push::{self, notify_admins},
    router_access, whatsapp,
};

const DAY_MS: i64 = 86_400_000;

pub(crate) struct Outcome {
    renewed: usize,
    skipped: usize,
    total: usize,
    errors: Vec<String>,
}

impl Outcome {
    pub(crate) fn json(&self) -> Value {
        json!({
            "renewed": self.renewed, "skipped": self.skipped,
            "total": self.total, "errors": self.errors,
        })
    }
}

struct Due {
    id: String,
    username: String,
    password: String,
    name: String,
    status: String,
    phone: String,
    balance: i64,
    amount: i64,
    expired_at: Option<NaiveDateTime>,
    plan: String,
    group: String,
    unit: String,
    value: i64,
    router_id: Option<String>,
    auth_mode: String,
}

/// The package price less the customer's discount, plus tax when the package charges it.
fn price(price: i64, discount: i64, ppn_active: bool, rate: f64) -> i64 {
    let base = (price - discount).max(0);
    if ppn_active && rate > 0.0 {
        (base as f64 + base as f64 * rate / 100.0).round() as i64
    } else {
        base
    }
}

struct Bill {
    id: String,
    amount: i64,
    kind: String,
    created: NaiveDateTime,
}

async fn unpaid(pool: &MySqlPool, user_id: &str) -> Result<Vec<Bill>, sqlx::Error> {
    sqlx::query(
        "SELECT id, amount, CAST(invoiceType AS CHAR) AS kind, createdAt FROM invoices
          WHERE userId = ? AND status IN ('PENDING', 'OVERDUE') AND invoiceType IN ('MONTHLY', 'RENEWAL', 'INSTALLATION')",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?
    .iter()
    .map(|row| {
        Ok(Bill {
            id: row.try_get("id")?,
            amount: i64::from(row.try_get::<i32, _>("amount")?),
            kind: text(row, "kind").unwrap_or_default(),
            created: row.try_get("createdAt")?,
        })
    })
    .collect()
}

/// `autoRenewalCharge`: the bills, plus the package price when none of them bills the coming period. A customer's
/// first bill does not: it pays for the period they already have.
fn total(bills: &[Bill], joined: NaiveDateTime, package: i64) -> i64 {
    let billed = bills.iter().any(|b| {
        (b.kind == "MONTHLY" || b.kind == "RENEWAL")
            && (b.created - joined).num_milliseconds().abs() > DAY_MS
    });
    bills.iter().map(|b| b.amount).sum::<i64>() + if billed { 0 } else { package }
}

/// `None` for a customer without a package.
fn due(row: &MySqlRow) -> Result<Option<Due>, sqlx::Error> {
    if text(row, "profile").is_none() {
        return Ok(None);
    }
    let int = |name: &str| {
        row.try_get::<Option<i32>, _>(name)
            .map(|v| i64::from(v.unwrap_or(0)))
    };
    let or_empty = |name: &str| text(row, name).unwrap_or_default();
    let username = or_empty("username");
    let value = int("validityValue")?;
    Ok(Some(Due {
        id: row.try_get("id")?,
        password: or_empty("password"),
        name: text(row, "name")
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| username.clone()),
        username,
        status: or_empty("status"),
        phone: or_empty("phone"),
        balance: int("balance")?,
        amount: price(
            int("price")?,
            int("discount")?,
            row.try_get("ppnActive")?,
            row.try_get::<Option<f64>, _>("rate")?.unwrap_or(0.0),
        ),
        expired_at: row.try_get("expiredAt")?,
        plan: or_empty("plan"),
        group: or_empty("groupName"),
        unit: text(row, "unit")
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| "MONTHS".to_owned()),
        value: if value == 0 { 1 } else { value },
        router_id: text(row, "routerId").filter(|v| !v.is_empty()),
        auth_mode: text(row, "authMode")
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "local".to_owned()),
    }))
}

/// The charge and everything that must agree with it. `false` when the balance no longer covers it, or a bill was
/// paid or cancelled in the meantime.
async fn charge(
    pool: &MySqlPool,
    who: &Due,
    bills: &[Bill],
    expires: NaiveDateTime,
    now: NaiveDateTime,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let taken = sqlx::query(
        "UPDATE pppoe_users SET balance = balance - ?, expiredAt = ?, status = 'active', updatedAt = ?
          WHERE id = ? AND balance >= ?",
    )
    .bind(who.amount)
    .bind(expires)
    .bind(now)
    .bind(&who.id)
    .bind(who.amount)
    .execute(&mut *tx)
    .await?;
    if taken.rows_affected() == 0 {
        return Ok(false);
    }
    for bill in bills {
        let settled = sqlx::query(
            "UPDATE invoices SET status = 'PAID', paidAt = ?, paymentMethod = 'balance', updatedAt = ?
              WHERE id = ? AND status IN ('PENDING', 'OVERDUE')",
        )
        .bind(now)
        .bind(now)
        .bind(&bill.id)
        .execute(&mut *tx)
        .await?;
        if settled.rows_affected() != 1 {
            return Ok(false);
        }
        let amount: i64 = sqlx::query_scalar("SELECT amount FROM invoices WHERE id = ?")
            .bind(&bill.id)
            .fetch_one(&mut *tx)
            .await?;
        crate::payments_ledger::finish_pending(
            &mut tx,
            &bill.id,
            amount,
            Some("balance"),
            "completed",
            now,
        )
        .await?;
    }
    let existing: Option<String> = sqlx::query_scalar(
        "SELECT id FROM transaction_categories WHERE name = 'Subscription' LIMIT 1",
    )
    .fetch_optional(&mut *tx)
    .await?;
    let category = match existing {
        Some(id) => id,
        None => {
            let id = random_id("cat");
            sqlx::query(
                "INSERT INTO transaction_categories (id, name, type, description, createdAt, updatedAt)
                 VALUES (?, 'Subscription', 'INCOME', 'Pembayaran subscription auto-renewal', ?, ?)",
            )
            .bind(&id)
            .bind(now)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            id
        }
    };
    let plan = |or: &'static str| if who.plan.is_empty() { or } else { &who.plan };
    sqlx::query(
        "INSERT INTO transactions (id, categoryId, amount, type, description, date, reference, notes, createdBy, createdAt, updatedAt)
         VALUES (?, ?, ?, 'INCOME', ?, ?, ?, ?, 'system', ?, ?)",
    )
    .bind(random_id("txn"))
    .bind(&category)
    .bind(who.amount)
    .bind(format!("Auto-renewal {} - {}", who.username, plan("profile")))
    .bind(now)
    .bind(format!("AUTO-RENEW-{}-{}", who.id, now.format("%Y-%m-%d")))
    .bind(format!("Auto renewal dari saldo, profile: {}", plan("N/A")))
    .bind(now)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

fn random_id(prefix: &str) -> String {
    let random = uuid::Uuid::new_v4().simple().to_string();
    format!(
        "{prefix}_{}_{}",
        Utc::now().timestamp_millis(),
        random.get(..7).unwrap_or_default()
    )
}

/// The RADIUS rows of a customer who was isolated: password and real group back, the isolation message gone.
async fn restore_radius(pool: &MySqlPool, who: &Due) -> Result<(), sqlx::Error> {
    let nas = who.router_id.as_deref();
    sqlx::query(
        "INSERT INTO radcheck (username, attribute, op, value, nas_identifier)
         VALUES (?, 'Cleartext-Password', ':=', ?, ?) ON DUPLICATE KEY UPDATE value = ?",
    )
    .bind(&who.username)
    .bind(&who.password)
    .bind(nas)
    .bind(&who.password)
    .execute(pool)
    .await?;
    sqlx::query(
        "DELETE FROM radusergroup WHERE username = ? AND (? IS NULL OR nas_identifier = ?)",
    )
    .bind(&who.username)
    .bind(nas)
    .bind(nas)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES (?, ?, 1, ?)",
    )
    .bind(&who.username)
    .bind(&who.group)
    .bind(nas)
    .execute(pool)
    .await?;
    sqlx::query(
        "DELETE FROM radreply WHERE username = ? AND attribute = 'Reply-Message' AND (? IS NULL OR nas_identifier = ?)",
    )
    .bind(&who.username)
    .bind(nas)
    .bind(nas)
    .execute(pool)
    .await?;
    Ok(())
}

/// Lets an isolated customer back in. A failure is logged: the period is paid whatever happens here.
async fn let_back_in(state: &AppState, who: &Due) {
    if let Err(error) = restore_radius(&state.pool, who).await {
        tracing::warn!(%error, username = %who.username, "RADIUS restore after auto-renewal failed");
        return;
    }
    if who.auth_mode == "local" {
        router_access::reopen(
            state,
            router_access::Customer {
                username: &who.username,
                password: &who.password,
                group: &who.group,
                router_id: who.router_id.as_deref(),
                hotspot_if_typed: None,
                kick: true,
            },
        )
        .await;
    }
    router_access::disconnect(state, &who.username).await;
}

async fn whatsapp_receipt(
    state: &AppState,
    who: &Due,
    row: &MySqlRow,
    expires: NaiveDateTime,
    company: &(String, String),
    clock: &CompanyClock,
) {
    let Some(client) = state.whatsapp.as_ref().filter(|_| !who.phone.is_empty()) else {
        return;
    };
    let Some(template) = whatsapp::template(&state.pool, "auto-renewal-success").await else {
        return;
    };
    let or_dash = |name: &str| {
        text(row, name)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "-".to_owned())
    };
    let message = render(
        &template,
        &[
            ("customerName", who.name.clone()),
            ("customerId", or_dash("customer_id")),
            ("username", who.username.clone()),
            ("profileName", or_dash("plan")),
            ("area", or_dash("area")),
            ("address", or_dash("address")),
            ("amount", format!("Rp {}", thousands(who.amount))),
            (
                "newBalance",
                format!("Rp {}", thousands(who.balance - who.amount)),
            ),
            ("expiredDate", long_date(clock, expires)),
            (
                "companyName",
                if company.0.is_empty() {
                    "SALFANET RADIUS".to_owned()
                } else {
                    company.0.clone()
                },
            ),
            ("companyPhone", company.1.clone()),
        ],
    );
    if let Err(error) = whatsapp::send_message(&state.pool, client, &who.phone, &message).await {
        tracing::warn!(%error, "auto-renewal WhatsApp failed");
    }
}

pub(crate) async fn run(state: &AppState) -> Result<Outcome, sqlx::Error> {
    let pool = &state.pool;
    let now = now_ms();
    let company_clock = CompanyClock::load(pool, state.fallback_timezone).await?;
    // The legacy code reads calendar days in `NEXT_PUBLIC_TIMEZONE` and ends a day by the company's zone.
    let day_clock = CompanyClock::new(state.fallback_timezone);
    let rows = sqlx::query(
        "SELECT u.id, u.username, u.password, u.name, u.phone, u.address, u.customer_id,
                CAST(u.status AS CHAR) AS status, u.balance, u.discount, u.expiredAt, u.routerId, u.createdAt,
                p.id AS profile, p.name AS plan, p.groupName, p.price, p.ppnActive,
                CAST(p.ppnRate AS DOUBLE) AS rate, p.validityValue, CAST(p.validityUnit AS CHAR) AS unit,
                a.name AS area, n.authMode
           FROM pppoe_users u
           LEFT JOIN pppoe_profiles p ON p.id = u.profileId
           LEFT JOIN pppoe_areas a ON a.id = u.areaId
           LEFT JOIN nas n ON n.id = u.routerId
          WHERE u.autoRenewal = 1 AND u.subscriptionType = 'PREPAID' AND u.status IN ('active', 'isolated')
            AND u.expiredAt <= ?
          ORDER BY u.id",
    )
    .bind(now + chrono::Duration::days(3))
    .fetch_all(pool)
    .await?;

    let mut outcome = Outcome {
        renewed: 0,
        skipped: 0,
        total: rows.len(),
        errors: Vec::new(),
    };
    for row in &rows {
        let username = text(row, "username").unwrap_or_default();
        let one: Result<bool, sqlx::Error> = async {
            let Some(mut who) = due(row)? else {
                return Ok(false);
            };
            let bills = unpaid(pool, &who.id).await?;
            // From here on `amount` is everything this renewal takes, not the package price alone.
            who.amount = total(&bills, row.try_get("createdAt")?, who.amount);
            if who.balance < who.amount {
                return Ok(false);
            }
            let from = who.expired_at.filter(|e| *e > now).unwrap_or(now);
            let Some(expires) =
                after_validity(&day_clock, &company_clock, from, &who.unit, who.value)
            else {
                return Err(sqlx::Error::Decode("package validity out of range".into()));
            };
            if !charge(pool, &who, &bills, expires, now).await? {
                return Ok(false);
            }

            // Everything from here is best effort: the period is paid.
            if who.status == "isolated" {
                let_back_in(state, &who).await;
            }
            notify_admins(
                state,
                "payment_received",
                "Pembayaran Diterima",
                &format!(
                    "{} - Pembayaran Rp {} diterima lewat auto-renewal",
                    who.name,
                    thousands(who.amount)
                ),
                "/admin/invoices",
            )
            .await;
            let company = sqlx::query("SELECT name, phone FROM companies LIMIT 1")
                .fetch_optional(pool)
                .await?
                .map(|c| {
                    (
                        text(&c, "name").unwrap_or_default(),
                        text(&c, "phone").unwrap_or_default(),
                    )
                })
                .unwrap_or_default();
            whatsapp_receipt(state, &who, row, expires, &company, &company_clock).await;
            let receipt = push::Renewal {
                amount: who.amount,
                plan: &who.plan,
                balance: who.balance - who.amount,
                expires,
                company: &company.0,
                company_phone: &company.1,
            };
            push::auto_renewal(state, &who.id, receipt, &day_clock).await;
            Ok(true)
        }
        .await;
        match one {
            Ok(true) => outcome.renewed += 1,
            Ok(false) => outcome.skipped += 1,
            Err(error) => {
                tracing::error!(%error, %username, "customer not renewed");
                outcome
                    .errors
                    .push(format!("{username}: Internal server error"));
            }
        }
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_charge_takes_the_discount_and_rounds_tax_half_up() {
        assert_eq!(price(150_000, 0, false, 11.0), 150_000);
        assert_eq!(price(100_050, 0, true, 11.0), 111_056);
        assert_eq!(price(100_000, 250_000, true, 11.0), 0);
        assert_eq!(price(100_000, 1_000, true, 0.0), 99_000);
        assert_eq!(price(50, 0, true, 1.0), 51);
    }

    #[test]
    fn bills_are_charged_and_the_package_only_when_the_period_is_not_billed() {
        let joined = NaiveDateTime::default();
        let bill = |amount, kind: &str, days| Bill {
            id: String::new(),
            amount,
            kind: kind.to_owned(),
            created: joined + chrono::Duration::days(days),
        };
        assert_eq!(total(&[], joined, 150), 150);
        assert_eq!(total(&[bill(175, "RENEWAL", 30)], joined, 150), 175);
        assert_eq!(total(&[bill(200, "INSTALLATION", 30)], joined, 150), 350);
        assert_eq!(total(&[bill(100, "MONTHLY", 0)], joined, 150), 250);
    }
}

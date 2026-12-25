//! `POST /api/collector/mark-paid`: a collector settles an unpaid bill in cash or by transfer.
//!
//! Only the database half of the legacy route is here: the invoice, its proof, payment and ledger rows, the
//! customer's new expiry and status, the admin's bell, cancelled ONT tasks and the RADIUS rows of a customer who
//! was cut off. With `RUST_ROUTER_ACCESS_ENABLED=true` it also gives the access back on the router
//! (`router_access`). Not in Rust yet:
//!   - the WhatsApp and e-mail messages, and the account info sent after a first bill,
//!   - every web push to a browser; the phone apps do get theirs.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, Utc};
use salfanet_domain::period::CompanyClock;
use serde_json::{Value, json};
use sqlx::{MySql, MySqlExecutor, MySqlPool, Row, Transaction, mysql::MySqlRow};

use crate::{
    AppState,
    body::{Body, truthy},
    collector::{INTERNAL, signed_in},
    collector_setoran::now_ms,
    collector_users::thousands,
    error::ApiError,
    portal::router_ids,
    push::{self, notify_admins},
    router_access,
};

const DAY_MS: i64 = 86_400_000;
const INCOME_CATEGORY: &str = "Pembayaran PPPoE";

pub(crate) fn text(row: &MySqlRow, name: &str) -> Option<String> {
    row.try_get::<Option<String>, _>(name).ok().flatten()
}

pub(crate) fn when(row: &MySqlRow, name: &str) -> Option<NaiveDateTime> {
    row.try_get::<Option<NaiveDateTime>, _>(name).ok().flatten()
}

fn rejected(status: StatusCode, message: &str) -> ApiError {
    ApiError::Rejected(status, message.to_owned())
}

/// An invoice with its customer and package, for the routes that settle it. Takes the invoice id.
pub(crate) const INVOICE_TO_SETTLE: &str = "SELECT i.id, i.invoiceNumber, i.status, i.amount, i.userId, i.dueDate, i.customerName, i.customerUsername, i.invoiceType,
                i.createdAt AS invoice_created, CAST(i.additionalFees AS CHAR) AS fees,
                u.id AS u_id, u.username, u.password, u.name AS u_name, u.status AS u_status, u.createdAt AS u_created,
                u.expiredAt, u.subscriptionType, u.postpaidIsolirMode, u.billingDay, u.ipAddress, u.areaId, u.routerId,
                p.id AS p_id, p.name AS p_name, p.groupName, p.validityUnit, p.validityValue
           FROM invoices i
           LEFT JOIN pppoe_users u ON u.id = i.userId
           LEFT JOIN pppoe_profiles p ON p.id = u.profileId
          WHERE i.id = ?";

pub(crate) struct Customer {
    pub id: String,
    pub username: String,
    pub password: String,
    pub name: String,
    pub status: String,
    pub created_at: Option<NaiveDateTime>,
    pub expired_at: Option<NaiveDateTime>,
    pub subscription: String,
    pub isolir_mode: String,
    pub billing_day: Option<i64>,
    pub ip_address: Option<String>,
    pub area_id: Option<String>,
    pub router_id: Option<String>,
}

impl Customer {
    /// From a row of [`INVOICE_TO_SETTLE`]; `None` for an invoice without a customer.
    pub(crate) fn of(row: &MySqlRow) -> Option<Self> {
        Some(Self {
            id: text(row, "u_id")?,
            username: text(row, "username").unwrap_or_default(),
            password: text(row, "password").unwrap_or_default(),
            name: text(row, "u_name").unwrap_or_default(),
            status: text(row, "u_status").unwrap_or_default(),
            created_at: when(row, "u_created"),
            expired_at: when(row, "expiredAt"),
            subscription: text(row, "subscriptionType").unwrap_or_default(),
            isolir_mode: text(row, "postpaidIsolirMode").unwrap_or_default(),
            billing_day: row.try_get::<Option<i64>, _>("billingDay").ok().flatten(),
            ip_address: text(row, "ipAddress"),
            area_id: text(row, "areaId"),
            router_id: text(row, "routerId"),
        })
    }
}

pub(crate) struct Plan {
    pub name: String,
    pub group: String,
    pub unit: String,
    pub value: i64,
}

impl Plan {
    pub(crate) fn of(row: &MySqlRow) -> Option<Self> {
        text(row, "p_id").map(|_| Self {
            name: text(row, "p_name").unwrap_or_default(),
            group: text(row, "groupName").unwrap_or_default(),
            unit: text(row, "validityUnit").unwrap_or_default(),
            value: row.try_get::<i64, _>("validityValue").unwrap_or_default(),
        })
    }
}

fn days_in_month(year: i32, month: u32) -> Option<u32> {
    let first = NaiveDate::from_ymd_opt(year, month, 1)?;
    let next = if month == 12 {
        NaiveDate::from_ymd_opt(year.checked_add(1)?, 1, 1)?
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)?
    };
    u32::try_from((next - first).num_days()).ok()
}

fn local_day(clock: &CompanyClock, at: NaiveDateTime) -> NaiveDate {
    clock.today(DateTime::from_naive_utc_and_offset(at, Utc))
}

/// `afterValidity`: a package's validity counted from `from`. Months keep the day, clamped to the month's length.
/// The calendar day is read by `days` (`NEXT_PUBLIC_TIMEZONE`) and the day ends by `clock` (the company's zone), as
/// the legacy code does; the two differ for a company in WITA or WIT on a server set to Jakarta.
pub(crate) fn after_validity(
    days: &CompanyClock,
    clock: &CompanyClock,
    from: NaiveDateTime,
    unit: &str,
    value: i64,
) -> Option<NaiveDateTime> {
    if unit == "MONTHS" {
        let day = local_day(days, from);
        let index = i64::from(day.month0()) + value;
        let year = day
            .year()
            .checked_add(i32::try_from(index.div_euclid(12)).ok()?)?;
        let month = u32::try_from(index.rem_euclid(12)).ok()? + 1;
        let last = days_in_month(year, month)?;
        return clock.end_of_day(NaiveDate::from_ymd_opt(year, month, day.day().min(last))?);
    }
    let unit_ms = match unit {
        "DAYS" => DAY_MS,
        "HOURS" => 3_600_000,
        _ => 60_000,
    };
    from.checked_add_signed(Duration::milliseconds(value.checked_mul(unit_ms)?))
}

/// `postpaidDueDate`: the billing day of a month, clamped to the month's length, at the end of that day.
fn postpaid_due_date(
    clock: &CompanyClock,
    year: i32,
    month: u32,
    billing_day: Option<i64>,
) -> Option<NaiveDateTime> {
    let last = i64::from(days_in_month(year, month)?);
    let day = u32::try_from(billing_day.unwrap_or(1).clamp(1, last)).ok()?;
    clock.end_of_day(NaiveDate::from_ymd_opt(year, month, day)?)
}

/// `isolirDateAfterPayment` for a POSTPAID customer on DUE_DATE: the next billing day, counted from the invoice's
/// due date when it is paid early.
pub(crate) fn isolir_date_after_payment(
    days: &CompanyClock,
    clock: &CompanyClock,
    billing_day: Option<i64>,
    invoice_due: Option<NaiveDateTime>,
    now: NaiveDateTime,
) -> Option<NaiveDateTime> {
    let from = local_day(days, invoice_due.filter(|d| *d > now).unwrap_or(now));
    let this_month = postpaid_due_date(clock, from.year(), from.month(), billing_day)?;
    if local_day(days, this_month).day() > from.day() {
        return Some(this_month);
    }
    if from.month() == 12 {
        postpaid_due_date(clock, from.year().checked_add(1)?, 1, billing_day)
    } else {
        postpaid_due_date(clock, from.year(), from.month() + 1, billing_day)
    }
}

/// `expiryAfterPayment`: the date a payment gives, when it is not a first-period invoice.
pub(crate) fn expiry_after_payment(
    days: &CompanyClock,
    clock: &CompanyClock,
    customer: &Customer,
    plan: &Plan,
    invoice_due: Option<NaiveDateTime>,
    now: NaiveDateTime,
) -> Option<NaiveDateTime> {
    if customer.subscription == "POSTPAID" {
        if customer.isolir_mode == "PAYMENT_DATE" {
            return after_validity(days, clock, now, &plan.unit, plan.value);
        }
        if customer.isolir_mode == "DUE_DATE" {
            return isolir_date_after_payment(days, clock, customer.billing_day, invoice_due, now);
        }
    }
    let from = customer.expired_at.filter(|e| *e > now).unwrap_or(now);
    after_validity(days, clock, from, &plan.unit, plan.value)
}

/// `expiryForInvoicePayment`: the date paying this invoice gives its customer.
pub(crate) async fn expiry_for_payment(
    db: impl MySqlExecutor<'_>,
    state: &AppState,
    clock: &CompanyClock,
    customer: &Customer,
    plan: &Plan,
    invoice: &MySqlRow,
    now: NaiveDateTime,
) -> Result<Option<NaiveDateTime>, sqlx::Error> {
    if is_first_period(db, customer, invoice, now).await? {
        return Ok(customer.expired_at);
    }
    let days = CompanyClock::new(state.fallback_timezone);
    let due = when(invoice, "dueDate");
    expiry_after_payment(&days, clock, customer, plan, due, now)
        .map(Some)
        .ok_or_else(|| sqlx::Error::Protocol("the new expiry is out of range".into()))
}

/// `isFirstPeriodInvoice`: the customer's first bill, raised with the account, which must keep the expiry they were
/// created with.
async fn is_first_period(
    db: impl MySqlExecutor<'_>,
    customer: &Customer,
    invoice: &MySqlRow,
    now: NaiveDateTime,
) -> Result<bool, sqlx::Error> {
    if customer.expired_at.is_none_or(|e| e <= now) {
        return Ok(false);
    }
    let invoice_id = text(invoice, "id").unwrap_or_default();
    let created = when(invoice, "invoice_created");
    let (others,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM invoices WHERE userId = ? AND id <> ? AND (status = 'PAID' OR createdAt < ?)",
    )
    .bind(&customer.id)
    .bind(&invoice_id)
    .bind(created)
    .fetch_one(db)
    .await?;
    if others > 0 {
        return Ok(false);
    }
    if text(invoice, "invoiceType").as_deref() == Some("INSTALLATION") {
        return Ok(true);
    }
    Ok(match (created, customer.created_at) {
        (Some(a), Some(b)) => (a - b).num_milliseconds().abs() <= DAY_MS,
        _ => false,
    })
}

pub(crate) fn scope_matches(
    area: Option<&str>,
    routers: &[String],
    user_area: Option<&str>,
    user_router: Option<&str>,
) -> bool {
    let area = area.filter(|a| !a.is_empty());
    if area.is_none() && routers.is_empty() {
        return false;
    }
    if let Some(a) = area
        && user_area != Some(a)
    {
        return false;
    }
    if !routers.is_empty() {
        return user_router.is_some_and(|r| routers.iter().any(|x| x == r));
    }
    true
}

/// `getCollectorScope` + `inScope` for a customer's area and router.
pub(crate) async fn scope_allows(
    pool: &MySqlPool,
    collector_id: &str,
    user_area: Option<&str>,
    user_router: Option<&str>,
) -> Result<bool, sqlx::Error> {
    let account = sqlx::query(
        "SELECT area_id, CAST(collector_router_ids AS CHAR) AS routers FROM admin_users WHERE id = ?",
    )
    .bind(collector_id)
    .fetch_optional(pool)
    .await?;
    Ok(account.is_some_and(|row| {
        scope_matches(
            text(&row, "area_id").as_deref(),
            &router_ids(text(&row, "routers")),
            user_area,
            user_router,
        )
    }))
}

/// `POST /api/collector/mark-paid`
pub async fn mark_paid(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let collector = signed_in(&state, &headers).await?;
    let fail = |_: sqlx::Error| ApiError::Failed(INTERNAL);
    let body = Body::parse(&bytes).ok_or(ApiError::Failed(INTERNAL))?;
    if !body.has("invoiceId") {
        return Err(rejected(StatusCode::BAD_REQUEST, "Invoice ID is required"));
    }
    let Some(invoice_id) = body.get("invoiceId").and_then(Value::as_str) else {
        return Err(ApiError::Failed(INTERNAL));
    };
    let method_field = body.get("paymentMethod").filter(|v| truthy(v));
    let proof_field = body.get("collectorProof").filter(|v| truthy(v));

    let invoice = sqlx::query(INVOICE_TO_SETTLE)
        .bind(invoice_id)
        .fetch_optional(&state.pool)
        .await
        .map_err(fail)?;
    let Some(invoice) = invoice else {
        return Err(rejected(StatusCode::NOT_FOUND, "Invoice tidak ditemukan"));
    };
    if text(&invoice, "status").as_deref() == Some("PAID") {
        return Err(rejected(StatusCode::BAD_REQUEST, "Invoice sudah lunas"));
    }
    let Some(customer) = Customer::of(&invoice) else {
        return Err(rejected(
            StatusCode::BAD_REQUEST,
            "Invoice tidak terhubung ke pelanggan",
        ));
    };
    let plan = Plan::of(&invoice);

    // A collector may only settle bills of customers in their own area and routers.
    let allowed = scope_allows(
        &state.pool,
        &collector.id,
        customer.area_id.as_deref(),
        customer.router_id.as_deref(),
    )
    .await
    .map_err(fail)?;
    if !allowed {
        return Err(rejected(
            StatusCode::FORBIDDEN,
            "Pelanggan ini bukan di area atau router Anda",
        ));
    }

    let method = method_field.map_or(Some("cash"), Value::as_str);
    // A transfer is only final once an admin has seen the receipt.
    if method == Some("transfer") && proof_field.is_none() {
        return Err(rejected(
            StatusCode::BAD_REQUEST,
            "Bukti transfer wajib diunggah. Jika memakai aplikasi, perbarui ke versi terbaru.",
        ));
    }
    // A value of another type, or one too long for the column, is refused by the legacy database layer: a 500.
    let proof = match proof_field {
        None => None,
        Some(Value::String(s)) => Some(s.as_str()),
        Some(_) => return Err(ApiError::Failed(INTERNAL)),
    };
    let method = match method {
        Some(m) if m.chars().count() <= 20 => m,
        _ => return Err(ApiError::Failed(INTERNAL)),
    };

    let was_disabled = ["isolated", "suspended", "blocked", "stop"]
        .contains(&customer.status.to_lowercase().as_str());
    let new_status = if was_disabled {
        "active".to_owned()
    } else {
        Some(customer.status.to_lowercase())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "active".to_owned())
    };

    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(fail)?;
    let mut new_expiry = customer.expired_at;
    if let Some(plan) = &plan {
        new_expiry = expiry_for_payment(
            &state.pool,
            &state,
            &clock,
            &customer,
            plan,
            &invoice,
            now_ms(),
        )
        .await
        .map_err(fail)?;
    }

    let amount = invoice.try_get::<i64, _>("amount").unwrap_or_default();
    let number = text(&invoice, "invoiceNumber").unwrap_or_default();
    let customer_username = text(&invoice, "customerUsername").unwrap_or_default();
    let paid_at = now_ms();
    let display_name = if customer.name.is_empty() {
        customer.username.clone()
    } else {
        customer.name.clone()
    };

    let mut tx = state.pool.begin().await.map_err(fail)?;
    let flipped = sqlx::query(
        "UPDATE invoices SET status = 'PAID', paidAt = ?, paid_by_id = ?, paymentMethod = ?, collectorProof = ?, updatedAt = ?
          WHERE id = ? AND status <> 'PAID'",
    )
    .bind(paid_at)
    .bind(&collector.id)
    .bind(method)
    .bind(proof)
    .bind(paid_at)
    .bind(invoice_id)
    .execute(&mut *tx)
    .await
    .map_err(fail)?;
    if flipped.rows_affected() == 0 {
        // Someone else settled it between the check and now; nothing of ours is kept.
        drop(tx);
        return Err(rejected(StatusCode::BAD_REQUEST, "Invoice sudah lunas"));
    }

    if let (true, Some(proof)) = (method == "transfer", proof) {
        let pending: Option<(String,)> = sqlx::query_as(
            "SELECT id FROM payment_proofs WHERE invoice_id = ? AND status = 'pending' LIMIT 1",
        )
        .bind(invoice_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(fail)?;
        if pending.is_none() {
            sqlx::query(
                "INSERT INTO payment_proofs (id, invoice_id, username, amount, proofImage, status, collector_id, createdAt)
                 VALUES (?, ?, ?, ?, ?, 'pending', ?, ?)",
            )
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(invoice_id)
            .bind(&customer_username)
            .bind(amount)
            .bind(proof)
            .bind(&collector.id)
            .bind(paid_at)
            .execute(&mut *tx)
            .await
            .map_err(fail)?;
        }
    }

    let by_collector = format!("collector_{method}");
    crate::payments_ledger::finish_pending(
        &mut tx,
        invoice_id,
        amount,
        Some(&by_collector),
        "completed",
        paid_at,
    )
    .await
    .map_err(fail)?;
    let payment: Option<(String,)> =
        sqlx::query_as("SELECT id FROM payments WHERE invoiceId = ? LIMIT 1")
            .bind(invoice_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(fail)?;
    if payment.is_none() {
        sqlx::query(
            "INSERT INTO payments (id, invoiceId, amount, method, status, paidAt, createdAt)
             VALUES (?, ?, ?, ?, 'completed', ?, ?)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(invoice_id)
        .bind(amount)
        .bind(by_collector)
        .bind(paid_at)
        .bind(paid_at)
        .execute(&mut *tx)
        .await
        .map_err(fail)?;
    }

    let how = if method == "cash" { "tunai" } else { method };
    let by = if collector.name.is_empty() {
        &collector.id
    } else {
        &collector.name
    };
    record_income(
        &mut tx,
        Income {
            invoice: &number,
            amount,
            plan: plan.as_ref().map(|p| p.name.as_str()),
            customer: &display_name,
            notes: &format!("Dibayar {how} lewat kolektor {by}"),
            by: Some(&collector.id),
            at: paid_at,
        },
    )
    .await
    .map_err(fail)?;

    sqlx::query("UPDATE pppoe_users SET expiredAt = ?, status = ?, updatedAt = ? WHERE id = ?")
        .bind(new_expiry)
        .bind(&new_status)
        .bind(paid_at)
        .bind(&customer.id)
        .execute(&mut *tx)
        .await
        .map_err(fail)?;
    tx.commit().await.map_err(fail)?;

    // What follows is best effort in the legacy route too: the bill is paid whatever happens here.
    notify_admins(
        &state,
        "payment_received",
        "Pembayaran Diterima",
        &format!(
            "{display_name} - Pembayaran Rp {} diterima lewat collector_{method}",
            thousands(amount)
        ),
        &format!("/admin/invoices?id={invoice_id}"),
    )
    .await;
    push::payment_success(
        &state,
        &customer.id,
        &push::Settled {
            invoice: &number,
            amount,
            plan: plan.as_ref().map(|p| p.name.as_str()),
            expires: new_expiry,
            company: None,
        },
        &clock,
    )
    .await;

    if !customer_username.is_empty() {
        cancel_ont_tasks(&state, &customer_username).await;
    }
    if was_disabled && let Some(plan) = &plan {
        match restore_radius(&state.pool, &customer, &plan.group, true).await {
            Ok(()) => {
                router_access::reopen(
                    &state,
                    router_access::Customer {
                        username: &customer.username,
                        password: &customer.password,
                        group: &plan.group,
                        router_id: customer.router_id.as_deref(),
                        hotspot_if_typed: Some(&customer.id),
                        kick: true,
                    },
                )
                .await;
                router_access::disconnect(&state, &customer.username).await;
            }
            Err(error) => {
                tracing::warn!(%error, "RADIUS restore after a collector payment failed");
            }
        }
    }

    Ok(Json(json!({
        "success": true,
        "message": if method == "transfer" {
            "Invoice ditandai lunas. Bukti transfer menunggu verifikasi admin."
        } else {
            "Invoice berhasil ditandai lunas"
        },
    })))
}

pub(crate) struct Income<'a> {
    pub invoice: &'a str,
    pub amount: i64,
    pub plan: Option<&'a str>,
    pub customer: &'a str,
    pub notes: &'a str,
    pub by: Option<&'a str>,
    pub at: NaiveDateTime,
}

/// `recordInvoiceIncome`: one ledger row per invoice, under either spelling of its reference.
pub(crate) async fn record_income(
    tx: &mut Transaction<'_, MySql>,
    income: Income<'_>,
) -> Result<(), sqlx::Error> {
    let reference = format!("INV-{}", income.invoice);
    let booked: Option<(String,)> =
        sqlx::query_as("SELECT id FROM transactions WHERE reference IN (?, ?) LIMIT 1")
            .bind(&reference)
            .bind(income.invoice)
            .fetch_optional(&mut **tx)
            .await?;
    if booked.is_some() {
        return Ok(());
    }
    let category: Option<(String,)> = sqlx::query_as(
        "SELECT id FROM transaction_categories WHERE name = ? AND type = 'INCOME' LIMIT 1",
    )
    .bind(INCOME_CATEGORY)
    .fetch_optional(&mut **tx)
    .await?;
    let category = match category {
        Some((id,)) => id,
        None => {
            sqlx::query(
                "INSERT INTO transaction_categories (id, name, type, description, isActive, createdAt, updatedAt)
                 VALUES ('cat-income-pppoe', ?, 'INCOME', 'Pendapatan dari pembayaran pelanggan PPPoE bulanan', 1, ?, ?)
                 ON DUPLICATE KEY UPDATE id = id",
            )
            .bind(INCOME_CATEGORY)
            .bind(income.at)
            .bind(income.at)
            .execute(&mut **tx)
            .await?;
            "cat-income-pppoe".to_owned()
        }
    };
    let plan = income.plan.filter(|n| !n.is_empty()).unwrap_or("PPPoE");
    sqlx::query(
        "INSERT INTO transactions (id, categoryId, type, amount, description, date, reference, notes, createdBy, createdAt, updatedAt)
         VALUES (?, ?, 'INCOME', ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(category)
    .bind(income.amount)
    .bind(format!("Pembayaran {plan} - {}", income.customer))
    .bind(income.at)
    .bind(&reference)
    .bind(income.notes)
    .bind(income.by)
    .bind(income.at)
    .bind(income.at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// `cancelPendingOntTasksForPaidUser`: nobody should be sent to pull the ONT of a customer who has just paid.
pub(crate) async fn cancel_ont_tasks(state: &AppState, username: &str) {
    let pool = &state.pool;
    let tasks = sqlx::query(
        "SELECT assigned_technician_id, assigned_collector_id FROM ont_removal_tasks WHERE username = ? AND status = 'PENDING'",
    )
    .bind(username)
    .fetch_all(pool)
    .await;
    let Ok(tasks) = tasks else {
        return;
    };
    if tasks.is_empty() {
        return;
    }
    let now = now_ms();
    let cancelled = sqlx::query(
        "UPDATE ont_removal_tasks SET status = 'CANCELLED', cancelReason = 'Pelanggan melunasi tagihan',
                cancelled_by = 'system', cancelledAt = ?, updatedAt = ?
          WHERE username = ? AND status = 'PENDING'",
    )
    .bind(now)
    .bind(now)
    .bind(username)
    .execute(pool)
    .await;
    if cancelled.is_err() {
        return;
    }
    for task in &tasks {
        let message = format!(
            "Tugas cabut ONT untuk {username} dibatalkan otomatis karena pelanggan melunasi tagihan."
        );
        push::ont_task_cancelled(state, task, &message).await;
    }
}

/// The RADIUS half of re-activating a customer who was cut off: the forced reject goes, the password and the real
/// group come back, and so does the fixed address. A customer who was not cut off and only changes package keeps their
/// own reject and message rows. Every row is scoped to the customer's router when they have one.
pub(crate) async fn restore_radius(
    pool: &MySqlPool,
    customer: &Customer,
    group: &str,
    was_cut_off: bool,
) -> Result<(), sqlx::Error> {
    let nas = customer.router_id.as_deref();
    let blocks: &[&str] = if was_cut_off {
        &["Auth-Type", "NAS-IP-Address"]
    } else {
        &[]
    };
    for attribute in blocks {
        sqlx::query(
            "DELETE FROM radcheck WHERE username = ? AND attribute = ? AND (? IS NULL OR nas_identifier = ?)",
        )
        .bind(&customer.username)
        .bind(attribute)
        .bind(nas)
        .bind(nas)
        .execute(pool)
        .await?;
    }
    sqlx::query(
        "INSERT INTO radcheck (username, attribute, op, value, nas_identifier)
         VALUES (?, 'Cleartext-Password', ':=', ?, ?) ON DUPLICATE KEY UPDATE value = ?",
    )
    .bind(&customer.username)
    .bind(&customer.password)
    .bind(nas)
    .bind(&customer.password)
    .execute(pool)
    .await?;
    sqlx::query(
        "DELETE FROM radusergroup WHERE username = ? AND (? IS NULL OR nas_identifier = ?)",
    )
    .bind(&customer.username)
    .bind(nas)
    .bind(nas)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO radusergroup (username, groupname, priority, nas_identifier)
         VALUES (?, ?, 1, ?) ON DUPLICATE KEY UPDATE groupname = ?",
    )
    .bind(&customer.username)
    .bind(group)
    .bind(nas)
    .bind(group)
    .execute(pool)
    .await?;
    if was_cut_off {
        sqlx::query(
        "DELETE FROM radreply WHERE username = ? AND attribute = 'Reply-Message' AND (? IS NULL OR nas_identifier = ?)",
    )
    .bind(&customer.username)
    .bind(nas)
    .bind(nas)
    .execute(pool)
    .await?;
    }
    sqlx::query(
        "DELETE FROM radreply WHERE username = ? AND attribute = 'Framed-IP-Address' AND (? IS NULL OR nas_identifier = ?)",
    )
    .bind(&customer.username)
    .bind(nas)
    .bind(nas)
    .execute(pool)
    .await?;
    if let Some(ip) = customer.ip_address.as_deref().filter(|ip| !ip.is_empty()) {
        sqlx::query(
            "INSERT INTO radreply (username, attribute, op, value, nas_identifier)
             VALUES (?, 'Framed-IP-Address', ':=', ?, ?) ON DUPLICATE KEY UPDATE value = ?",
        )
        .bind(&customer.username)
        .bind(ip)
        .bind(nas)
        .bind(ip)
        .execute(pool)
        .await?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn clock() -> CompanyClock {
        CompanyClock::new(chrono_tz::Asia::Jakarta)
    }

    fn at(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f").unwrap()
    }

    #[test]
    fn months_keep_the_day_and_clamp() {
        // 31 January + 1 month is the end of 28 February in Jakarta: 16:59:59.999 UTC.
        let got =
            after_validity(&clock(), &clock(), at("2026-01-31 03:00:00"), "MONTHS", 1).unwrap();
        assert_eq!(got, at("2026-02-28 16:59:59.999"));
        let got =
            after_validity(&clock(), &clock(), at("2026-11-15 03:00:00"), "MONTHS", 3).unwrap();
        assert_eq!(got, at("2027-02-15 16:59:59.999"));
        // 17:30 UTC is already the next day in Jakarta.
        let got =
            after_validity(&clock(), &clock(), at("2026-01-30 17:30:00"), "MONTHS", 1).unwrap();
        assert_eq!(got, at("2026-02-28 16:59:59.999"));
    }

    #[test]
    fn the_day_is_read_in_one_zone_and_ended_in_the_other() {
        let company = CompanyClock::new(chrono_tz::Asia::Jayapura);
        // 16:00 UTC on 10 January is the 11th in Jayapura but still the 10th in Jakarta.
        let from = at("2026-01-10 16:00:00");
        let got = after_validity(&clock(), &company, from, "MONTHS", 1).unwrap();
        assert_eq!(got, at("2026-02-10 14:59:59.999"));
        let got =
            isolir_date_after_payment(&clock(), &company, Some(11), Some(from), from).unwrap();
        assert_eq!(got, at("2026-01-11 14:59:59.999"));
    }

    #[test]
    fn short_validities_add_time() {
        let from = at("2026-01-01 00:00:00");
        assert_eq!(
            after_validity(&clock(), &clock(), from, "DAYS", 2).unwrap(),
            at("2026-01-03 00:00:00")
        );
        assert_eq!(
            after_validity(&clock(), &clock(), from, "HOURS", 5).unwrap(),
            at("2026-01-01 05:00:00")
        );
        assert_eq!(
            after_validity(&clock(), &clock(), from, "MINUTES", 90).unwrap(),
            at("2026-01-01 01:30:00")
        );
    }

    #[test]
    fn isolir_date_is_the_next_billing_day() {
        let now = at("2026-11-01 03:00:00");
        // Paying the 5 November bill on 1 November: counted from its due date, so 5 December, not 5 November.
        let due = Some(at("2026-11-05 16:59:59.999"));
        let got = isolir_date_after_payment(&clock(), &clock(), Some(5), due, now).unwrap();
        assert_eq!(got, at("2026-12-05 16:59:59.999"));
        let late = Some(at("2026-10-05 16:59:59.999"));
        let got = isolir_date_after_payment(&clock(), &clock(), Some(5), late, now).unwrap();
        assert_eq!(got, at("2026-11-05 16:59:59.999"));
        // After the billing day it is next month, and December rolls into January.
        let after = at("2026-12-20 03:00:00");
        let got = isolir_date_after_payment(&clock(), &clock(), Some(5), None, after).unwrap();
        assert_eq!(got, at("2027-01-05 16:59:59.999"));
        // A billing day past the month's end is clamped.
        let got = isolir_date_after_payment(
            &clock(),
            &clock(),
            Some(31),
            None,
            at("2026-02-10 03:00:00"),
        )
        .unwrap();
        assert_eq!(got, at("2026-02-28 16:59:59.999"));
        assert_eq!(
            postpaid_due_date(&clock(), 2026, 4, None).unwrap(),
            at("2026-04-01 16:59:59.999")
        );
    }

    fn customer(area: Option<&str>, router: Option<&str>) -> Customer {
        Customer {
            id: "u".into(),
            username: "u".into(),
            password: "x".into(),
            name: "U".into(),
            status: "active".into(),
            created_at: None,
            expired_at: None,
            subscription: "PREPAID".into(),
            isolir_mode: "DUE_DATE".into(),
            billing_day: None,
            ip_address: None,
            area_id: area.map(str::to_owned),
            router_id: router.map(str::to_owned),
        }
    }

    fn in_scope(area: Option<&str>, routers: &[String], customer: &Customer) -> bool {
        scope_matches(
            area,
            routers,
            customer.area_id.as_deref(),
            customer.router_id.as_deref(),
        )
    }

    #[test]
    fn scope_needs_area_and_router_when_both_are_set() {
        let routers = vec!["r1".to_owned()];
        assert!(in_scope(Some("a"), &[], &customer(Some("a"), None)));
        assert!(!in_scope(Some("a"), &[], &customer(Some("b"), None)));
        assert!(in_scope(None, &routers, &customer(None, Some("r1"))));
        assert!(!in_scope(None, &routers, &customer(None, None)));
        assert!(!in_scope(
            Some("a"),
            &routers,
            &customer(Some("a"), Some("r2"))
        ));
        assert!(in_scope(
            Some("a"),
            &routers,
            &customer(Some("a"), Some("r1"))
        ));
        // Nothing assigned: no one.
        assert!(!in_scope(None, &[], &customer(Some("a"), Some("r1"))));
        assert!(!in_scope(Some(""), &[], &customer(Some(""), None)));
    }
}

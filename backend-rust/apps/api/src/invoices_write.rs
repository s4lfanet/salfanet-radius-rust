//! Bills written by an admin: `POST`, `PUT` and `DELETE /api/invoices`, `POST /api/invoices/generate`,
//! `POST /api/invoices/send-reminder`, and the public `GET /api/invoices/check`.
//!
//! Marking a bill paid settles everything about it in one transaction (the legacy route writes step by step, so a
//! failure halfway leaves a paid bill with an unextended customer). RADIUS rows, router and messages follow it.
//! Not in Rust yet: the confirmation e-mail and the browser push.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use axum::{
    Json,
    body::Bytes,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime};
use salfanet_domain::{invoices, period::CompanyClock};
use serde_json::{Value, json};
use sqlx::{MySql, QueryBuilder, Row, Transaction, mysql::MySqlRow};

use crate::{
    AppState,
    admin::{failed, require},
    billing_messages::{self, Paid, Reminder},
    body::{Body, truthy},
    collector::iso,
    collector_pay::{
        Customer, INVOICE_TO_SETTLE, Plan, expiry_for_payment, restore_radius, scope_matches, text,
        when,
    },
    collector_send::payment_token,
    collector_setoran::now_ms,
    collector_users::thousands,
    error::ApiError,
    invoice_generate::{Calendar, billing_date, hex, last_of, random, row_id, with_tax},
    js_date::parse_js_date,
    portal::router_ids,
    pppoe_update::shown,
    push,
    query::Params,
    router_access, whatsapp,
};

const LOCALHOST: &str = "http://localhost:3000";

fn refuse(status: StatusCode, message: &str) -> ApiError {
    ApiError::Rejected(status, message.to_owned())
}

fn bad(message: &str) -> ApiError {
    refuse(StatusCode::BAD_REQUEST, message)
}

/// `INV-YYYYMMDD-XXXXXX`
pub(crate) fn invoice_number(state: &AppState, now: NaiveDateTime) -> Result<String, sqlx::Error> {
    let today = CompanyClock::new(state.fallback_timezone).today(now.and_utc());
    Ok(format!(
        "INV-{}-{}",
        today.format("%Y%m%d"),
        hex(&random::<3>()?).to_uppercase()
    ))
}

/// The address customers pay at: the company's own, unless it is a localhost one and the request came in by name.
pub(crate) fn base_url(configured: Option<String>, headers: &HeaderMap) -> String {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty())
    };
    let configured = configured.filter(|url| !url.is_empty());
    let public = |url: &String| !url.contains("localhost");
    if let Some(url) = configured.clone().filter(public) {
        return url;
    }
    let asked = header("x-forwarded-host")
        .or_else(|| header("host"))
        .map(|host| format!("{}://{host}", header("x-forwarded-proto").unwrap_or("http")));
    asked
        .filter(public)
        .or(configured)
        .unwrap_or_else(|| LOCALHOST.to_owned())
}

pub(crate) async fn company_url(state: &AppState) -> Result<Option<String>, sqlx::Error> {
    Ok(
        sqlx::query_scalar::<_, Option<String>>("SELECT baseUrl FROM companies LIMIT 1")
            .fetch_optional(&state.pool)
            .await?
            .flatten()
            .filter(|url| !url.is_empty()),
    )
}

// ── Create ──

/// `POST /api/invoices`: `{ userId, amount, dueDate? }`
pub async fn create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    const FAILED: &str = "Failed to create invoice";
    require(&state, &headers, &["invoices.create"]).await?;
    let fail = failed(FAILED);
    let body = Body::parse(&bytes).ok_or(ApiError::Failed(FAILED))?;
    if !body.has("userId") || !body.has("amount") {
        return Err(bad("User ID and amount are required"));
    }
    let user_id = body
        .get("userId")
        .and_then(Value::as_str)
        .ok_or(ApiError::Failed(FAILED))?;
    let user = sqlx::query("SELECT name, phone, username FROM pppoe_users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(&state.pool)
        .await
        .map_err(&fail)?
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "User not found"))?;
    let amount = body
        .get("amount")
        .and_then(whole)
        .ok_or(ApiError::Failed(FAILED))?;
    let now = now_ms();
    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(&fail)?;
    let due = match body.get("dueDate").filter(|v| truthy(v)) {
        Some(value) => parse_js_date(value, server_offset(&state))
            .ok_or(ApiError::Failed(FAILED))?
            .naive_utc(),
        None => now + Duration::days(7),
    };
    let token = payment_token();
    let link = format!(
        "{}/pay/{token}",
        base_url(company_url(&state).await.map_err(&fail)?, &headers)
    );
    let id = uuid::Uuid::new_v4().to_string();
    let number = invoice_number(&state, now).map_err(&fail)?;
    sqlx::query(
        "INSERT INTO invoices (id, invoiceNumber, userId, customerName, customerPhone, customerUsername, amount,
            baseAmount, dueDate, status, paymentToken, paymentLink, createdAt, updatedAt)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'PENDING', ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&number)
    .bind(user_id)
    .bind(text(&user, "name"))
    .bind(text(&user, "phone"))
    .bind(text(&user, "username"))
    .bind(amount)
    .bind(amount)
    .bind(due)
    .bind(&token)
    .bind(&link)
    .bind(now)
    .bind(now)
    .execute(&state.pool)
    .await
    .map_err(&fail)?;
    let bill = push::Billed {
        invoice: &number,
        amount: amount.into(),
        plan: None,
        due,
    };
    push::invoice_created(&state, user_id, bill, &clock).await;
    let invoice = invoices::with_contact(&state.pool, &id)
        .await
        .map_err(&fail)?;
    Ok((StatusCode::CREATED, Json(json!({ "invoice": invoice }))).into_response())
}

/// A JSON number the 32-bit column takes. Prisma refuses text and cuts a fraction off.
fn whole(value: &Value) -> Option<i32> {
    value
        .as_f64()
        .map(f64::trunc)
        .filter(|n| *n >= f64::from(i32::MIN) && *n <= f64::from(i32::MAX))
        .map(|n| n as i32)
}

/// The offset a date and time without a zone is read with.
pub(crate) fn server_offset(state: &AppState) -> Duration {
    CompanyClock::new(state.fallback_timezone).offset()
}

// ── Delete ──

/// `DELETE /api/invoices?id=` or `?ids=a,b`: the bill, its payments and its ledger rows.
pub async fn remove(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["invoices.delete"]).await?;
    let fail = failed("Failed to delete invoice");
    let params = Params::parse(raw.as_deref());
    if let Some(ids) = params.non_empty("ids") {
        let ids: Vec<String> = ids
            .split(',')
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty())
            .collect();
        if ids.is_empty() {
            return Err(bad("No valid IDs provided"));
        }
        let count = delete(&state, &ids).await.map_err(&fail)?;
        return Ok(Json(json!({
            "success": true,
            "message": format!("{count} invoice(s) deleted"),
            "deletedCount": count,
        })));
    }
    let Some(id) = params.non_empty("id") else {
        return Err(bad("Invoice ID or IDs are required"));
    };
    if delete(&state, &[id]).await.map_err(&fail)? == 0 {
        return Err(refuse(StatusCode::NOT_FOUND, "Invoice not found"));
    }
    Ok(Json(
        json!({ "success": true, "message": "Invoice deleted successfully" }),
    ))
}

async fn delete(state: &AppState, ids: &[String]) -> Result<u64, sqlx::Error> {
    let mut tx = state.pool.begin().await?;
    let mut count = 0;
    for ids in ids.chunks(500) {
        let numbers: Vec<String> = listed("SELECT invoiceNumber FROM invoices WHERE id IN (", ids)
            .build_query_scalar()
            .fetch_all(&mut *tx)
            .await?;
        if numbers.is_empty() {
            continue;
        }
        for sql in [
            "DELETE FROM payments WHERE invoiceId IN (",
            "DELETE FROM manual_payments WHERE invoiceId IN (",
            "DELETE FROM payment_proofs WHERE invoice_id IN (",
            "DELETE FROM invoice_addons WHERE invoice_id IN (",
            "DELETE FROM payment_attempts WHERE invoiceId IN (",
        ] {
            listed(sql, ids).build().execute(&mut *tx).await?;
        }
        let mut detach =
            QueryBuilder::new("UPDATE registration_requests SET invoiceId = NULL, updatedAt = ");
        detach.push_bind(now_ms()).push(" WHERE invoiceId IN (");
        push_list(&mut detach, ids);
        detach.build().execute(&mut *tx).await?;
        listed(
            "UPDATE qris_pending SET invoiceId = NULL WHERE invoiceId IN (",
            ids,
        )
        .build()
        .execute(&mut *tx)
        .await?;
        // The ledger holds the number with or without the prefix.
        let references: Vec<String> = numbers
            .into_iter()
            .flat_map(|n| [format!("INV-{n}"), n])
            .collect();
        listed("DELETE FROM transactions WHERE reference IN (", &references)
            .build()
            .execute(&mut *tx)
            .await?;
        count += listed("DELETE FROM invoices WHERE id IN (", ids)
            .build()
            .execute(&mut *tx)
            .await?
            .rows_affected();
    }
    tx.commit().await?;
    Ok(count)
}

fn push_list(query: &mut QueryBuilder<MySql>, values: &[String]) {
    let mut list = query.separated(", ");
    for value in values {
        list.push_bind(value.clone());
    }
    query.push(")");
}

fn listed(sql: &str, values: &[String]) -> QueryBuilder<MySql> {
    let mut query = QueryBuilder::new(sql);
    push_list(&mut query, values);
    query
}

// ── Update and settle ──

const UPDATE_FAILED: &str = "Failed to update invoice";

/// `PUT /api/invoices`: `{ id, status?, paidAt?, collectorId?, paymentMethod? }`
pub async fn update(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["invoices.edit"]).await?;
    let fail = failed(UPDATE_FAILED);
    let body = Body::parse(&bytes).ok_or(ApiError::Failed(UPDATE_FAILED))?;
    if !body.has("id") {
        return Err(bad("Invoice ID is required"));
    }
    let status = body.get("status").filter(|v| truthy(v));
    let paid = status.and_then(Value::as_str) == Some("PAID");
    let collector = body.get("collectorId").filter(|v| truthy(v)).map(shown);
    if let Some(id) = &collector {
        if !paid {
            return Err(bad("collectorId hanya berlaku saat menandai lunas"));
        }
        let known: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM admin_users WHERE id = ? AND role = 'COLLECTOR' AND isActive = 1",
        )
        .bind(id)
        .fetch_one(&state.pool)
        .await
        .map_err(&fail)?;
        if known == 0 {
            return Err(bad("Kolektor tidak ditemukan atau tidak aktif"));
        }
    }
    let method = match body.get("paymentMethod") {
        None => None,
        Some(value) => match value.as_str() {
            Some(method @ ("cash" | "transfer")) => Some(method),
            _ => return Err(bad("Metode bayar harus cash atau transfer")),
        },
    };
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .ok_or(ApiError::Failed(UPDATE_FAILED))?;
    let existing = sqlx::query(INVOICE_TO_SETTLE)
        .bind(id)
        .fetch_optional(&state.pool)
        .await
        .map_err(&fail)?
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "Invoice not found"))?;
    let status = match status {
        None => None,
        Some(value) => match value.as_str() {
            Some(status @ ("PENDING" | "PAID" | "OVERDUE" | "CANCELLED")) => Some(status),
            _ => return Err(ApiError::Failed(UPDATE_FAILED)),
        },
    };
    let now = now_ms();
    let paid_at = match body.get("paidAt").filter(|v| truthy(v)) {
        Some(value) => Some(
            parse_js_date(value, server_offset(&state))
                .ok_or(ApiError::Failed(UPDATE_FAILED))?
                .naive_utc(),
        ),
        None => paid.then_some(now),
    };
    if paid {
        let settlement = Settlement {
            id,
            paid_at: paid_at.unwrap_or(now),
            method: method.or(collector.as_ref().map(|_| "cash")),
            collector: collector.as_deref(),
        };
        settle(&state, &existing, settlement).await.map_err(&fail)?;
    } else if status.is_some() || paid_at.is_some() {
        sqlx::query(
            "UPDATE invoices SET status = COALESCE(?, status), paidAt = COALESCE(?, paidAt), updatedAt = ? WHERE id = ?",
        )
        .bind(status)
        .bind(paid_at)
        .bind(now)
        .bind(id)
        .execute(&state.pool)
        .await
        .map_err(&fail)?;
    }
    let invoice = invoices::with_contact(&state.pool, id)
        .await
        .map_err(&fail)?
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "Invoice not found"))?;
    Ok(Json(json!({ "invoice": invoice })))
}

struct Settlement<'a> {
    id: &'a str,
    paid_at: NaiveDateTime,
    method: Option<&'a str>,
    collector: Option<&'a str>,
}

/// The package a bill for a change of package moves the customer to.
pub(crate) fn new_package(fees: Option<String>) -> Option<String> {
    let fees: Value = serde_json::from_str(&fees?).ok()?;
    fees["items"].as_array()?.iter().find_map(|item| {
        let metadata = &item["metadata"];
        matches!(
            metadata["type"].as_str(),
            Some("package_change" | "package_upgrade")
        )
        .then(|| metadata["newPackageId"].as_str())
        .flatten()
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
    })
}

/// Marks the bill paid and gives the customer what was paid for. Does nothing when it is paid already, so of two
/// requests at once only one extends the customer.
async fn settle(
    state: &AppState,
    invoice: &MySqlRow,
    how: Settlement<'_>,
) -> Result<(), sqlx::Error> {
    let pool = &state.pool;
    let now = now_ms();
    let clock = CompanyClock::load(pool, state.fallback_timezone).await?;
    let customer = Customer::of(invoice);
    let plan = Plan::of(invoice);
    let number = text(invoice, "invoiceNumber").unwrap_or_default();
    let amount = invoice.try_get::<i64, _>("amount")?;

    // A change of package keeps the expiry and moves the customer to the new package.
    let wanted = new_package(text(invoice, "fees"));
    let target = match &wanted {
        Some(id) => sqlx::query(
            "SELECT id AS p_id, name AS p_name, groupName, validityUnit, validityValue FROM pppoe_profiles WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(pool)
        .await?
        .as_ref()
        .and_then(Plan::of),
        None => None,
    };
    let expires = match (&customer, &plan) {
        (Some(customer), Some(_)) if wanted.is_some() => customer.expired_at.or(Some(now)),
        (Some(customer), Some(plan)) => {
            expiry_for_payment(pool, state, &clock, customer, plan, invoice, now).await?
        }
        _ => None,
    };

    let mut tx = pool.begin().await?;
    let flipped = sqlx::query(
        "UPDATE invoices SET status = 'PAID', paidAt = ?, paid_by_id = COALESCE(?, paid_by_id),
                paymentMethod = COALESCE(?, paymentMethod), updatedAt = ?
          WHERE id = ? AND status <> 'PAID'",
    )
    .bind(how.paid_at)
    .bind(how.collector)
    .bind(how.method)
    .bind(now)
    .bind(how.id)
    .execute(&mut *tx)
    .await?;
    if flipped.rows_affected() == 0 {
        return Ok(());
    }
    crate::payments_ledger::finish_pending(
        &mut tx,
        how.id,
        amount,
        how.method,
        "completed",
        how.paid_at,
    )
    .await?;
    let mut cut_off = false;
    let mut moved = false;
    if let (Some(customer), Some(plan)) = (&customer, &plan) {
        cut_off = ["isolated", "suspended", "expired", "blocked", "stop"]
            .contains(&customer.status.as_str());
        let from: Option<String> = text(invoice, "p_id");
        moved = wanted.is_some() && wanted != from;
        sqlx::query(
            "UPDATE pppoe_users SET expiredAt = ?, status = ?, profileId = COALESCE(?, profileId), updatedAt = ? WHERE id = ?",
        )
        .bind(expires)
        .bind(if cut_off { "active" } else { &customer.status })
        .bind(&wanted)
        .bind(now)
        .bind(&customer.id)
        .execute(&mut *tx)
        .await?;
        book(&mut tx, how.id, &number, amount, customer, plan, now).await?;
        if cut_off {
            sqlx::query(
                "UPDATE registration_requests SET status = 'ACTIVE', updatedAt = ? WHERE pppoeUserId = ? AND status = 'INSTALLED'",
            )
            .bind(now)
            .bind(&customer.id)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;

    // What follows is best effort: the bill is paid whatever happens here.
    let customer_name = text(invoice, "customerName")
        .filter(|n| !n.is_empty())
        .or_else(|| customer.as_ref().map(|c| c.name.clone()))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Pelanggan".to_owned());
    if let Some(collector) = how.collector {
        let message = format!(
            "{customer_name} ({number}, Rp {}) dicatat admin sebagai setoran Anda.",
            thousands(amount)
        );
        push::notify(
            state,
            collector,
            "payment_assigned",
            "Pembayaran dicatat ke Anda",
            &message,
            "/collector/settlements",
        )
        .await;
    }
    let Some(customer) = customer else {
        return Ok(());
    };
    if let Err(error) = tell_collectors(state, &customer, &number, amount, how.collector).await {
        tracing::warn!(%error, "collectors not told about a payment");
    }
    let Some(plan) = plan else {
        return Ok(());
    };
    let current = target.as_ref().unwrap_or(&plan);
    let (company, phone) = billing_messages::company(pool).await;
    billing_messages::after_payment(
        state,
        customer.id.clone(),
        Paid {
            ids: vec![how.id.to_owned()],
            number: number.clone(),
            amount,
            expires,
            with_place: false,
        },
        clock,
    );
    push::payment_success(
        state,
        &customer.id,
        &push::Settled {
            invoice: &number,
            amount,
            plan: Some(&current.name),
            expires,
            company: Some((&company, &phone)),
        },
        &clock,
    )
    .await;
    if !(cut_off || moved) {
        return Ok(());
    }
    let group = if current.group.is_empty() {
        &plan.group
    } else {
        &current.group
    };
    if let Err(error) = restore_radius(pool, &customer, group, cut_off).await {
        tracing::warn!(%error, "RADIUS restore after a payment failed");
        return Ok(());
    }
    router_access::reopen(
        state,
        router_access::Customer {
            username: &customer.username,
            password: &customer.password,
            group,
            router_id: customer.router_id.as_deref(),
            hotspot_if_typed: Some(&customer.id),
            kick: true,
        },
    )
    .await;
    router_access::disconnect(state, &customer.username).await;
    Ok(())
}

/// Closes the customer's own transfer claims for the bill and writes the income once.
async fn book(
    tx: &mut Transaction<'_, MySql>,
    invoice_id: &str,
    number: &str,
    amount: i64,
    customer: &Customer,
    plan: &Plan,
    now: NaiveDateTime,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE manual_payments SET status = 'APPROVED', approvedAt = ?, updatedAt = ? WHERE invoiceId = ? AND status = 'PENDING'",
    )
    .bind(now)
    .bind(now)
    .bind(invoice_id)
    .execute(&mut **tx)
    .await?;
    let category: Option<String> = sqlx::query_scalar(
        "SELECT id FROM transaction_categories WHERE name = 'Pembayaran PPPoE' AND type = 'INCOME' LIMIT 1",
    )
    .fetch_optional(&mut **tx)
    .await?;
    let Some(category) = category else {
        return Ok(());
    };
    let reference = format!("INV-{number}");
    let booked: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM transactions WHERE reference = ?")
        .bind(&reference)
        .fetch_one(&mut **tx)
        .await?;
    if booked > 0 {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO transactions (id, categoryId, type, amount, description, date, reference, notes, createdAt, updatedAt)
         VALUES (?, ?, 'INCOME', ?, ?, ?, ?, 'Manual mark as paid by admin', ?, ?)",
    )
    .bind(row_id()?)
    .bind(category)
    .bind(amount)
    .bind(format!("Pembayaran {} - {}", plan.name, customer.name))
    .bind(now)
    .bind(reference)
    .bind(now)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// `notifyCollectorsCustomerPaid`: nobody should drive out to collect what is already paid.
pub(crate) async fn tell_collectors(
    state: &AppState,
    customer: &Customer,
    number: &str,
    amount: i64,
    except: Option<&str>,
) -> Result<(), sqlx::Error> {
    let collectors = sqlx::query(
        "SELECT id, area_id, CAST(collector_router_ids AS CHAR) AS routers FROM admin_users
          WHERE role = 'COLLECTOR' AND isActive = 1 AND id <> ?",
    )
    .bind(except.unwrap_or_default())
    .fetch_all(&state.pool)
    .await?;
    let name = if customer.name.is_empty() {
        &customer.username
    } else {
        &customer.name
    };
    let message = format!(
        "{name} melunasi {number} (Rp {}). Tidak perlu ditagih lagi.",
        thousands(amount)
    );
    for row in &collectors {
        if scope_matches(
            text(row, "area_id").as_deref(),
            &router_ids(text(row, "routers")),
            customer.area_id.as_deref(),
            customer.router_id.as_deref(),
        ) {
            let id = text(row, "id").unwrap_or_default();
            push::notify(
                state,
                &id,
                "customer_paid",
                "Pelanggan Sudah Membayar",
                &message,
                "/collector/billing",
            )
            .await;
        }
    }
    Ok(())
}

// ── Generate ──

const GENERATE_FAILED: &str = "Gagal generate tagihan";

/// `YYYY-MM`, as its first day; months past the year's end roll over as JavaScript dates do.
fn target_month(value: Option<&Value>) -> Option<NaiveDate> {
    let text = value?.as_str()?;
    let bytes = text.as_bytes();
    let shaped = bytes.len() == 7
        && bytes.iter().enumerate().all(|(i, b)| {
            if i == 4 {
                *b == b'-'
            } else {
                b.is_ascii_digit()
            }
        });
    if !shaped {
        return None;
    }
    let (year, month) = text.split_once('-')?;
    let index = year.parse::<i32>().ok()? * 12 + month.parse::<i32>().ok()? - 1;
    NaiveDate::from_ymd_opt(
        index.div_euclid(12),
        u32::try_from(index.rem_euclid(12)).ok()? + 1,
        1,
    )
}

struct Raised {
    message: Reminder,
    phone: String,
}

/// `POST /api/invoices/generate`: `{ targetMonth, scope, userId?, skipExisting?, sendWa? }`
pub async fn generate(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["invoices.create"]).await?;
    let broken = || ApiError::Message(GENERATE_FAILED.to_owned());
    let body = Body::parse(&bytes).ok_or_else(broken)?;
    let month = target_month(body.get("targetMonth"))
        .ok_or_else(|| bad("targetMonth harus format YYYY-MM"))?;
    let single = match body.get("scope").and_then(Value::as_str) {
        Some("all") => None,
        Some("single") => {
            if !body.has("userId") {
                return Err(bad("userId diperlukan untuk scope=single"));
            }
            Some(
                body.get("userId")
                    .and_then(Value::as_str)
                    .ok_or_else(broken)?
                    .to_owned(),
            )
        }
        _ => return Err(bad("scope harus \"all\" atau \"single\"")),
    };
    let skip_existing = body.get("skipExisting").is_none_or(truthy);
    let send = body.has("sendWa");
    // On its own task, so that a closed browser does not stop it halfway.
    tokio::spawn(async move { raise(&state, month, single, skip_existing, send).await })
        .await
        .map_err(|_| broken())?
        .map(Json)
        .map_err(|error| {
            tracing::error!(%error, "invoices not generated");
            broken()
        })
}

async fn raise(
    state: &Arc<AppState>,
    month: NaiveDate,
    single: Option<String>,
    skip_existing: bool,
    send: bool,
) -> Result<Value, sqlx::Error> {
    let pool = &state.pool;
    let mut query = QueryBuilder::new(
        "SELECT u.id, u.username, u.name, u.phone, u.email, u.subscriptionType, u.expiredAt, u.billingDay, u.discount,
                p.id AS plan_id, p.name AS plan, p.price, p.ppnActive, p.ppnRate
           FROM pppoe_users u LEFT JOIN pppoe_profiles p ON p.id = u.profileId
          WHERE u.status IN ('active', 'isolated')",
    );
    if let Some(id) = &single {
        query.push(" AND u.id = ").push_bind(id);
    }
    let users = query.push(" ORDER BY u.id").build().fetch_all(pool).await?;
    if users.is_empty() {
        return Ok(json!({
            "success": true, "generated": 0, "skipped": 0, "errors": [],
            "message": "Tidak ada pelanggan ditemukan",
        }));
    }
    let base_url = company_url(state)
        .await?
        .unwrap_or_else(|| LOCALHOST.to_owned());
    let calendar = Calendar {
        days: CompanyClock::new(state.fallback_timezone),
        company: CompanyClock::load(pool, state.fallback_timezone).await?,
    };
    let month_end = calendar.end_of(last_of(month));

    // Bills that exist, by customer and due-date month: a prepaid catch-up bill can be due before the target month.
    let mut existing = QueryBuilder::new(
        "SELECT userId, dueDate FROM invoices
          WHERE invoiceType IN ('MONTHLY', 'RENEWAL') AND status <> 'CANCELLED' AND userId IS NOT NULL AND dueDate <= ",
    );
    existing.push_bind(month_end);
    if let Some(id) = &single {
        existing.push(" AND userId = ").push_bind(id);
    }
    let mut billed: HashMap<String, HashSet<(i32, u32)>> = HashMap::new();
    for row in existing.build().fetch_all(pool).await? {
        let due = calendar.day(row.try_get("dueDate")?);
        billed
            .entry(row.try_get("userId")?)
            .or_default()
            .insert((due.year(), due.month()));
    }

    let (mut generated, mut skipped, mut not_due) = (0, 0, 0);
    let mut errors: Vec<Value> = Vec::new();
    let mut raised: Vec<Raised> = Vec::new();
    for user in &users {
        let username = text(user, "username").unwrap_or_default();
        if text(user, "plan_id").is_none() {
            errors.push(json!({ "username": username, "error": "Paket tidak ditemukan" }));
            continue;
        }
        let (due, kind) = if text(user, "subscriptionType").as_deref() == Some("PREPAID") {
            let Some(expires) = when(user, "expiredAt") else {
                skipped += 1;
                continue;
            };
            let due = calendar.end_of(calendar.day(expires));
            if due > month_end {
                not_due += 1;
                continue;
            }
            (due, "RENEWAL")
        } else {
            let day = user.try_get::<Option<i32>, _>("billingDay")?;
            (calendar.end_of(billing_date(month, day)), "MONTHLY")
        };
        let due_day = calendar.day(due);
        let id = text(user, "id").unwrap_or_default();
        let new = billed
            .entry(id)
            .or_default()
            .insert((due_day.year(), due_day.month()));
        if skip_existing && !new {
            skipped += 1;
            continue;
        }
        match bill(state, &calendar, user, &base_url, due, kind).await {
            Ok(one) => {
                generated += 1;
                raised.push(one);
            }
            Err(error) => {
                tracing::error!(%error, %username, "invoice not generated");
                errors.push(json!({ "username": username, "error": "Internal server error" }));
            }
        }
    }
    if send && state.whatsapp.is_some() {
        // One after the other, after the answer: a long list would outlast the browser's patience.
        let state = Arc::clone(state);
        tokio::spawn(async move { announce(&state, &calendar.company, raised).await });
    }
    let mut message = format!("{generated} tagihan berhasil dibuat, {skipped} dilewati");
    if not_due > 0 {
        message.push_str(&format!(", {not_due} prabayar belum jatuh tempo"));
    }
    if !errors.is_empty() {
        message.push_str(&format!(", {} gagal", errors.len()));
    }
    Ok(json!({
        "success": true, "generated": generated, "skipped": skipped, "notDue": not_due,
        "errors": errors, "message": message,
    }))
}

async fn bill(
    state: &AppState,
    calendar: &Calendar,
    user: &MySqlRow,
    base_url: &str,
    due: NaiveDateTime,
    kind: &str,
) -> Result<Raised, sqlx::Error> {
    let user_id: String = user.try_get("id")?;
    let price = i64::from(user.try_get::<i32, _>("price")?);
    let discount = i64::from(user.try_get::<Option<i32>, _>("discount")?.unwrap_or(0));
    let base = (price - discount).max(0);
    let rate = user.try_get::<i32, _>("ppnRate")?;
    let taxed = user.try_get::<bool, _>("ppnActive")? && rate > 0;
    let amount = if taxed { with_tax(base, rate) } else { base };
    let now = now_ms();
    let number = invoice_number(state, now)?;
    let token = payment_token();
    let link = format!("{base_url}/pay/{token}");
    let phone = text(user, "phone").unwrap_or_default();
    sqlx::query(
        "INSERT INTO invoices (id, invoiceNumber, userId, amount, baseAmount, taxRate, dueDate, status, invoiceType,
            customerName, customerPhone, customerEmail, customerUsername, paymentToken, paymentLink, createdAt, updatedAt)
         VALUES (?, ?, ?, ?, ?, ?, ?, 'PENDING', ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(row_id()?)
    .bind(&number)
    .bind(&user_id)
    .bind(amount)
    .bind(base)
    .bind(taxed.then_some(rate))
    .bind(due)
    .bind(kind)
    .bind(text(user, "name"))
    .bind(&phone)
    .bind(text(user, "email").filter(|v| !v.is_empty()))
    .bind(text(user, "username"))
    .bind(&token)
    .bind(&link)
    .bind(now)
    .bind(now)
    .execute(&state.pool)
    .await?;
    let notice = push::Billed {
        invoice: &number,
        amount,
        plan: text(user, "plan"),
        due,
    };
    push::invoice_created(state, &user_id, notice, &calendar.company).await;
    Ok(Raised {
        message: Reminder {
            customer: text(user, "name").unwrap_or_default(),
            customer_id: None,
            username: text(user, "username"),
            plan: None,
            area: None,
            address: None,
            invoice: number,
            amount,
            due,
            link,
            overdue: None,
        },
        phone,
    })
}

async fn announce(state: &AppState, clock: &CompanyClock, bills: Vec<Raised>) {
    let Some(client) = &state.whatsapp else {
        return;
    };
    for bill in bills.into_iter().filter(|b| !b.phone.is_empty()) {
        let sent = match billing_messages::reminder(&state.pool, clock, bill.message).await {
            Ok(Some(message)) => {
                whatsapp::send_message(&state.pool, client, &bill.phone, &message).await
            }
            Ok(None) => return,
            Err(error) => Err(error.to_string()),
        };
        if let Err(error) = sent {
            tracing::warn!(%error, "new invoice not announced over WhatsApp");
        }
    }
}

// ── Reminder ──

const REMINDER_FAILED: &str = "Failed to send reminder";

/// `POST /api/invoices/send-reminder`: `{ invoiceId, channel?: whatsapp | email | both }`
pub async fn send_reminder(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["invoices.edit"]).await?;
    let broken = || ApiError::Message(REMINDER_FAILED.to_owned());
    let body = Body::parse(&bytes).ok_or_else(broken)?;
    if !body.has("invoiceId") {
        return Ok(unsuccessful(
            StatusCode::BAD_REQUEST,
            "Invoice ID is required",
        ));
    }
    let id = body
        .get("invoiceId")
        .and_then(Value::as_str)
        .ok_or_else(broken)?
        .to_owned();
    let channel = match body.get("channel") {
        None => "both".to_owned(),
        Some(value) => shown(value),
    };
    // On its own task: a message on its way keeps its history row even when the browser is gone.
    tokio::spawn(async move { remind(&state, &id, &channel).await })
        .await
        .map_err(|_| broken())?
        .map_err(|error| {
            tracing::error!(%error, "reminder not sent");
            broken()
        })
}

fn unsuccessful(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "success": false, "error": message }))).into_response()
}

async fn remind(state: &AppState, id: &str, channel: &str) -> Result<Response, sqlx::Error> {
    let pool = &state.pool;
    let invoice = sqlx::query(
        "SELECT i.invoiceNumber, i.amount, CAST(i.status AS CHAR) AS status, i.dueDate, i.paymentLink, i.customerName,
                i.customerPhone, i.customerEmail, i.customerUsername, u.username, u.customer_id, u.address, u.email,
                p.name AS plan, a.name AS area
           FROM invoices i
           LEFT JOIN pppoe_users u ON u.id = i.userId
           LEFT JOIN pppoe_profiles p ON p.id = u.profileId
           LEFT JOIN pppoe_areas a ON a.id = u.areaId
          WHERE i.id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    let Some(invoice) = invoice else {
        return Ok(unsuccessful(StatusCode::NOT_FOUND, "Invoice not found"));
    };
    let company: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM companies")
        .fetch_one(pool)
        .await?;
    if company == 0 {
        return Ok(unsuccessful(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Company information not found. Please configure company settings.",
        ));
    }
    let filled = |name: &str| text(&invoice, name).filter(|v| !v.is_empty());
    let link = match filled("paymentLink") {
        Some(link) => link,
        None => {
            let base = company_url(state)
                .await?
                .unwrap_or_else(|| LOCALHOST.to_owned());
            let token = payment_token();
            let link = format!("{base}/pay/{token}");
            sqlx::query(
                "UPDATE invoices SET paymentToken = ?, paymentLink = ?, updatedAt = ? WHERE id = ?",
            )
            .bind(&token)
            .bind(&link)
            .bind(now_ms())
            .bind(id)
            .execute(pool)
            .await?;
            link
        }
    };
    let due: NaiveDateTime = invoice.try_get("dueDate")?;
    let bill = Reminder {
        customer: filled("customerName")
            .or_else(|| filled("customerUsername"))
            .unwrap_or_else(|| "Customer".to_owned()),
        customer_id: filled("customer_id"),
        username: filled("customerUsername").or_else(|| filled("username")),
        plan: filled("plan"),
        area: filled("area"),
        address: filled("address"),
        invoice: text(&invoice, "invoiceNumber").unwrap_or_default(),
        amount: invoice.try_get("amount")?,
        due,
        link,
        overdue: Some(text(&invoice, "status").as_deref() == Some("OVERDUE") || due < now_ms()),
    };

    let mut results = serde_json::Map::new();
    let mut done = Vec::new();
    let mut errors = Vec::new();
    let mut note = |key: &str, label: &'static str, outcome: Result<(), String>| {
        let entry = match outcome {
            Ok(()) => {
                done.push(label);
                json!({ "success": true })
            }
            Err(error) => {
                let entry = json!({ "success": false, "error": error });
                if channel == key {
                    errors.push(error);
                }
                entry
            }
        };
        results.insert(key.to_owned(), entry);
    };
    if channel == "whatsapp" || channel == "both" {
        let outcome = by_whatsapp(state, filled("customerPhone"), bill).await?;
        note("whatsapp", "WhatsApp", outcome);
    }
    if channel == "email" || channel == "both" {
        let address = filled("customerEmail").or_else(|| filled("email"));
        let outcome = by_email(state, address).await?;
        note("email", "Email", outcome);
    }
    if done.is_empty() {
        let error = if errors.is_empty() {
            REMINDER_FAILED.to_owned()
        } else {
            errors.join(". ")
        };
        let body = json!({ "success": false, "error": error, "results": results });
        return Ok((StatusCode::INTERNAL_SERVER_ERROR, Json(body)).into_response());
    }
    Ok(Json(json!({
        "success": true,
        "message": format!("Reminder sent successfully via {}", done.join(" and ")),
        "results": results,
    }))
    .into_response())
}

async fn by_whatsapp(
    state: &AppState,
    phone: Option<String>,
    bill: Reminder,
) -> Result<Result<(), String>, sqlx::Error> {
    let Some(phone) = phone else {
        return Ok(Err("Customer phone number not found".to_owned()));
    };
    let active: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM whatsapp_providers WHERE isActive = 1")
            .fetch_one(&state.pool)
            .await?;
    if active == 0 {
        return Ok(Err("No active WhatsApp provider configured".to_owned()));
    }
    let Some(client) = &state.whatsapp else {
        return Ok(Err(
            "Pengiriman WhatsApp belum diaktifkan di backend ini".to_owned()
        ));
    };
    let clock = CompanyClock::load(&state.pool, state.fallback_timezone).await?;
    // The legacy route says "sent" without a template, though nothing went out.
    let Some(message) = billing_messages::reminder(&state.pool, &clock, bill).await? else {
        return Ok(Err("Template pengingat tagihan belum aktif".to_owned()));
    };
    Ok(whatsapp::send_message(&state.pool, client, &phone, &message).await)
}

/// There is no e-mail sender in Rust yet, so this only says why nothing was sent.
async fn by_email(
    state: &AppState,
    address: Option<String>,
) -> Result<Result<(), String>, sqlx::Error> {
    let why = if address.is_none() {
        "Customer email not found"
    } else {
        let settings = sqlx::query(
            "SELECT enabled, notifyInvoice, reminderEnabled FROM email_settings LIMIT 1",
        )
        .fetch_optional(&state.pool)
        .await?;
        let on = |name: &str| {
            settings
                .as_ref()
                .is_some_and(|s| s.try_get::<bool, _>(name).unwrap_or(false))
        };
        if !on("enabled") {
            "Email service disabled"
        } else if !on("notifyInvoice") && !on("reminderEnabled") {
            "Invoice notification disabled"
        } else {
            "Pengiriman email belum tersedia di backend ini"
        }
    };
    Ok(Err(why.to_owned()))
}

// ── Check ──

/// `GET /api/invoices/check?token=`: where a bill stands, for the payment page. Public: the token is the key.
pub async fn check(
    State(state): State<Arc<AppState>>,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    let fail = failed("Failed to check invoice status");
    let params = Params::parse(raw.as_deref());
    let token = params
        .non_empty("token")
        .ok_or_else(|| bad("Payment token is required"))?;
    let row = sqlx::query(
        "SELECT i.id, i.invoiceNumber, CAST(i.status AS CHAR) AS status, i.amount, i.paidAt, i.createdAt, i.dueDate,
                i.customerName, i.customerPhone, i.customerUsername,
                u.id AS user_id, u.name, u.phone, u.username, u.expiredAt
           FROM invoices i LEFT JOIN pppoe_users u ON u.id = i.userId WHERE i.paymentToken = ?",
    )
    .bind(token)
    .fetch_optional(&state.pool)
    .await
    .map_err(&fail)?
    .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "Invoice not found"))?;
    let user = text(&row, "user_id").map(|_| {
        json!({
            "name": text(&row, "name"), "phone": text(&row, "phone"),
            "username": text(&row, "username"), "expiredAt": iso(when(&row, "expiredAt")),
        })
    });
    Ok(Json(json!({ "invoice": {
        "id": text(&row, "id"),
        "invoiceNumber": text(&row, "invoiceNumber"),
        "status": text(&row, "status"),
        "amount": row.try_get::<i64, _>("amount").map_err(&fail)?,
        "paidAt": iso(when(&row, "paidAt")),
        "createdAt": iso(when(&row, "createdAt")),
        "dueDate": iso(when(&row, "dueDate")),
        "customerName": text(&row, "customerName"),
        "customerPhone": text(&row, "customerPhone"),
        "customerUsername": text(&row, "customerUsername"),
        "user": user,
    } })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn months_roll_over_like_javascript_dates() {
        let of = |text: &str| target_month(Some(&json!(text))).map(|d| d.to_string());
        assert_eq!(of("2026-12").as_deref(), Some("2026-12-01"));
        assert_eq!(of("2026-13").as_deref(), Some("2027-01-01"));
        assert_eq!(of("2026-00").as_deref(), Some("2025-12-01"));
        for wrong in ["2026-1", "2026/12", "2026-12-01", ""] {
            assert_eq!(of(wrong), None, "{wrong}");
        }
        assert_eq!(target_month(Some(&json!(202_612))), None);
    }

    #[test]
    fn a_package_change_is_found_among_the_fees() {
        let fees = r#"{"items":[{"name":"x"},{"metadata":{"type":"package_upgrade","newPackageId":"p2"}}]}"#;
        assert_eq!(new_package(Some(fees.to_owned())).as_deref(), Some("p2"));
        for other in [
            "[]",
            "x",
            r#"{"items":[{"metadata":{"type":"fee","newPackageId":"p2"}}]}"#,
        ] {
            assert_eq!(new_package(Some(other.to_owned())), None, "{other}");
        }
    }

    #[test]
    fn only_whole_numbers_are_amounts() {
        assert_eq!(whole(&json!(150_000)), Some(150_000));
        assert_eq!(whole(&json!(10.5)), Some(10));
        for wrong in [json!("150000"), json!(3_000_000_000_i64), json!(true)] {
            assert_eq!(whole(&wrong), None, "{wrong}");
        }
    }

    #[test]
    fn the_payment_link_avoids_localhost() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "host",
            axum::http::HeaderValue::from_static("panel.example.test"),
        );
        let of = |url: &str, h: &HeaderMap| base_url(Some(url.to_owned()), h);
        assert_eq!(of("https://a.test", &headers), "https://a.test");
        assert_eq!(
            of("http://localhost:3000", &headers),
            "http://panel.example.test"
        );
        assert_eq!(base_url(None, &HeaderMap::new()), LOCALHOST);
    }
}

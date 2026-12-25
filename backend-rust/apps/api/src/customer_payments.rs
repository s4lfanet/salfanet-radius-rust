//! Payments taken on the customer page: `POST /api/pppoe/users/{id}/mark-paid` settles every open bill,
//! `POST .../extend` sells one more month, and `.../promise` records, lists and cancels a promise to pay.
//!
//! Each writes its bill, ledger and customer rows in one transaction (the legacy `extend` writes step by step, so a
//! failure halfway leaves an extended customer without a bill). Not in Rust yet: the e-mails and the browser push.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use chrono::{NaiveDateTime, Utc};
use salfanet_domain::{customers, period::CompanyClock};
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row, mysql::MySqlRow};

use crate::{
    AppState,
    admin::{failed, require, require_admin},
    billing_messages::{self, Extension, Paid},
    body::{Body, WrongType, text as body_text, truthy},
    collector::iso,
    collector_pay::{
        Customer, Income, Plan, expiry_after_payment, expiry_for_payment, record_income,
        restore_radius, text, when,
    },
    collector_promise,
    collector_send::{days_up, payment_token},
    collector_setoran::now_ms,
    collector_users::thousands,
    error::ApiError,
    invoice_generate::{row_id, with_tax},
    invoices_write::{
        base_url, company_url, invoice_number, new_package, server_offset, tell_collectors,
    },
    js_date::parse_js_date,
    pppoe_status, push, router_access,
};

const CUSTOMER: &str = "SELECT u.id AS u_id, u.username, u.password, u.name AS u_name, u.status AS u_status, u.createdAt AS u_created,
        u.expiredAt, u.subscriptionType, u.postpaidIsolirMode, u.billingDay, u.ipAddress, u.areaId, u.routerId,
        u.phone, u.discount, u.profileId,
        p.id AS p_id, p.name AS p_name, p.groupName, p.validityUnit, p.validityValue
   FROM pppoe_users u LEFT JOIN pppoe_profiles p ON p.id = u.profileId
  WHERE u.id = ?";

const PLAN: &str = "SELECT id AS p_id, name AS p_name, groupName, validityUnit, validityValue, price, ppnActive, ppnRate
   FROM pppoe_profiles WHERE id = ?";

fn refuse(status: StatusCode, message: &str) -> ApiError {
    ApiError::Rejected(status, message.to_owned())
}

fn no_customer() -> ApiError {
    refuse(StatusCode::NOT_FOUND, "User not found")
}

pub(crate) async fn give_access(state: &AppState, customer: &Customer, group: &str, kick: bool) {
    if let Err(error) = restore_radius(&state.pool, customer, group, true).await {
        tracing::warn!(%error, "RADIUS restore after a payment failed");
        return;
    }
    router_access::reopen(
        state,
        router_access::Customer {
            username: &customer.username,
            password: &customer.password,
            group,
            router_id: customer.router_id.as_deref(),
            hotspot_if_typed: Some(&customer.id),
            kick,
        },
    )
    .await;
    if kick {
        router_access::disconnect(state, &customer.username).await;
    }
}

// ── Mark paid ──

/// `POST /api/pppoe/users/{id}/mark-paid`
pub async fn mark_paid(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["invoices.edit"]).await?;
    let fail = failed("Failed to mark invoices as paid");
    let row = sqlx::query(CUSTOMER)
        .bind(&id)
        .fetch_optional(&state.pool)
        .await
        .map_err(&fail)?
        .ok_or_else(no_customer)?;
    let mut customer = Customer::of(&row).ok_or_else(no_customer)?;
    let plan = Plan::of(&row);
    let settled = settle_all(&state, &mut customer, plan.as_ref())
        .await
        .map_err(&fail)?
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "No unpaid invoices found"))?;

    // The bills are paid; what follows never fails the request.
    let count = settled.ids.len();
    let total = settled.total;
    announce(&state, &customer, &settled).await;
    if let Some(plan) = &plan {
        let cut_off = ["isolated", "suspended", "blocked", "stop", "expired"]
            .contains(&customer.status.to_lowercase().as_str());
        let group = settled
            .moved_to
            .as_ref()
            .map(|(_, target)| target.group.as_str())
            .filter(|group| !group.is_empty())
            .unwrap_or(&plan.group);
        // A customer who pays on time stays online.
        if cut_off || group != plan.group {
            give_access(&state, &customer, group, true).await;
        }
    }
    Ok(Json(json!({
        "success": true,
        "markedCount": count,
        "totalAmount": total,
        "message": format!("{count} tagihan telah dibayar (Total: Rp {})", thousands(total)),
    })))
}

struct Settled {
    ids: Vec<String>,
    numbers: String,
    total: i64,
    expires: Option<NaiveDateTime>,
    /// The package a bill for a change of package moved the customer to.
    moved_to: Option<(String, Plan)>,
    plan_name: String,
}

/// Every open bill, oldest first, each extending the customer like a payment on the invoice page does. `None` when
/// there is none, also when another request has just paid them: the rows are locked before they are read.
async fn settle_all(
    state: &AppState,
    customer: &mut Customer,
    plan: Option<&Plan>,
) -> Result<Option<Settled>, sqlx::Error> {
    let clock = CompanyClock::load(&state.pool, state.fallback_timezone).await?;
    let now = now_ms();
    let mut tx = state.pool.begin().await?;
    let bills = sqlx::query(
        "SELECT id, invoiceNumber, amount, dueDate, invoiceType, createdAt AS invoice_created,
                CAST(additionalFees AS CHAR) AS fees
           FROM invoices WHERE userId = ? AND status IN ('PENDING', 'OVERDUE') ORDER BY dueDate FOR UPDATE",
    )
    .bind(&customer.id)
    .fetch_all(&mut *tx)
    .await?;
    if bills.is_empty() {
        return Ok(None);
    }
    sqlx::query(
        "UPDATE invoices SET status = 'PAID', paidAt = ?, updatedAt = ? WHERE userId = ? AND status IN ('PENDING', 'OVERDUE')",
    )
    .bind(now)
    .bind(now)
    .bind(&customer.id)
    .execute(&mut *tx)
    .await?;

    let payer = if customer.name.is_empty() {
        customer.username.clone()
    } else {
        customer.name.clone()
    };
    let mut ids = Vec::new();
    let mut numbers = Vec::new();
    let mut total = 0;
    let mut moved_to = None;
    for bill in &bills {
        let number = text(bill, "invoiceNumber").unwrap_or_default();
        let amount: i64 = bill.try_get("amount")?;
        let id: String = bill.try_get("id")?;
        crate::payments_ledger::finish_pending(
            &mut tx,
            &id,
            amount,
            Some("balance"),
            "completed",
            now,
        )
        .await?;
        record_income(
            &mut tx,
            Income {
                invoice: &number,
                amount,
                plan: plan.map(|p| p.name.as_str()),
                customer: &payer,
                notes: "Ditandai lunas oleh admin",
                by: None,
                at: now,
            },
        )
        .await?;
        total += amount;
        ids.push(bill.try_get::<String, _>("id")?);
        numbers.push(number);
        if let Some(wanted) = new_package(text(bill, "fees")) {
            // A change of package keeps the expiry.
            let target = sqlx::query(PLAN)
                .bind(&wanted)
                .fetch_optional(&mut *tx)
                .await?;
            if let Some(target) = target.as_ref().and_then(Plan::of) {
                moved_to = Some((wanted, target));
            }
        } else if let Some(plan) = plan {
            customer.expired_at =
                expiry_for_payment(&mut *tx, state, &clock, customer, plan, bill, now).await?;
        }
    }
    sqlx::query(
        "UPDATE pppoe_users SET status = 'active', expiredAt = ?, profileId = COALESCE(?, profileId), updatedAt = ? WHERE id = ?",
    )
    .bind(customer.expired_at)
    .bind(moved_to.as_ref().map(|(id, _)| id))
    .bind(now)
    .bind(&customer.id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let plan_name = moved_to
        .as_ref()
        .map(|(_, target)| target)
        .or(plan)
        .map(|p| p.name.clone())
        .unwrap_or_default();
    Ok(Some(Settled {
        ids,
        numbers: numbers.join(", "),
        total,
        expires: customer.expired_at,
        moved_to,
        plan_name,
    }))
}

async fn announce(state: &AppState, customer: &Customer, paid: &Settled) {
    let name = if customer.name.is_empty() {
        &customer.username
    } else {
        &customer.name
    };
    push::notify_admins(
        state,
        "payment_received",
        "Pembayaran Diterima",
        &format!(
            "{name} - Pembayaran Rp {} diterima lewat manual",
            thousands(paid.total)
        ),
        "/admin/invoices",
    )
    .await;
    if let Err(error) = tell_collectors(state, customer, &paid.numbers, paid.total, None).await {
        tracing::warn!(%error, "collectors not told about a payment");
    }
    let clock = match CompanyClock::load(&state.pool, state.fallback_timezone).await {
        Ok(clock) => clock,
        Err(error) => {
            tracing::warn!(%error, "customer not told about a payment");
            return;
        }
    };
    let (company, phone) = billing_messages::company(&state.pool).await;
    push::payment_success(
        state,
        &customer.id,
        &push::Settled {
            invoice: &paid.numbers,
            amount: paid.total,
            plan: Some(&paid.plan_name),
            expires: paid.expires,
            company: Some((&company, &phone)),
        },
        &clock,
    )
    .await;
    billing_messages::after_payment(
        state,
        customer.id.clone(),
        Paid {
            ids: paid.ids.clone(),
            number: paid.numbers.clone(),
            amount: paid.total,
            expires: paid.expires,
            with_place: false,
        },
        clock,
    );
}

// ── Extend ──

/// `POST /api/pppoe/users/{id}/extend`: `{ profileId }`
pub async fn extend(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    const FAILED: &str = "Failed to extend subscription";
    require(&state, &headers, &["customers.edit"]).await?;
    let fail = failed(FAILED);
    let body = Body::parse(&bytes).ok_or(ApiError::Failed(FAILED))?;
    let row = sqlx::query(CUSTOMER)
        .bind(&id)
        .fetch_optional(&state.pool)
        .await
        .map_err(&fail)?
        .ok_or_else(no_customer)?;
    let customer = Customer::of(&row).ok_or_else(no_customer)?;
    let package = body
        .get("profileId")
        .and_then(Value::as_str)
        .ok_or(ApiError::Failed(FAILED))?;
    let package_row = sqlx::query(PLAN)
        .bind(package)
        .fetch_optional(&state.pool)
        .await
        .map_err(&fail)?
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "Profile not found"))?;
    let plan = Plan::of(&package_row).ok_or(ApiError::Failed(FAILED))?;
    let changed = text(&row, "profileId").as_deref() != Some(package);

    let now = now_ms();
    let days = CompanyClock::new(state.fallback_timezone);
    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(&fail)?;
    // One month whatever the package's own validity is, as in the legacy route.
    let month = Plan {
        name: String::new(),
        group: String::new(),
        unit: "MONTHS".to_owned(),
        value: 1,
    };
    let expires = expiry_after_payment(&days, &clock, &customer, &month, None, now)
        .ok_or(ApiError::Failed(FAILED))?;
    let price = i64::from(package_row.try_get::<i32, _>("price").map_err(&fail)?);
    let discount = i64::from(
        row.try_get::<Option<i32>, _>("discount")
            .map_err(&fail)?
            .unwrap_or(0),
    );
    let base = (price - discount).max(0);
    let rate = package_row.try_get::<i32, _>("ppnRate").map_err(&fail)?;
    let taxed = package_row.try_get::<bool, _>("ppnActive").map_err(&fail)? && rate > 0;
    let amount = if taxed { with_tax(base, rate) } else { base };
    let number = invoice_number(&state, now).map_err(&fail)?;
    let link_base = base_url(company_url(&state).await.map_err(&fail)?, &headers);
    let phone = text(&row, "phone").unwrap_or_default();
    sell(
        &state.pool,
        &customer,
        Sale {
            package,
            plan: &plan.name,
            changed,
            expires,
            number: &number,
            amount,
            base,
            rate: taxed.then_some(rate),
            phone: &phone,
            link_base: &link_base,
            now,
            local: now + days.offset(),
        },
    )
    .await
    .map_err(&fail)?;
    let user = customers::row(&state.pool, &id)
        .await
        .map_err(&fail)?
        .ok_or(ApiError::Failed(FAILED))?;

    // Someone who is online keeps the session; only an isolated customer has to sign in again.
    give_access(
        &state,
        &customer,
        &plan.group,
        customer.status == "isolated",
    )
    .await;
    let sends = !phone.is_empty() && state.whatsapp.is_some();
    if sends {
        billing_messages::extended(
            &state,
            Extension {
                user_id: id,
                phone,
                plan: plan.name,
                amount,
                expires,
                number,
                changed,
            },
            days,
        );
    }
    let gained = (expires - customer.expired_at.unwrap_or(now)).num_milliseconds();
    Ok(Json(json!({
        "success": true,
        "user": user,
        "extended": format!("{} hari", days_up(gained)),
        "amount": amount,
        "profileChanged": changed,
        "newExpiredAt": iso(Some(expires)),
        // The legacy route says true whenever the customer has a phone or an address; there is no e-mail sender here.
        "notificationSent": { "whatsapp": sends, "email": false },
    })))
}

struct Sale<'a> {
    package: &'a str,
    plan: &'a str,
    changed: bool,
    expires: NaiveDateTime,
    number: &'a str,
    amount: i64,
    base: i64,
    rate: Option<i32>,
    phone: &'a str,
    link_base: &'a str,
    now: NaiveDateTime,
    /// `now` on the server's own clock.
    local: NaiveDateTime,
}

/// The customer's new date, the paid bill and its ledger row, all or nothing.
async fn sell(pool: &MySqlPool, customer: &Customer, sale: Sale<'_>) -> Result<(), sqlx::Error> {
    let now = sale.now;
    let token = payment_token();
    let mut tx = pool.begin().await?;
    sqlx::query(
        "UPDATE pppoe_users SET profileId = ?, expiredAt = ?, status = 'active', updatedAt = ? WHERE id = ?",
    )
    .bind(sale.package)
    .bind(sale.expires)
    .bind(now)
    .bind(&customer.id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO invoices (id, invoiceNumber, userId, amount, baseAmount, taxRate, status, dueDate, paidAt,
            customerName, customerPhone, customerUsername, paymentToken, paymentLink, createdAt, updatedAt)
         VALUES (?, ?, ?, ?, ?, ?, 'PAID', ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(row_id()?)
    .bind(sale.number)
    .bind(&customer.id)
    .bind(sale.amount)
    .bind(sale.base)
    .bind(sale.rate)
    .bind(sale.expires)
    .bind(now)
    .bind(&customer.name)
    .bind(sale.phone)
    .bind(&customer.username)
    .bind(&token)
    .bind(format!("{}/pay/{token}", sale.link_base))
    .bind(now)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    let category: Option<String> = sqlx::query_scalar(
        "SELECT id FROM transaction_categories WHERE name = 'Subscription' AND type = 'INCOME' LIMIT 1",
    )
    .fetch_optional(&mut *tx)
    .await?;
    let category = match category {
        Some(id) => id,
        None => {
            // `generateCategoryId`
            let id = format!("CAT-{}", sale.local.format("%Y%m%d-%H%M%S"));
            sqlx::query(
                "INSERT INTO transaction_categories (id, name, type, isActive, createdAt, updatedAt)
                 VALUES (?, 'Subscription', 'INCOME', 1, ?, ?)",
            )
            .bind(&id)
            .bind(now)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            id
        }
    };
    sqlx::query(
        "INSERT INTO transactions (id, categoryId, type, amount, description, date, reference, createdAt, updatedAt)
         VALUES (?, ?, 'INCOME', ?, ?, ?, ?, ?, ?)",
    )
    .bind(row_id()?)
    .bind(category)
    .bind(sale.amount)
    .bind(format!(
        "Perpanjangan langganan {} - {}{}",
        customer.username,
        sale.plan,
        if sale.changed { " (paket diubah)" } else { "" }
    ))
    .bind(now)
    .bind(sale.number)
    .bind(now)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

// ── Promise ──

const BROKEN: &str = "Internal server error";

const PROMISES: &str =
    "SELECT id, pppoe_user_id, invoice_id, promiseDate, notes, status, created_by_admin_id,
        created_by_role, latitude, longitude, createdAt, updatedAt FROM payment_promises";

fn promise_json(row: &MySqlRow) -> Value {
    let place = |name: &str| row.try_get::<Option<f64>, _>(name).ok().flatten();
    json!({
        "id": text(row, "id"),
        "pppoeUserId": text(row, "pppoe_user_id"),
        "invoiceId": text(row, "invoice_id"),
        "promiseDate": iso(when(row, "promiseDate")),
        "notes": text(row, "notes"),
        "status": text(row, "status"),
        "createdByAdminId": text(row, "created_by_admin_id"),
        "createdByRole": text(row, "created_by_role"),
        "latitude": place("latitude").map(plain),
        "longitude": place("longitude").map(plain),
        "createdAt": iso(when(row, "createdAt")),
        "updatedAt": iso(when(row, "updatedAt")),
    })
}

/// A whole number is written without a fraction, as JavaScript does.
fn plain(number: f64) -> Value {
    if number.fract() == 0.0 && number.abs() < 1e15 {
        json!(number as i64)
    } else {
        json!(number)
    }
}

async fn is_customer(pool: &MySqlPool, id: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM pppoe_users WHERE id = ?")
        .bind(id)
        .fetch_one(pool)
        .await
        .map(|n| n > 0)
}

/// `GET /api/pppoe/users/{id}/promise`
pub async fn promises(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["customers.view"]).await?;
    let fail = failed(BROKEN);
    if !is_customer(&state.pool, &id).await.map_err(&fail)? {
        return Err(no_customer());
    }
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{PROMISES} WHERE pppoe_user_id = ? ORDER BY createdAt DESC"
    )))
    .bind(&id)
    .fetch_all(&state.pool)
    .await
    .map_err(&fail)?;
    let promises: Vec<Value> = rows.iter().map(promise_json).collect();
    Ok(Json(json!({ "promises": promises })))
}

/// `POST /api/pppoe/users/{id}/promise`: `{ promiseDate, notes?, invoiceId?, latitude?, longitude? }`. An isolated
/// customer is let back in until the date.
pub async fn promise(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (admin, _) = require_admin(&state, &headers, &["customers.edit"]).await?;
    let fail = failed(BROKEN);
    let bad = |message: &str| refuse(StatusCode::BAD_REQUEST, message);
    let pool = &state.pool;
    let user = collector_promise::customer(pool, &id)
        .await
        .map_err(&fail)?
        .ok_or_else(no_customer)?;
    let body = Body::parse(&bytes).ok_or(ApiError::Failed(BROKEN))?;
    let date = body
        .get("promiseDate")
        .filter(|v| truthy(v))
        .ok_or_else(|| bad("promiseDate is required"))?;
    let date =
        parse_js_date(date, server_offset(&state)).ok_or_else(|| bad("Invalid promiseDate"))?;
    if date <= Utc::now() {
        return Err(bad("promiseDate must be in the future"));
    }
    if active_promise(pool, &id).await.map_err(&fail)?.is_some() {
        return Err(refuse(
            StatusCode::CONFLICT,
            "User already has an active payment promise. Cancel it first.",
        ));
    }
    let invoice = match body_text(&body, "invoiceId") {
        Ok(invoice) => invoice,
        Err(WrongType) => return Err(ApiError::Failed(BROKEN)),
    };
    if let Some(invoice) = &invoice {
        let own: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM invoices WHERE id = ? AND userId = ?")
                .bind(invoice)
                .bind(&id)
                .fetch_one(pool)
                .await
                .map_err(&fail)?;
        if own == 0 {
            return Err(bad("Invalid invoiceId for this user"));
        }
    }
    let notes = match body.get("notes") {
        None | Some(Value::Null) => None,
        Some(Value::String(notes)) => Some(notes.trim()).filter(|n| !n.is_empty()),
        Some(_) => return Err(ApiError::Failed(BROKEN)),
    };
    let place = |name: &str| body.get(name).and_then(Value::as_f64);
    let isolated = text(&user, "status").as_deref() == Some("isolated");
    let promise_id = uuid::Uuid::new_v4().to_string();
    let now = now_ms();
    let mut tx = pool.begin().await.map_err(&fail)?;
    sqlx::query(
        "INSERT INTO payment_promises (id, pppoe_user_id, invoice_id, promiseDate, notes, status, created_by_admin_id,
            created_by_role, latitude, longitude, createdAt, updatedAt)
         VALUES (?, ?, ?, ?, ?, 'active', ?, 'admin', ?, ?, ?, ?)",
    )
    .bind(&promise_id)
    .bind(&id)
    .bind(&invoice)
    .bind(date.naive_utc())
    .bind(notes)
    .bind(&admin.id)
    .bind(place("latitude"))
    .bind(place("longitude"))
    .bind(now)
    .bind(now)
    .execute(&mut *tx)
    .await
    .map_err(&fail)?;
    if isolated {
        sqlx::query("UPDATE pppoe_users SET status = 'active', updatedAt = ? WHERE id = ?")
            .bind(now)
            .bind(&id)
            .execute(&mut *tx)
            .await
            .map_err(&fail)?;
    }
    tx.commit().await.map_err(&fail)?;
    if isolated {
        collector_promise::let_in(&state, &user, false).await;
    }
    let stored = sqlx::query(sqlx::AssertSqlSafe(format!("{PROMISES} WHERE id = ?")))
        .bind(&promise_id)
        .fetch_one(pool)
        .await
        .map_err(&fail)?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "success": true,
            "message": "Payment promise created successfully.",
            "promise": promise_json(&stored),
        })),
    ))
}

async fn active_promise(pool: &MySqlPool, id: &str) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM payment_promises WHERE pppoe_user_id = ? AND status = 'active' LIMIT 1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// `DELETE /api/pppoe/users/{id}/promise`: the promise is broken and the customer isolated again.
pub async fn cancel_promise(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["customers.edit"]).await?;
    let fail = failed(BROKEN);
    if !is_customer(&state.pool, &id).await.map_err(&fail)? {
        return Err(no_customer());
    }
    let promise = active_promise(&state.pool, &id)
        .await
        .map_err(&fail)?
        .ok_or_else(|| refuse(StatusCode::NOT_FOUND, "No active payment promise found"))?;
    pppoe_status::isolate(&state, &id).await.map_err(&fail)?;
    sqlx::query("UPDATE payment_promises SET status = 'broken', updatedAt = ? WHERE id = ?")
        .bind(now_ms())
        .bind(promise)
        .execute(&state.pool)
        .await
        .map_err(&fail)?;
    Ok(Json(json!({
        "success": true,
        "message": "Payment promise cancelled. User re-isolated.",
    })))
}

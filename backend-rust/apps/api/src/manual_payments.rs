//! Transfers a customer says they made: `POST /api/manual-payments` files one, `GET`, `PATCH` (approve or reject) and
//! `DELETE /api/manual-payments/{id}` handle it. Refusals answer `{ success: false, error }`.
//!
//! An approval also writes the income to the ledger, as every other payment does. The legacy route does not, and its
//! reconciliation only looks at bills a collector was paid for, so approved transfers are missing from its totals.
//! Not in Rust yet: the e-mails and the browser push.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::NaiveDateTime;
use salfanet_domain::{
    activity::{self, ManualPaymentFilter},
    areas, catalog, customers, invoices,
    period::CompanyClock,
};
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row, mysql::MySqlRow};

use crate::{
    AppState,
    admin::{require, require_admin},
    billing_messages::{self, Decision, Transfer},
    body::Body,
    collector_pay::{
        Customer, INVOICE_TO_SETTLE, Income, Plan, expiry_for_payment, record_income, text,
    },
    collector_setoran::now_ms,
    collector_users::thousands,
    customer_payments::give_access,
    error::ApiError,
    invoices_write::{company_url, new_package, server_offset, tell_collectors},
    js_date::parse_js_date,
    pppoe_update::leading,
    push,
};

fn refused(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "success": false, "error": message }))).into_response()
}

fn failed(message: &'static str) -> impl Fn(sqlx::Error) -> ApiError {
    move |error| {
        tracing::error!(%error, message);
        ApiError::Unsuccessful(message)
    }
}

/// The transfer as the list shows it.
async fn listed(pool: &MySqlPool, id: &str) -> Result<Option<Value>, sqlx::Error> {
    let filter = ManualPaymentFilter {
        id: Some(id.to_owned()),
        ..ManualPaymentFilter::default()
    };
    activity::manual_payments(pool, &filter)
        .await?
        .into_iter()
        .next()
        .map(|found| {
            serde_json::to_value(found).map_err(|error| sqlx::Error::Decode(Box::new(error)))
        })
        .transpose()
}

// ── Read ──

/// `GET /api/manual-payments/{id}`: with the whole bill and customer. The customer's password, which the legacy route
/// also sends, is left out: `invoices.view` is no reason to see it.
pub async fn one(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["invoices.view"]).await?;
    let found = whole(&state.pool, &id)
        .await
        .map_err(failed("Failed to fetch manual payment"))?;
    Ok(match found {
        Some(data) => Json(json!({ "success": true, "data": data })).into_response(),
        None => refused(StatusCode::NOT_FOUND, "Manual payment not found"),
    })
}

async fn whole(pool: &MySqlPool, id: &str) -> Result<Option<Value>, sqlx::Error> {
    let Some(mut payment) = listed(pool, id).await? else {
        return Ok(None);
    };
    let key = |value: &Value, name: &str| value[name].as_str().unwrap_or_default().to_owned();
    let (bill, owner) = tokio::try_join!(
        async { invoices::with_contact(pool, &key(&payment, "invoiceId")).await },
        async { customers::row(pool, &key(&payment, "userId")).await },
    )?;
    let mut bill = bill.unwrap_or_default();
    if let Some(bill) = bill.as_object_mut() {
        bill.shift_remove("user");
    }
    let mut owner = owner.unwrap_or_default();
    let (profile, area, router) = tokio::try_join!(
        async { catalog::pppoe_profile(pool, &key(&owner, "profileId")).await },
        async { areas::find(pool, &key(&owner, "areaId")).await },
        async {
            sqlx::query_scalar::<_, String>("SELECT id FROM nas WHERE id = ?")
                .bind(key(&owner, "routerId"))
                .fetch_optional(pool)
                .await
        },
    )?;
    if let Some(owner) = owner.as_object_mut() {
        owner.shift_remove("password");
        owner.insert("profile".to_owned(), json!(profile));
        owner.insert("area".to_owned(), json!(area));
        owner.insert(
            "router".to_owned(),
            json!(router.map(|id| json!({ "id": id }))),
        );
    }
    payment["invoice"] = bill;
    payment["user"] = owner;
    Ok(Some(payment))
}

// ── Submit ──

/// `POST /api/manual-payments`
pub async fn submit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    const FAILED: &str = "Failed to submit manual payment";
    require(&state, &headers, &["invoices.create"]).await?;
    let fail = failed(FAILED);
    let broken = || ApiError::Unsuccessful(FAILED);
    let pool = &state.pool;
    let body = Body::parse(&bytes).ok_or_else(broken)?;
    let needed = [
        "invoiceId",
        "userId",
        "amount",
        "bankName",
        "accountName",
        "paymentDate",
        "receiptImage",
    ];
    if needed.iter().any(|name| !body.has(name)) {
        return Ok(refused(StatusCode::BAD_REQUEST, "Missing required fields"));
    }
    let word = |name: &str| body.get(name).and_then(Value::as_str).ok_or_else(broken);
    let optional = |name: &str| match body.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.as_str())),
        Some(_) => Err(broken()),
    };
    let invoice_id = word("invoiceId")?;
    let status: Option<String> =
        sqlx::query_scalar("SELECT CAST(status AS CHAR) FROM invoices WHERE id = ?")
            .bind(invoice_id)
            .fetch_optional(pool)
            .await
            .map_err(&fail)?;
    match status.as_deref() {
        None => return Ok(refused(StatusCode::NOT_FOUND, "Invoice not found")),
        Some("PAID") => return Ok(refused(StatusCode::BAD_REQUEST, "Invoice already paid")),
        Some(_) => {}
    }
    let waiting: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM manual_payments WHERE invoiceId = ? AND status = 'PENDING'",
    )
    .bind(invoice_id)
    .fetch_one(pool)
    .await
    .map_err(&fail)?;
    if waiting > 0 {
        return Ok(refused(
            StatusCode::BAD_REQUEST,
            "You already have a pending manual payment for this invoice",
        ));
    }
    // `parseFloat`
    let amount = match body.get("amount") {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => leading(s, true),
        _ => None,
    }
    .filter(|n| n.abs() < 1e8)
    .ok_or_else(broken)?;
    let date = body
        .get("paymentDate")
        .and_then(|v| parse_js_date(v, server_offset(&state)))
        .ok_or_else(broken)?;
    let bank = word("bankName")?;
    let account = optional("accountNumber")?.filter(|v| !v.is_empty());
    let holder = word("accountName")?;
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_ms();
    sqlx::query(
        "INSERT INTO manual_payments (id, userId, invoiceId, amount, paymentDate, bankName, accountNumber, accountName,
            receiptImage, notes, status, createdAt, updatedAt)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'PENDING', ?, ?)",
    )
    .bind(&id)
    .bind(word("userId")?)
    .bind(invoice_id)
    .bind(format!("{amount:.2}"))
    .bind(date.naive_utc())
    .bind(bank)
    .bind(account)
    .bind(holder)
    .bind(word("receiptImage")?)
    .bind(optional("notes")?)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await
    .map_err(&fail)?;
    let mut data = listed(pool, &id).await.map_err(&fail)?.ok_or_else(broken)?;
    let shown = |of: &str, name: &str| data[of][name].as_str().unwrap_or_default().to_owned();
    let (name, username, number) = (
        shown("user", "name"),
        shown("user", "username"),
        shown("invoice", "invoiceNumber"),
    );
    let due = data["invoice"]["amount"].take();
    if let Some(data) = data.as_object_mut() {
        // This answer names the customer before the bill, the list the other way round.
        data.shift_remove("invoice");
        data.insert(
            "user".to_owned(),
            json!({ "name": name, "username": username }),
        );
        data.insert(
            "invoice".to_owned(),
            json!({ "invoiceNumber": number, "amount": due }),
        );
    }
    push::notify_admins(
        &state,
        "manual_payment_submitted",
        "Pembayaran Manual Baru",
        &format!("{name} ({username}) mengirim bukti pembayaran untuk invoice {number}"),
        "/admin/manual-payments",
    )
    .await;
    let base = company_url(&state)
        .await
        .map_err(&fail)?
        .unwrap_or_default();
    let account = account.map(|a| format!(" ({a})")).unwrap_or_default();
    billing_messages::tell_admins(
        &state,
        format!(
            "💳 *Pembayaran Manual Baru Masuk!*\n\n👤 Pelanggan: *{name}*\n🔐 Username: *{username}*\n🧾 Invoice: *{number}*\n💰 Jumlah: *Rp {}*\n🏦 Bank: *{bank}*{account}\n👤 A/N: *{holder}*\n\nSilakan verifikasi dan setujui di:\n{base}/admin/manual-payments",
            rupiah(amount)
        ),
    );
    Ok(Json(json!({
        "success": true,
        "message": "Manual payment submitted successfully",
        "data": data,
    }))
    .into_response())
}

/// `toLocaleString('id-ID')` of an amount with at most two decimals.
fn rupiah(amount: f64) -> String {
    let cents = (amount * 100.0).round() as i64;
    let whole = thousands(cents / 100);
    match (cents % 100).abs() {
        0 => whole,
        rest if rest % 10 == 0 => format!("{whole},{}", rest / 10),
        rest => format!("{whole},{rest:02}"),
    }
}

// ── Decide ──

const DECIDE_FAILED: &str = "Failed to process manual payment";
const DONE: &str = "Manual payment already processed";

/// `PATCH /api/manual-payments/{id}`: `{ action: approve | reject, rejectionReason? }`
pub async fn decide(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    let (admin, _) = require_admin(&state, &headers, &["invoices.edit"]).await?;
    let fail = failed(DECIDE_FAILED);
    let broken = || ApiError::Unsuccessful(DECIDE_FAILED);
    let body = Body::parse(&bytes).ok_or_else(broken)?;
    let action = body
        .get("action")
        .and_then(Value::as_str)
        .map(str::to_uppercase);
    let approve = match action.as_deref() {
        Some("APPROVE") => true,
        Some("REJECT") => false,
        _ => return Ok(refused(StatusCode::BAD_REQUEST, "Invalid action")),
    };
    if !approve && !body.has("rejectionReason") {
        return Ok(refused(
            StatusCode::BAD_REQUEST,
            "Rejection reason is required",
        ));
    }
    let payment = sqlx::query(
        "SELECT invoiceId, userId, CAST(status AS CHAR) AS status FROM manual_payments WHERE id = ?",
    )
    .bind(&id)
    .fetch_optional(&state.pool)
    .await
    .map_err(&fail)?;
    let Some(payment) = payment else {
        return Ok(refused(StatusCode::NOT_FOUND, "Manual payment not found"));
    };
    if text(&payment, "status").as_deref() != Some("PENDING") {
        return Ok(refused(StatusCode::BAD_REQUEST, DONE));
    }
    let invoice_id = text(&payment, "invoiceId").unwrap_or_default();
    let user_id = text(&payment, "userId").unwrap_or_default();
    let by = match admin.name.filter(|n| !n.is_empty()) {
        Some(name) => name,
        None => {
            sqlx::query_scalar::<_, Option<String>>("SELECT email FROM admin_users WHERE id = ?")
                .bind(&admin.id)
                .fetch_optional(&state.pool)
                .await
                .map_err(&fail)?
                .flatten()
                .filter(|e| !e.is_empty())
                .unwrap_or_else(|| "Admin".to_owned())
        }
    };
    // The bill with the customer who made the transfer, whoever the bill itself names.
    let bill = sqlx::query(sqlx::AssertSqlSafe(
        INVOICE_TO_SETTLE.replace("ON u.id = i.userId", "ON u.id = ?"),
    ))
    .bind(&user_id)
    .bind(&invoice_id)
    .fetch_one(&state.pool)
    .await
    .map_err(&fail)?;
    let claim = Claim {
        id: &id,
        by: &by,
        invoice_id,
        number: text(&bill, "invoiceNumber").unwrap_or_default(),
        amount: bill.try_get("amount").map_err(&fail)?,
    };
    if approve {
        approved(&state, &claim, &bill).await.map_err(&fail)
    } else {
        let reason = body
            .get("rejectionReason")
            .and_then(Value::as_str)
            .ok_or_else(broken)?;
        rejected(&state, &claim, &bill, reason).await.map_err(&fail)
    }
}

struct Claim<'a> {
    id: &'a str,
    by: &'a str,
    invoice_id: String,
    number: String,
    amount: i64,
}

async fn approved(
    state: &AppState,
    claim: &Claim<'_>,
    bill: &MySqlRow,
) -> Result<Response, sqlx::Error> {
    let pool = &state.pool;
    let customer = Customer::of(bill).ok_or(sqlx::Error::RowNotFound)?;
    let plan = Plan::of(bill);
    let old_plan = text(bill, "p_id");
    let clock = CompanyClock::load(pool, state.fallback_timezone).await?;
    let now = now_ms();
    let wanted = new_package(text(bill, "fees"));
    let expires = if wanted.is_some() {
        // A change of package keeps the expiry.
        customer.expired_at.or(Some(now))
    } else {
        let month = Plan {
            name: String::new(),
            group: String::new(),
            unit: "MONTHS".to_owned(),
            value: 1,
        };
        let plan = plan.as_ref().unwrap_or(&month);
        expiry_for_payment(pool, state, &clock, &customer, plan, bill, now).await?
    };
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
    let Some(settled) = settle(
        pool,
        claim,
        &customer,
        Outcome {
            package: wanted.as_deref(),
            plan: target.as_ref().or(plan.as_ref()).map(|p| p.name.as_str()),
            expires,
            now,
        },
    )
    .await?
    else {
        return Ok(refused(StatusCode::CONFLICT, DONE));
    };

    // The transfer is approved; what follows never fails the request. A bill that was paid some other way before has
    // already given the customer what it was for, so nothing is opened again and the date stays (the legacy route
    // opens RADIUS and announces a date that was never written).
    let expires = if settled {
        expires
    } else {
        customer.expired_at
    };
    let moved = wanted.is_some() && wanted != old_plan;
    let current = target.as_ref().or(plan.as_ref());
    if let Some(current) = current.filter(|_| settled) {
        let cut_off = ["isolated", "suspended", "blocked", "stop", "expired"]
            .contains(&customer.status.to_lowercase().as_str());
        // A customer who is online keeps the session, as after every other payment.
        give_access(state, &customer, &current.group, cut_off || moved).await;
    }
    let (company, phone) = billing_messages::company(pool).await;
    push::payment_success(
        state,
        &customer.id,
        &push::Settled {
            invoice: &claim.number,
            amount: claim.amount,
            plan: current.map(|p| p.name.as_str()),
            expires,
            company: Some((&company, &phone)),
        },
        &clock,
    )
    .await;
    if let Err(error) = tell_collectors(state, &customer, &claim.number, claim.amount, None).await {
        tracing::warn!(%error, "collectors not told about a payment");
    }
    billing_messages::transfer_decided(
        state,
        Transfer {
            user_id: customer.id.clone(),
            invoice_id: claim.invoice_id.clone(),
            number: claim.number.clone(),
            amount: claim.amount,
            decision: Decision::Approved(expires),
        },
        clock,
    );
    let change = match (&wanted, moved) {
        (Some(id), true) => format!(
            " | Paket diubah ke {}",
            target.as_ref().map_or(id.as_str(), |p| p.name.as_str())
        ),
        _ => String::new(),
    };
    push::notify_admins(
        state,
        "manual_payment_approved",
        "Pembayaran Disetujui",
        &format!(
            "Pembayaran manual untuk {} ({}) telah disetujui{change}",
            customer.name, claim.number
        ),
        "/admin/manual-payments",
    )
    .await;
    let mut answer = json!({
        "success": true,
        "message": "Manual payment approved successfully",
        "packageChanged": moved,
    });
    if moved {
        answer["newProfileId"] = json!(wanted);
    }
    Ok(Json(answer).into_response())
}

struct Outcome<'a> {
    /// The package a bill for a change of package moves the customer to.
    package: Option<&'a str>,
    plan: Option<&'a str>,
    expires: Option<NaiveDateTime>,
    now: NaiveDateTime,
}

/// Approves the transfer and, unless the bill was paid already, settles it: all or nothing. `None` when another request
/// decided first, otherwise whether the bill was still open.
async fn settle(
    pool: &MySqlPool,
    claim: &Claim<'_>,
    customer: &Customer,
    Outcome {
        package,
        plan,
        expires,
        now,
    }: Outcome<'_>,
) -> Result<Option<bool>, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let mine = sqlx::query(
        "UPDATE manual_payments SET status = 'APPROVED', approvedBy = ?, approvedAt = ?, updatedAt = ?
          WHERE id = ? AND status = 'PENDING'",
    )
    .bind(claim.by)
    .bind(now)
    .bind(now)
    .bind(claim.id)
    .execute(&mut *tx)
    .await?;
    if mine.rows_affected() == 0 {
        return Ok(None);
    }
    let open = sqlx::query(
        "UPDATE invoices SET status = 'PAID', paidAt = ?, updatedAt = ? WHERE id = ? AND status <> 'PAID'",
    )
    .bind(now)
    .bind(now)
    .bind(&claim.invoice_id)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        > 0;
    if open {
        sqlx::query(
            "UPDATE pppoe_users SET expiredAt = ?, status = 'active', lastPaymentDate = ?,
                    profileId = COALESCE(?, profileId), updatedAt = ? WHERE id = ?",
        )
        .bind(expires)
        .bind(now)
        .bind(package)
        .bind(now)
        .bind(&customer.id)
        .execute(&mut *tx)
        .await?;
        crate::payments_ledger::finish_pending(
            &mut tx,
            &claim.invoice_id,
            claim.amount,
            Some("manual_transfer"),
            "success",
            now,
        )
        .await?;
        let paid: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM payments WHERE invoiceId = ?")
            .bind(&claim.invoice_id)
            .fetch_one(&mut *tx)
            .await?;
        if paid == 0 {
            sqlx::query(
                "INSERT INTO payments (id, invoiceId, amount, method, status, paidAt, createdAt)
                 VALUES (?, ?, ?, 'manual_transfer', 'success', ?, ?)",
            )
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(&claim.invoice_id)
            .bind(claim.amount)
            .bind(now)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
        let payer = if customer.name.is_empty() {
            &customer.username
        } else {
            &customer.name
        };
        record_income(
            &mut tx,
            Income {
                invoice: &claim.number,
                amount: claim.amount,
                plan,
                customer: payer,
                notes: "Transfer manual disetujui admin",
                by: None,
                at: now,
            },
        )
        .await?;
    }
    tx.commit().await?;
    Ok(Some(open))
}

async fn rejected(
    state: &AppState,
    claim: &Claim<'_>,
    bill: &MySqlRow,
    reason: &str,
) -> Result<Response, sqlx::Error> {
    let pool = &state.pool;
    let customer = Customer::of(bill).ok_or(sqlx::Error::RowNotFound)?;
    let now = now_ms();
    // Only while it is still waiting: the legacy route could reject what another admin approved a moment before.
    let mine = sqlx::query(
        "UPDATE manual_payments SET status = 'REJECTED', rejectionReason = ?, approvedBy = ?, approvedAt = ?, updatedAt = ?
          WHERE id = ? AND status = 'PENDING'",
    )
    .bind(reason)
    .bind(claim.by)
    .bind(now)
    .bind(now)
    .bind(claim.id)
    .execute(pool)
    .await?;
    if mine.rows_affected() == 0 {
        return Ok(refused(StatusCode::CONFLICT, DONE));
    }
    billing_messages::transfer_decided(
        state,
        Transfer {
            user_id: customer.id.clone(),
            invoice_id: claim.invoice_id.clone(),
            number: claim.number.clone(),
            amount: claim.amount,
            decision: Decision::Rejected(reason.to_owned()),
        },
        CompanyClock::load(pool, state.fallback_timezone).await?,
    );
    push::notify_admins(
        state,
        "manual_payment_rejected",
        "Pembayaran Ditolak",
        &format!(
            "Pembayaran manual untuk {} ({}) ditolak: {reason}",
            customer.name, claim.number
        ),
        "/admin/manual-payments",
    )
    .await;
    let (company, phone) = billing_messages::company(pool).await;
    push::payment_rejected(
        state,
        &customer.id,
        &claim.number,
        claim.amount,
        reason,
        (&company, &phone),
    )
    .await;
    Ok(Json(json!({ "success": true, "message": "Manual payment rejected" })).into_response())
}

/// `DELETE /api/manual-payments/{id}`
pub async fn remove(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    const FAILED: &str = "Failed to delete manual payment";
    require(&state, &headers, &["invoices.edit"]).await?;
    let gone = sqlx::query("DELETE FROM manual_payments WHERE id = ?")
        .bind(&id)
        .execute(&state.pool)
        .await
        .map_err(failed(FAILED))?;
    // The legacy route answers 500 for an id that is not there.
    if gone.rows_affected() == 0 {
        return Err(ApiError::Unsuccessful(FAILED));
    }
    Ok(Json(
        json!({ "success": true, "message": "Manual payment deleted successfully" }),
    ))
}

#[cfg(test)]
mod tests {
    use super::rupiah;

    #[test]
    fn amounts_read_like_indonesian_locale() {
        assert_eq!(rupiah(150_000.0), "150.000");
        assert_eq!(rupiah(1500.5), "1.500,5");
        assert_eq!(rupiah(1500.25), "1.500,25");
        assert_eq!(rupiah(99.05), "99,05");
    }
}

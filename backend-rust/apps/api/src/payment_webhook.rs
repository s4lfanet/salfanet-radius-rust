//! `/api/payment/webhook`: a gateway reports what became of a payment. A paid PPPoE bill is settled here.
//!
//! Orders that are not PPPoE bills (`EVC-` vouchers, `TOPUP-` balance, agent deposits) are not handled yet: they are
//! answered 500 and logged as failed, so the gateway sends them again and nothing is marked done.
//!
//! Meant to differ from the legacy route:
//! - an expired or cancelled payment link leaves the bill open. The legacy route cancels the bill, so an unpaid
//!   subscription is no longer asked for.
//! - a package change paid this way also moves the RADIUS group, as the other ways of paying do, and its message names the new package.
//!
//! Not in Rust yet: the e-mail and the browser push.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{NaiveDateTime, Utc};
use salfanet_domain::{audit, period::CompanyClock};
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row, mysql::MySqlRow};
use url::Url;

use crate::{
    AppState,
    billing_messages::{self, Paid},
    collector_pay::{
        Customer, INVOICE_TO_SETTLE, Income, Plan, cancel_ont_tasks, expiry_for_payment,
        record_income, restore_radius, text,
    },
    collector_setoran::now_ms,
    collector_users::thousands,
    gateway_callback::{self, Callback, Proof, Refusal, Secrets},
    invoices_write::{base_url, company_url, new_package, tell_collectors},
    push, router_access,
};

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error("AMOUNT_MISMATCH")]
    AmountMismatch,
    #[error("Order type not handled by the Rust backend yet")]
    Unhandled,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

fn answer(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn processing_failed() -> Response {
    answer(
        StatusCode::INTERNAL_SERVER_ERROR,
        json!({ "error": "Webhook processing failed" }),
    )
}

/// `GET`: some Midtrans set-ups send the customer's browser here after paying.
pub async fn back(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<Vec<(String, String)>>,
) -> Response {
    let configured = company_url(&state).await.unwrap_or_default();
    let base = Url::parse(&base_url(configured, &headers));
    let ordered = query.iter().any(|(k, v)| k == "order_id" && !v.is_empty());
    let target = base.and_then(|base| base.join(if ordered { "/payment/success" } else { "/" }));
    let Ok(mut target) = target else {
        return processing_failed();
    };
    if ordered {
        // As `URLSearchParams.set`: the last value of a name, where the name first stood.
        let mut kept: Vec<(&str, &str)> = Vec::new();
        for (key, value) in &query {
            match kept.iter_mut().find(|(k, _)| k == key) {
                Some(found) => found.1 = value,
                None => kept.push((key, value)),
            }
        }
        target.query_pairs_mut().extend_pairs(kept);
    }
    (
        StatusCode::TEMPORARY_REDIRECT,
        [(header::LOCATION, String::from(target))],
    )
        .into_response()
}

/// `POST`
pub async fn receive(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    raw: Bytes,
) -> Response {
    let named = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty())
    };
    let content_type = named("content-type").unwrap_or_default();
    let Some(body) = gateway_callback::parse(content_type, &raw) else {
        return processing_failed();
    };
    let proof = Proof {
        token: named("x-callback-token")
            .or_else(|| named("x-signature"))
            .or_else(|| named("x-callback-signature")),
        signature: named("x-callback-signature"),
        event: named("x-callback-event"),
    };
    let Some(callback) = gateway_callback::read(&body, proof.event, Utc::now()) else {
        return answer(
            StatusCode::BAD_REQUEST,
            json!({ "error": "Unknown webhook provider" }),
        );
    };
    let secrets = match secrets(&state.pool, callback.gateway).await {
        Ok(secrets) => secrets,
        Err(error) => {
            tracing::error!(%error, "payment gateway settings not read");
            return processing_failed();
        }
    };
    match callback.verify(&secrets, &proof, &body, &raw) {
        Ok(()) => {}
        Err(Refusal::Unsigned(message)) => {
            tracing::warn!(gateway = callback.gateway, message, "callback refused");
            return answer(StatusCode::UNAUTHORIZED, json!({ "error": message }));
        }
        Err(Refusal::Unconfigured) => {
            tracing::error!(
                gateway = callback.gateway,
                "no secret to check the callback with"
            );
            return answer(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({ "error": "Webhook misconfigured" }),
            );
        }
    }
    process(&state, &callback, &body).await
}

async fn secrets(pool: &MySqlPool, gateway: &str) -> Result<Secrets, sqlx::Error> {
    let row = sqlx::query(
        "SELECT midtransServerKey, xenditWebhookToken, duitkuMerchantCode, duitkuApiKey, tripayPrivateKey
           FROM payment_gateways WHERE provider = ?",
    )
    .bind(gateway)
    .fetch_optional(pool)
    .await?;
    Ok(row.map_or_else(Secrets::default, |row| Secrets {
        midtrans_server_key: text(&row, "midtransServerKey"),
        xendit_webhook_token: text(&row, "xenditWebhookToken"),
        duitku_merchant_code: text(&row, "duitkuMerchantCode"),
        duitku_api_key: text(&row, "duitkuApiKey"),
        tripay_private_key: text(&row, "tripayPrivateKey"),
    }))
}

fn success(callback: &Callback) -> Value {
    json!({
        "success": true,
        "gateway": callback.gateway,
        "status": callback.status,
        "orderId": callback.order_id,
    })
}

fn with_message(callback: &Callback, message: &str) -> Response {
    let mut body = success(callback);
    body["message"] = json!(message);
    answer(StatusCode::OK, body)
}

async fn process(state: &AppState, callback: &Callback, body: &Value) -> Response {
    let mut log = None;
    match logged(state, callback, body, &mut log).await {
        Ok(response) => response,
        Err(failure) => {
            tracing::error!(%failure, order = callback.order_id, "payment callback not processed");
            if let Some(id) = log {
                let noted = sqlx::query(
                    "UPDATE webhook_logs SET success = 0, errorMessage = ?, response = ? WHERE id = ?",
                )
                .bind(failure.to_string())
                .bind(json!({ "error": "Webhook processing failed" }).to_string())
                .bind(id)
                .execute(&state.pool)
                .await;
                if let Err(error) = noted {
                    tracing::error!(%error, "webhook log not updated");
                }
            }
            match failure {
                Failure::AmountMismatch => answer(
                    StatusCode::BAD_REQUEST,
                    json!({ "error": "Amount mismatch", "details": "AMOUNT_MISMATCH" }),
                ),
                _ => processing_failed(),
            }
        }
    }
}

async fn logged(
    state: &AppState,
    callback: &Callback,
    body: &Value,
    log: &mut Option<String>,
) -> Result<Response, Failure> {
    let pool = &state.pool;
    // A callback already acted on is not acted on again. An earlier unpaid one does not count.
    if callback.status == "settlement" {
        let (column, value) = if callback.transaction_id.is_empty() {
            ("orderId", &callback.order_id)
        } else {
            ("transactionId", &callback.transaction_id)
        };
        let seen = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT 1 FROM webhook_logs
              WHERE gateway = ? AND {column} = ? AND success = 1 AND status IN ('settlement', 'capture') LIMIT 1"
        )))
        .bind(callback.gateway)
        .bind(value)
        .fetch_optional(pool)
        .await?;
        if seen.is_some() {
            return Ok(with_message(callback, "Duplicate webhook ignored"));
        }
    }
    // The amount column is a number; the legacy write fails on anything else.
    let amount = match callback.amount {
        Some(None) => return Err(sqlx::Error::Decode("amount is not a number".into()).into()),
        other => other.flatten(),
    };
    let known: Option<String> = sqlx::query_scalar(
        "SELECT id FROM webhook_logs WHERE orderId = ? ORDER BY createdAt DESC LIMIT 1",
    )
    .bind(&callback.order_id)
    .fetch_optional(pool)
    .await?;
    let id = match known {
        Some(id) => {
            sqlx::query(
                "UPDATE webhook_logs SET gateway = ?, status = ?, transactionId = ?, amount = COALESCE(?, amount),
                        payload = ?, success = 0 WHERE id = ?",
            )
            .bind(callback.gateway)
            .bind(&callback.status)
            .bind(&callback.transaction_id)
            .bind(amount)
            .bind(body.to_string())
            .bind(&id)
            .execute(pool)
            .await?;
            id
        }
        None => {
            let id = uuid::Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO webhook_logs (id, gateway, orderId, status, transactionId, amount, payload, success, createdAt)
                 VALUES (?, ?, ?, ?, ?, ?, ?, 0, ?)",
            )
            .bind(&id)
            .bind(callback.gateway)
            .bind(&callback.order_id)
            .bind(&callback.status)
            .bind(&callback.transaction_id)
            .bind(amount)
            .bind(body.to_string())
            .bind(now_ms())
            .execute(pool)
            .await?;
            id
        }
    };
    *log = Some(id.clone());

    settle_order(state, callback, amount).await?;

    // Only now: a log marked successful makes later deliveries be ignored.
    sqlx::query(
        "UPDATE webhook_logs SET success = 1, errorMessage = NULL, response = ? WHERE id = ?",
    )
    .bind(success(callback).to_string())
    .bind(&id)
    .execute(pool)
    .await?;
    Ok(with_message(callback, "Webhook processed successfully"))
}

/// The bill's number inside an order id: `{number}-{timestamp}-{8 hex}`, both endings optional.
fn bill_number(order: &str) -> &str {
    let mut number = order;
    if let Some((head, tail)) = number.rsplit_once('-')
        && tail.len() == 8
        && tail
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        number = head;
    }
    if let Some((head, tail)) = number.rsplit_once('-')
        && tail.len() >= 10
        && tail.bytes().all(|b| b.is_ascii_digit())
    {
        number = head;
    }
    number
}

async fn settle_order(
    state: &AppState,
    callback: &Callback,
    amount: Option<i64>,
) -> Result<(), Failure> {
    let pool = &state.pool;
    let order = callback.order_id.as_str();
    if order.starts_with("EVC-") || order.starts_with("TOPUP-") {
        return Err(Failure::Unhandled);
    }
    if !order.starts_with("INV-") {
        let deposit = sqlx::query("SELECT 1 FROM agent_deposits WHERE id = ?")
            .bind(order)
            .fetch_optional(pool)
            .await?;
        if deposit.is_some() {
            return Err(Failure::Unhandled);
        }
    }
    let number = bill_number(order);
    let find = |number: String| async move {
        sqlx::query_scalar::<_, String>("SELECT id FROM invoices WHERE invoiceNumber = ? LIMIT 1")
            .bind(number)
            .fetch_optional(pool)
            .await
    };
    let mut id = find(number.to_owned()).await?;
    if id.is_none() && number.starts_with("INV-INV-") {
        id = find(number[4..].to_owned()).await?;
    }
    // A payment of something unknown is accepted, so the gateway stops sending it.
    let Some(id) = id else {
        tracing::warn!(order, "no bill for this payment");
        return Ok(());
    };
    // A link that expired or was cancelled leaves the bill to be paid another way.
    if callback.status != "settlement" && callback.status != "capture" {
        return Ok(());
    }
    pay(state, callback, &id, amount).await
}

struct Settled {
    expires: Option<NaiveDateTime>,
    status: String,
    /// The package the customer is on afterwards.
    moved_to: Option<Plan>,
}

async fn pay(
    state: &AppState,
    callback: &Callback,
    id: &str,
    reported: Option<i64>,
) -> Result<(), Failure> {
    let pool = &state.pool;
    let bill = sqlx::query(INVOICE_TO_SETTLE)
        .bind(id)
        .fetch_one(pool)
        .await?;
    let number = text(&bill, "invoiceNumber").unwrap_or_default();
    let amount: i64 = bill.try_get("amount")?;
    if let Some(reported) = reported.filter(|reported| *reported != amount) {
        flag(pool, &callback.order_id, amount, reported).await?;
        return Err(Failure::AmountMismatch);
    }
    let now = now_ms();
    let paid_at = callback.paid_at.map_or(now, |at| at.naive_utc());
    let customer = Customer::of(&bill);
    let plan = Plan::of(&bill);
    let clock = CompanyClock::load(pool, state.fallback_timezone).await?;
    let wanted = new_package(text(&bill, "fees"));
    let target = match &wanted {
        Some(package) => sqlx::query(
            "SELECT id AS p_id, name AS p_name, groupName, validityUnit, validityValue FROM pppoe_profiles WHERE id = ?",
        )
        .bind(package)
        .fetch_optional(pool)
        .await?
        .as_ref()
        .and_then(Plan::of),
        None => None,
    };

    let mut tx = pool.begin().await?;
    // The attempt is settled with the bill: on its own, a failure below would leave it paid and the retry dropped.
    let attempt = sqlx::query("SELECT amount FROM payment_attempts WHERE orderId = ?")
        .bind(&callback.order_id)
        .fetch_optional(&mut *tx)
        .await?;
    if let Some(attempt) = attempt {
        let expected: i64 = attempt.try_get("amount")?;
        if let Some(reported) = reported.filter(|reported| *reported != expected) {
            drop(tx);
            flag(pool, &callback.order_id, expected, reported).await?;
            return Err(Failure::AmountMismatch);
        }
        sqlx::query(
            "UPDATE payment_attempts SET status = 'PAID', gatewayAmount = ?,
                    transactionId = COALESCE(NULLIF(?, ''), transactionId), paidAt = ?, updatedAt = ?
              WHERE orderId = ? AND status IN ('CREATED', 'PROCESSING', 'PENDING')",
        )
        .bind(reported.unwrap_or(expected))
        .bind(&callback.transaction_id)
        .bind(paid_at)
        .bind(now)
        .bind(&callback.order_id)
        .execute(&mut *tx)
        .await?;
    }
    let flipped = sqlx::query(
        "UPDATE invoices SET status = 'PAID', paidAt = ?, updatedAt = ? WHERE id = ? AND status <> 'PAID'",
    )
    .bind(paid_at)
    .bind(now)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if flipped.rows_affected() == 0 {
        tx.commit().await?;
        return Ok(());
    }
    let recorded: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM payments WHERE invoiceId = ?")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if recorded == 0 {
        sqlx::query(
            "INSERT INTO payments (id, invoiceId, amount, method, status, paidAt, createdAt)
             VALUES (?, ?, ?, ?, 'completed', ?, ?)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(id)
        .bind(amount)
        .bind(format!("{}_{}", callback.gateway, callback.payment_type))
        .bind(paid_at)
        .bind(now)
        .execute(&mut *tx)
        .await?;
    }
    let mut settled = None;
    if let (Some(customer), Some(plan)) = (&customer, &plan) {
        let before = customer.status.to_lowercase();
        let cut_off = ["isolated", "suspended", "blocked", "stop"].contains(&before.as_str());
        let status = if cut_off || before.is_empty() {
            "active".to_owned()
        } else {
            before
        };
        // A change of package keeps the expiry.
        let expires = if wanted.is_some() {
            customer.expired_at
        } else {
            expiry_for_payment(&mut *tx, state, &clock, customer, plan, &bill, now).await?
        };
        sqlx::query(
            "UPDATE pppoe_users SET expiredAt = ?, status = ?, profileId = COALESCE(?, profileId), updatedAt = ? WHERE id = ?",
        )
        .bind(expires)
        .bind(&status)
        .bind(&wanted)
        .bind(now)
        .bind(&customer.id)
        .execute(&mut *tx)
        .await?;
        let payer = text(&bill, "customerName")
            .filter(|n| !n.is_empty())
            .or_else(|| Some(customer.name.clone()).filter(|n| !n.is_empty()))
            .unwrap_or_else(|| "Unknown".to_owned());
        record_income(
            &mut tx,
            Income {
                invoice: &number,
                amount,
                plan: Some(&plan.name),
                customer: &payer,
                notes: &format!(
                    "Payment via {} ({})",
                    callback.gateway, callback.payment_type
                ),
                by: None,
                at: now,
            },
        )
        .await?;
        let moved = wanted.is_some() && wanted != text(&bill, "p_id");
        settled = Some((
            Settled {
                expires,
                status,
                moved_to: target.filter(|_| moved),
            },
            cut_off,
            moved,
        ));
    }
    tx.commit().await?;

    // The bill is paid; nothing from here on fails the callback.
    after(state, callback, &bill, customer.as_ref(), amount).await;
    if let (Some(customer), Some(plan), Some((settled, cut_off, moved))) = (customer, plan, settled)
    {
        tell(
            state, &customer, &plan, &number, amount, id, &settled, clock,
        )
        .await;
        if let Err(error) = referral(pool, &customer.id).await {
            tracing::warn!(%error, "referral reward not recorded");
        }
        if cut_off || moved {
            let group = settled
                .moved_to
                .as_ref()
                .map(|p| p.group.as_str())
                .filter(|g| !g.is_empty())
                .unwrap_or(&plan.group);
            reopen(state, &customer, group, cut_off).await;
        }
        tracing::info!(
            order = callback.order_id,
            status = settled.status,
            "bill paid"
        );
    }
    Ok(())
}

/// Marks the attempt whose amount the gateway did not collect.
async fn flag(
    pool: &MySqlPool,
    order: &str,
    expected: i64,
    reported: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE payment_attempts SET mismatchFlagged = 1, gatewayAmount = ?, status = 'FAILED', errorMessage = ?, updatedAt = ?
          WHERE orderId = ?",
    )
    .bind(reported)
    .bind(format!("Amount mismatch: expected {expected}, got {reported}"))
    .bind(now_ms())
    .bind(order)
    .execute(pool)
    .await?;
    Ok(())
}

/// What happens for any paid bill, with a customer or not.
async fn after(
    state: &AppState,
    callback: &Callback,
    bill: &MySqlRow,
    customer: Option<&Customer>,
    amount: i64,
) {
    let number = text(bill, "invoiceNumber").unwrap_or_default();
    let typed = text(bill, "customerUsername").filter(|v| !v.is_empty());
    let username = customer
        .map(|c| c.username.clone())
        .filter(|v| !v.is_empty());
    if let Some(username) = typed.clone().or_else(|| username.clone()) {
        cancel_ont_tasks(state, &username).await;
    }
    let payer = text(bill, "customerName")
        .filter(|n| !n.is_empty())
        .or_else(|| customer.map(|c| c.name.clone()))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Unknown".to_owned());
    let id = text(bill, "id").unwrap_or_default();
    push::notify_admins(
        state,
        "payment_received",
        "Pembayaran Diterima",
        &format!(
            "{payer} - Pembayaran Rp {} diterima lewat {}",
            thousands(amount),
            callback.gateway
        ),
        &format!("/admin/invoices?id={id}"),
    )
    .await;
    let actor = username.or(typed).unwrap_or_else(|| "Customer".to_owned());
    audit::record(
        &state.pool,
        audit::Entry {
            username: &actor,
            role: None,
            action: "PAYMENT_RECEIVED",
            description: format!(
                "Payment received for invoice {number} - Rp {}",
                thousands(amount)
            ),
            module: "payment",
            ip_address: None,
            metadata: Some(json!({
                "invoiceId": id,
                "invoiceNumber": number,
                "amount": amount,
                "paymentGateway": callback.gateway,
                "paymentType": callback.payment_type,
                "transactionId": callback.transaction_id,
            })),
        },
    )
    .await;
}

/// The customer's WhatsApp and push, and the collectors'.
#[allow(clippy::too_many_arguments)]
async fn tell(
    state: &AppState,
    customer: &Customer,
    plan: &Plan,
    number: &str,
    amount: i64,
    invoice_id: &str,
    settled: &Settled,
    clock: CompanyClock,
) {
    billing_messages::after_payment(
        state,
        customer.id.clone(),
        Paid {
            ids: vec![invoice_id.to_owned()],
            number: number.to_owned(),
            amount,
            expires: settled.expires,
            with_place: true,
        },
        clock,
    );
    let (company, phone) = billing_messages::company(&state.pool).await;
    push::payment_success(
        state,
        &customer.id,
        &push::Settled {
            invoice: number,
            amount,
            plan: Some(&plan.name),
            expires: settled.expires,
            company: Some((&company, &phone)),
        },
        &clock,
    )
    .await;
    if let Err(error) = tell_collectors(state, customer, number, amount, None).await {
        tracing::warn!(%error, "collectors not told about a payment");
    }
}

/// The referrer's reward for a customer's first payment, once.
async fn referral(pool: &MySqlPool, user_id: &str) -> Result<(), sqlx::Error> {
    let referrer: Option<String> = sqlx::query_scalar::<_, Option<String>>(
        "SELECT referred_by_id FROM pppoe_users WHERE id = ?",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?
    .flatten();
    let Some(referrer) = referrer.filter(|r| !r.is_empty()) else {
        return Ok(());
    };
    let Some(company) = sqlx::query(
        "SELECT referralEnabled, referralRewardAmount, referralRewardType FROM companies LIMIT 1",
    )
    .fetch_optional(pool)
    .await?
    else {
        return Ok(());
    };
    if !company.try_get::<bool, _>("referralEnabled")?
        || text(&company, "referralRewardType").as_deref() != Some("FIRST_PAYMENT")
    {
        return Ok(());
    }
    let reward: Option<i64> = company.try_get("referralRewardAmount")?;
    let now = now_ms();
    // In one statement, so two callbacks cannot both find no reward.
    sqlx::query(
        "INSERT INTO referral_rewards (id, referrerId, referredId, amount, status, type, creditedAt, createdAt, updatedAt)
         SELECT ?, ?, ?, ?, 'CREDITED', 'FIRST_PAYMENT', ?, ?, ? FROM DUAL
          WHERE NOT EXISTS (SELECT 1 FROM referral_rewards WHERE referrerId = ? AND referredId = ?)
            AND (SELECT COUNT(*) FROM invoices WHERE userId = ? AND status = 'PAID') <= 1",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(&referrer)
    .bind(user_id)
    .bind(reward.unwrap_or(10_000))
    .bind(now)
    .bind(now)
    .bind(now)
    .bind(&referrer)
    .bind(user_id)
    .bind(user_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// Lets a customer who was cut off (or moved to another package) back in.
async fn reopen(state: &AppState, customer: &Customer, group: &str, was_cut_off: bool) {
    if let Err(error) = restore_radius(&state.pool, customer, group, was_cut_off).await {
        tracing::warn!(%error, "RADIUS restore after a payment failed");
        return;
    }
    if was_cut_off {
        let activated = sqlx::query(
            "UPDATE registration_requests SET status = 'ACTIVE', updatedAt = ? WHERE pppoeUserId = ? AND status = 'INSTALLED'",
        )
        .bind(now_ms())
        .bind(&customer.id)
        .execute(&state.pool)
        .await;
        if let Err(error) = activated {
            tracing::warn!(%error, "registration not marked active");
        }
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
}

#[cfg(test)]
mod tests {
    use super::bill_number;

    #[test]
    fn finds_the_bill_in_an_order_id() {
        assert_eq!(
            bill_number("INV-20261225-AB12CD-1798000000000-0a1b2c3d"),
            "INV-20261225-AB12CD"
        );
        assert_eq!(
            bill_number("INV-20261225-AB12CD-1798000000000"),
            "INV-20261225-AB12CD"
        );
        assert_eq!(bill_number("INV-20261225-AB12CD"), "INV-20261225-AB12CD");
    }
}

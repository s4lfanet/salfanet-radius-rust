//! A gateway callback for money that goes into a balance: a customer's `TOPUP-` order, or an agent's deposit.
//!
//! Meant to differ from the legacy route: a top-up bill that is already paid is never cancelled by a later expiry.
//!
//! Not in Rust yet: the e-mail.

use chrono::NaiveDateTime;
use salfanet_domain::audit;
use serde_json::json;
use sqlx::{MySqlPool, Row};

use crate::{
    AppState, billing_messages, collector_pay::text, collector_setoran::now_ms,
    collector_users::thousands, gateway_callback::Callback, push, whatsapp,
};

#[derive(Debug, thiserror::Error)]
pub(crate) enum Failure {
    #[error("AMOUNT_MISMATCH")]
    AmountMismatch,
    #[error("Voucher order not found: {0}")]
    NoOrder(String),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

fn paid(status: &str) -> bool {
    status == "settlement" || status == "capture"
}

fn given_up(status: &str) -> bool {
    matches!(status, "expire" | "cancel" | "deny" | "failed")
}

/// The bill's number inside a top-up order id: its first three parts.
fn top_up_number(order: &str) -> String {
    order.split('-').take(3).collect::<Vec<_>>().join("-")
}

const TOP_UP: &str =
    "SELECT i.id, i.invoiceNumber, i.amount, u.id AS u_id, u.name AS u_name, u.username
   FROM invoices i LEFT JOIN pppoe_users u ON u.id = i.userId";

/// The legacy rule for `TOPUP-TEMP-{milliseconds}`: a payment started before its bill was written.
async fn recent_top_up(
    pool: &MySqlPool,
    order: &str,
    amount: Option<i64>,
) -> Result<Option<sqlx::mysql::MySqlRow>, sqlx::Error> {
    let Some(since) = order
        .strip_prefix("TOPUP-TEMP-")
        .and_then(|millis| millis.parse::<i64>().ok())
        .and_then(|millis| chrono::DateTime::from_timestamp_millis(millis - 300_000))
    else {
        return Ok(None);
    };
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "{TOP_UP} WHERE i.invoiceType = 'TOPUP' AND i.status = 'PENDING' AND i.amount = COALESCE(?, i.amount)
            AND i.createdAt >= ? ORDER BY i.createdAt DESC LIMIT 1"
    )))
    .bind(amount)
    .bind(since.naive_utc())
    .fetch_optional(pool)
    .await
}

pub(crate) async fn top_up(
    state: &AppState,
    callback: &Callback,
    amount: Option<i64>,
) -> Result<(), Failure> {
    let pool = &state.pool;
    let order = callback.order_id.as_str();
    let mut bill = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{TOP_UP} WHERE i.invoiceNumber = ? LIMIT 1"
    )))
    .bind(top_up_number(order))
    .fetch_optional(pool)
    .await?;
    if bill.is_none() {
        bill = recent_top_up(pool, order, amount).await?;
    }
    // Accepted, as the legacy route does, so the gateway stops sending it.
    let Some(bill) = bill else {
        tracing::warn!(order, "no bill for this top-up");
        return Ok(());
    };
    let id: String = bill.try_get("id")?;
    if given_up(&callback.status) {
        sqlx::query(
            "UPDATE invoices SET status = 'CANCELLED', updatedAt = ? WHERE id = ? AND status <> 'PAID'",
        )
        .bind(now_ms())
        .bind(&id)
        .execute(pool)
        .await?;
        return Ok(());
    }
    if !paid(&callback.status) {
        return Ok(());
    }
    let billed: i64 = bill.try_get("amount")?;
    if let Some(reported) = amount.filter(|reported| *reported != billed) {
        sqlx::query(
            "UPDATE payment_attempts SET mismatchFlagged = 1, gatewayAmount = ?, status = 'FAILED', errorMessage = ?,
                    updatedAt = ? WHERE orderId = ?",
        )
        .bind(reported)
        .bind(format!("Amount mismatch: expected {billed}, got {reported}"))
        .bind(now_ms())
        .bind(order)
        .execute(pool)
        .await?;
        return Err(Failure::AmountMismatch);
    }
    let number = text(&bill, "invoiceNumber").unwrap_or_default();
    let customer = text(&bill, "u_id");
    let name = text(&bill, "u_name").unwrap_or_default();
    let username = text(&bill, "username").unwrap_or_default();
    let now = now_ms();
    let paid_at = callback.paid_at.map_or(now, |at| at.naive_utc());

    let mut tx = pool.begin().await?;
    let flipped = sqlx::query(
        "UPDATE invoices SET status = 'PAID', paidAt = ?, updatedAt = ? WHERE id = ? AND status <> 'PAID'",
    )
    .bind(paid_at)
    .bind(now)
    .bind(&id)
    .execute(&mut *tx)
    .await?;
    let Some(customer) = customer.filter(|_| flipped.rows_affected() > 0) else {
        tx.commit().await?;
        return Ok(());
    };
    let method = format!("{}_{}", callback.gateway, callback.payment_type);
    crate::payments_ledger::finish_pending(
        &mut tx,
        &id,
        billed,
        Some(&method),
        "completed",
        paid_at,
    )
    .await?;
    sqlx::query("UPDATE pppoe_users SET balance = balance + ?, updatedAt = ? WHERE id = ?")
        .bind(billed)
        .bind(now)
        .bind(&customer)
        .execute(&mut *tx)
        .await?;
    let balance: i64 =
        sqlx::query_scalar("SELECT CAST(balance AS SIGNED) FROM pppoe_users WHERE id = ?")
            .bind(&customer)
            .fetch_one(&mut *tx)
            .await?;
    // With the balance, so one is never there without the other.
    let category: Option<String> = sqlx::query_scalar(
        "SELECT id FROM transaction_categories WHERE type = 'INCOME' ORDER BY name = 'Top-Up Saldo' DESC, id LIMIT 1",
    )
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(category) = category {
        book(
            &mut tx,
            &category,
            billed,
            &format!("Top-Up Saldo - {name}"),
            &format!("TOPUP-{number}"),
            &format!("Payment via {}", callback.gateway),
            None,
            now,
        )
        .await?;
    }
    tx.commit().await?;

    push::notify_admins(
        state,
        "payment_received",
        "Pembayaran Diterima",
        &format!(
            "{} - Pembayaran Rp {} diterima lewat {}",
            if name.is_empty() { &username } else { &name },
            thousands(billed),
            callback.gateway
        ),
        &format!("/admin/invoices?id={id}"),
    )
    .await;
    record(
        state,
        &username,
        "CUSTOMER",
        "CUSTOMER_TOPUP",
        format!(
            "Customer {name} topped up Rp {} via {}",
            thousands(billed),
            callback.gateway
        ),
        "payment",
        json!({
            "userId": customer,
            "invoiceNumber": number,
            "amount": billed,
            "paymentGateway": callback.gateway,
            "transactionId": callback.transaction_id,
            "newBalance": balance,
        }),
    )
    .await;
    billing_messages::after_top_up(state, customer, number, billed);
    Ok(())
}

/// `false` when `id` is not a deposit.
pub(crate) async fn deposit(
    state: &AppState,
    callback: &Callback,
    amount: Option<i64>,
) -> Result<bool, Failure> {
    let pool = &state.pool;
    let id = callback.order_id.as_str();
    let Some(row) = sqlx::query(
        "SELECT d.agentId, d.amount, d.status, d.transactionId, a.name, a.phone
           FROM agent_deposits d JOIN agents a ON a.id = d.agentId WHERE d.id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(false);
    };
    if text(&row, "status").as_deref() != Some("PENDING") {
        return Ok(true);
    }
    let transaction = Some(callback.transaction_id.clone())
        .filter(|t| !t.is_empty())
        .or_else(|| text(&row, "transactionId"));
    let now = now_ms();
    if !paid(&callback.status) {
        let status = if given_up(&callback.status) {
            "FAILED"
        } else {
            "PENDING"
        };
        sqlx::query(
            "UPDATE agent_deposits SET status = ?, transactionId = ?, paidAt = NULL, updatedAt = ?
              WHERE id = ? AND status = 'PENDING'",
        )
        .bind(status)
        .bind(transaction)
        .bind(now)
        .bind(id)
        .execute(pool)
        .await?;
        return Ok(true);
    }
    let expected: i64 = row.try_get("amount")?;
    if amount.is_some_and(|reported| reported != expected) {
        return Err(Failure::AmountMismatch);
    }
    let agent: String = row.try_get("agentId")?;
    let name = text(&row, "name").unwrap_or_default();
    let paid_at: NaiveDateTime = callback.paid_at.map_or(now, |at| at.naive_utc());

    let mut tx = pool.begin().await?;
    let flipped = sqlx::query(
        "UPDATE agent_deposits SET status = 'PAID', transactionId = ?, paidAt = ?, updatedAt = ?
          WHERE id = ? AND status = 'PENDING'",
    )
    .bind(transaction)
    .bind(paid_at)
    .bind(now)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    if flipped.rows_affected() == 0 {
        return Ok(true);
    }
    sqlx::query("UPDATE agents SET balance = balance + ?, updatedAt = ? WHERE id = ?")
        .bind(expected)
        .bind(now)
        .bind(&agent)
        .execute(&mut *tx)
        .await?;
    let balance: i64 =
        sqlx::query_scalar("SELECT CAST(balance AS SIGNED) FROM agents WHERE id = ?")
            .bind(&agent)
            .fetch_one(&mut *tx)
            .await?;
    let category: Option<String> = sqlx::query_scalar(
        "SELECT id FROM transaction_categories WHERE name = 'Deposit Agent' LIMIT 1",
    )
    .fetch_optional(&mut *tx)
    .await?;
    let category = match category {
        Some(category) => category,
        None => {
            let new = uuid::Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO transaction_categories (id, name, type, description, isActive, createdAt, updatedAt)
                 VALUES (?, 'Deposit Agent', 'INCOME', 'Deposit saldo agent', 1, ?, ?)",
            )
            .bind(&new)
            .bind(now)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            new
        }
    };
    book(
        &mut tx,
        &category,
        expected,
        &format!("Deposit agent {name}"),
        &format!("AGENT-DEPOSIT-{id}"),
        &format!("Agent: {name}, Method: {}", callback.gateway),
        Some("system"),
        now,
    )
    .await?;
    tx.commit().await?;

    let (added, total) = (thousands(expected), thousands(balance));
    push::agent(
        state,
        &agent,
        "deposit_success",
        "Deposit Berhasil",
        &format!("Deposit sebesar Rp {added} berhasil. Saldo baru: Rp {total}"),
    )
    .await;
    push::notify_admins(
        state,
        "agent_deposit",
        "Deposit Agen",
        &format!("{name} deposit Rp {added} lewat {}", callback.gateway),
        "/admin/hotspot/agent",
    )
    .await;
    record(
        state,
        &name,
        "AGENT",
        "AGENT_DEPOSIT",
        format!("Agent {name} deposited Rp {added} via {}", callback.gateway),
        "agent",
        json!({
            "agentId": agent,
            "depositId": id,
            "amount": expected,
            "paymentGateway": callback.gateway,
            "transactionId": callback.transaction_id,
            "newBalance": balance,
        }),
    )
    .await;
    if let (Some(client), Some(phone)) = (
        state.whatsapp.clone(),
        text(&row, "phone").filter(|p| !p.is_empty()),
    ) {
        let company = billing_messages::company(pool).await.0;
        let message = format!(
            "Halo {name},\n\nTop-up saldo agent Anda berhasil!\n\nJumlah: Rp {added}\nSaldo baru: Rp {total}\nGateway: {}\n\nTerima kasih!\n{}",
            callback.gateway,
            if company.is_empty() { "ISP" } else { &company },
        );
        let pool = pool.clone();
        // The callback never waits for the WhatsApp gateway.
        tokio::spawn(async move {
            if let Err(error) = whatsapp::send_message(&pool, &client, &phone, &message).await {
                tracing::warn!(%error, "WhatsApp after a deposit not sent");
            }
        });
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn book(
    tx: &mut sqlx::Transaction<'_, sqlx::MySql>,
    category: &str,
    amount: i64,
    description: &str,
    reference: &str,
    notes: &str,
    by: Option<&str>,
    now: NaiveDateTime,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO transactions (id, categoryId, type, amount, description, date, reference, notes, createdBy, createdAt, updatedAt)
         VALUES (?, ?, 'INCOME', ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(category)
    .bind(amount)
    .bind(description)
    .bind(now)
    .bind(reference)
    .bind(notes)
    .bind(by)
    .bind(now)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn record(
    state: &AppState,
    username: &str,
    role: &str,
    action: &str,
    description: String,
    module: &str,
    metadata: serde_json::Value,
) {
    audit::record(
        &state.pool,
        audit::Entry {
            username,
            role: Some(role),
            action,
            description,
            module,
            ip_address: None,
            metadata: Some(metadata),
        },
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::top_up_number;

    #[test]
    fn finds_the_bill_in_a_top_up_order_id() {
        assert_eq!(
            top_up_number("TOPUP-1798000000000-001-abc"),
            "TOPUP-1798000000000-001"
        );
        assert_eq!(
            top_up_number("TOPUP-TEMP-1798000000000"),
            "TOPUP-TEMP-1798000000000"
        );
    }
}

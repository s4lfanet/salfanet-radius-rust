//! The invoice jobs of `invoice-jobs.ts` that only touch the database.

use chrono::NaiveDateTime;
use chrono_tz::Tz;
use salfanet_domain::period::CompanyClock;
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row};

use crate::{collector_pay::text, collector_setoran::now_ms};

/// `runInvoiceStatusUpdate`: an unpaid invoice past its due date becomes overdue.
pub(crate) async fn mark_overdue(pool: &MySqlPool) -> Result<Value, sqlx::Error> {
    let now = now_ms();
    let changed = sqlx::query(
        "UPDATE invoices SET status = 'OVERDUE', updatedAt = ? WHERE status = 'PENDING' AND dueDate < ?",
    )
    .bind(now)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(json!({ "updated": changed.rows_affected() }))
}

/// `runInvoiceAutoCancel`: an unpaid renewal bill of an active prepaid customer is stale once their expiry is on a
/// later calendar day than its due date. The day is that of `zone`, which the legacy backend takes from
/// `NEXT_PUBLIC_TIMEZONE`, not from the company record.
pub(crate) async fn cancel_stale(pool: &MySqlPool, zone: Tz) -> Result<Value, sqlx::Error> {
    let candidates = sqlx::query(
        "SELECT i.id, i.invoiceNumber, i.dueDate, i.customerName, u.username, u.expiredAt
           FROM invoices i JOIN pppoe_users u ON u.id = i.userId
          WHERE i.status IN ('PENDING', 'OVERDUE') AND i.invoiceType = 'RENEWAL' AND u.status = 'active'
            AND u.subscriptionType = 'PREPAID' AND u.expiredAt IS NOT NULL
          ORDER BY i.id",
    )
    .fetch_all(pool)
    .await?;
    let clock = CompanyClock::new(zone);
    let day = |instant: NaiveDateTime| clock.today(instant.and_utc());

    let mut ids: Vec<String> = Vec::new();
    let mut details: Vec<String> = Vec::new();
    for row in &candidates {
        let due: NaiveDateTime = row.try_get("dueDate")?;
        let expires: NaiveDateTime = row.try_get("expiredAt")?;
        if day(expires) <= day(due) {
            continue;
        }
        let name = text(row, "customerName")
            .filter(|v| !v.is_empty())
            .or_else(|| text(row, "username").filter(|v| !v.is_empty()))
            .unwrap_or_else(|| "unknown".to_owned());
        let number = text(row, "invoiceNumber").unwrap_or_default();
        details.push(format!(
            "{number} ({name}, due {}, user expired {})",
            day(due).format("%Y-%m-%d"),
            day(expires).format("%Y-%m-%d")
        ));
        ids.push(text(row, "id").unwrap_or_default());
    }
    if ids.is_empty() {
        return Ok(json!({ "cancelled": 0, "total": candidates.len(), "details": [] }));
    }

    let mut update =
        sqlx::QueryBuilder::new("UPDATE invoices SET status = 'CANCELLED', updatedAt = ");
    update.push_bind(now_ms());
    update.push(" WHERE id IN (");
    let mut list = update.separated(", ");
    for id in &ids {
        list.push_bind(id);
    }
    update.push(")");
    let cancelled = update.build().execute(pool).await?.rows_affected();

    if let Err(error) = record(pool, cancelled, &ids, &details).await {
        tracing::warn!(%error, "stale invoice cancellation not logged");
    }
    Ok(json!({ "cancelled": cancelled, "total": candidates.len(), "details": details }))
}

async fn record(
    pool: &MySqlPool,
    cancelled: u64,
    ids: &[String],
    details: &[String],
) -> Result<(), sqlx::Error> {
    let listed: String = details.join("; ").chars().take(500).collect();
    sqlx::query(
        "INSERT INTO activity_logs (id, username, action, description, module, status, metadata, createdAt)
         VALUES (?, 'system', 'auto_cancel_stale_invoice', ?, 'invoice', 'success', ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(format!(
        "Auto-cancelled {cancelled} stale invoice(s): {listed}"
    ))
    .bind(json!({ "cancelledIds": ids, "count": cancelled }).to_string())
    .bind(now_ms())
    .execute(pool)
    .await?;
    Ok(())
}

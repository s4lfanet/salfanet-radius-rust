//! The cron jobs that only delete old rows, as the legacy route does: same ages, same result keys.

use std::time::Duration;

use chrono::{Duration as Days, NaiveDateTime};
use serde_json::{Value, json};
use sqlx::MySqlPool;

use crate::collector_setoran::now_ms;

fn ago(days: i64) -> NaiveDateTime {
    now_ms() - Days::days(days)
}

pub async fn activity_logs(pool: &MySqlPool) -> Result<Value, sqlx::Error> {
    let month = ago(30);
    let deleted = sqlx::query("DELETE FROM activity_logs WHERE createdAt < ?")
        .bind(month)
        .execute(pool)
        .await?
        .rows_affected();
    // The collector bell lists 30 days; read notices go then, unread ones after 60.
    let collector = sqlx::query(
        "DELETE FROM collector_notifications
          WHERE (readAt IS NOT NULL AND createdAt < ?) OR createdAt < ?",
    )
    .bind(month)
    .bind(ago(60))
    .execute(pool)
    .await?
    .rows_affected();
    // The customer app only looks back 7 days.
    let customer = sqlx::query("DELETE FROM customer_app_notices WHERE createdAt < ?")
        .bind(ago(7))
        .execute(pool)
        .await?
        .rows_affected();
    Ok(json!({
        "deleted": deleted,
        "collectorNotifications": collector,
        "customerAppNotices": customer,
    }))
}

pub async fn webhook_logs(pool: &MySqlPool) -> Result<Value, sqlx::Error> {
    let deleted = sqlx::query("DELETE FROM webhook_logs WHERE createdAt < ?")
        .bind(ago(7))
        .execute(pool)
        .await?
        .rows_affected();
    Ok(json!({ "deleted": deleted }))
}

/// Deletes in batches, so that no table is locked for long. The caller's query ends in `LIMIT {size}`.
macro_rules! batched {
    ($pool:expr, $size:expr, $rounds:expr, $query:expr) => {{
        let mut total = 0;
        for _ in 0..$rounds {
            let affected = $query.execute($pool).await?.rows_affected();
            total += affected;
            if affected < $size {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        total
    }};
}

pub async fn cron_history(pool: &MySqlPool) -> Result<Value, sqlx::Error> {
    let cutoff = ago(30);
    let deleted = batched!(
        pool,
        5000,
        100,
        sqlx::query("DELETE FROM cron_history WHERE startedAt < ? LIMIT 5000").bind(cutoff)
    );
    Ok(json!({ "deleted": deleted }))
}

/// `authdate` is FreeRADIUS's local wall clock, so it is compared with the database's own `NOW()`; the pool leaves
/// the session time zone as the server has it.
pub async fn radpostauth(pool: &MySqlPool) -> Result<Value, sqlx::Error> {
    let deleted = batched!(
        pool,
        10000,
        300,
        sqlx::query("DELETE FROM radpostauth WHERE authdate < NOW() - INTERVAL 30 DAY LIMIT 10000")
    );
    Ok(json!({ "deleted": deleted, "keptDays": 30 }))
}

/// Raw employee location points older than 90 days.
pub async fn location_pings(pool: &MySqlPool) -> Result<Value, sqlx::Error> {
    let cutoff = ago(90);
    let deleted = batched!(
        pool,
        5000,
        200,
        sqlx::query("DELETE FROM location_pings WHERE recorded_at < ? LIMIT 5000").bind(cutoff)
    );
    Ok(json!({ "deleted": deleted }))
}

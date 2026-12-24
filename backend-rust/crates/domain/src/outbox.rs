//! `enqueueTask` of the legacy `external-task.service.ts`: work for routers, sessions and messages that a worker
//! does after the request. Rust writes the same rows; it has no worker yet.

use chrono::{NaiveDateTime, TimeDelta};
use serde_json::Value;
use sqlx::{MySql, Transaction};

/// One task per entity and operation: asking again puts it back in the queue with the new payload.
pub async fn enqueue(
    tx: &mut Transaction<'_, MySql>,
    entity_id: &str,
    operation: &str,
    payload: &Value,
    now: NaiveDateTime,
) -> Result<(), sqlx::Error> {
    let entity = "pppoe_user";
    sqlx::query(
        "INSERT INTO external_task
           (id, entity_type, entity_id, operation, status, retry_count, max_retries, payload, next_retry_at,
            created_at, updated_at)
         VALUES (?, ?, ?, ?, 'PENDING', 0, 5, ?, ?, ?, ?)
         ON DUPLICATE KEY UPDATE status = 'PENDING', retry_count = 0, payload = VALUES(payload), last_error = NULL,
            next_retry_at = VALUES(next_retry_at), failed_at = NULL, completed_at = NULL,
            updated_at = VALUES(updated_at)",
    )
    .bind(format!("{entity}:{entity_id}:{operation}"))
    .bind(entity)
    .bind(entity_id)
    .bind(operation)
    .bind(payload.to_string())
    .bind(now + TimeDelta::seconds(30))
    .bind(now)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

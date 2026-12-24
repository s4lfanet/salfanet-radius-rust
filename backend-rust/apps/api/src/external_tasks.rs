//! The `external_task_processor` job: runs the queued router and session work (`external-task-processor.service.ts`).
//!
//! Only the operations Rust can do are claimed. Messages (`send_wa`, `send_email`) and `sync_radius` stay queued.
//! Unlike the legacy worker, a PPP secret the router did not take is retried instead of being recorded as done.

use chrono::{NaiveDateTime, TimeDelta};
use salfanet_integrations::mikrotik::{Endpoint, sync};
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row};

use crate::{AppState, collector_setoran::now_ms, router_access};

const PER_RUN: usize = 20;
/// Seconds before the next try, by the number of tries already made.
const BACKOFF: [i64; 5] = [30, 120, 300, 900, 1800];

struct Task {
    id: String,
    operation: String,
    payload: Value,
    retries: i32,
    max_retries: i32,
}

/// Takes the oldest due task. Another worker that takes it first wins.
async fn claim(pool: &MySqlPool, now: NaiveDateTime) -> Result<Option<Task>, sqlx::Error> {
    loop {
        let row = sqlx::query(
            "SELECT id, operation, CAST(payload AS CHAR) AS payload, retry_count, max_retries FROM external_task
              WHERE status = 'PENDING' AND next_retry_at <= ?
                AND (operation IN ('reload_radius', 'coa_disconnect') OR operation LIKE 'sync\\_mikrotik\\_arp\\_%'
                  OR operation LIKE 'sync\\_mikrotik\\_hotspot\\_%'
                  OR operation IN ('sync_mikrotik_create', 'sync_mikrotik_delete'))
              ORDER BY next_retry_at LIMIT 1",
        )
        .bind(now)
        .fetch_optional(pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let id: String = row.try_get("id")?;
        let claimed = sqlx::query(
            "UPDATE external_task SET status = 'PROCESSING', last_attempt_at = ?, updated_at = ?
              WHERE id = ? AND status = 'PENDING'",
        )
        .bind(now)
        .bind(now)
        .bind(&id)
        .execute(pool)
        .await?;
        if claimed.rows_affected() == 1 {
            let payload: String = row.try_get("payload")?;
            return Ok(Some(Task {
                id,
                operation: row.try_get("operation")?,
                payload: serde_json::from_str(&payload).unwrap_or_default(),
                retries: row.try_get("retry_count")?,
                max_retries: row.try_get("max_retries")?,
            }));
        }
    }
}

async fn succeeded(pool: &MySqlPool, task: &Task, result: &str) -> Result<(), sqlx::Error> {
    let now = now_ms();
    sqlx::query(
        "UPDATE external_task SET status = 'SUCCESS', result = ?, last_error = NULL, completed_at = ?,
                next_retry_at = NULL, updated_at = ?
          WHERE id = ?",
    )
    .bind(result.chars().take(2000).collect::<String>())
    .bind(now)
    .bind(now)
    .bind(&task.id)
    .execute(pool)
    .await?;
    Ok(())
}

async fn retry_later(pool: &MySqlPool, task: &Task, error: &str) -> Result<(), sqlx::Error> {
    let now = now_ms();
    let tries = task.retries.saturating_add(1);
    let dead = tries >= task.max_retries;
    let wait = usize::try_from(task.retries)
        .ok()
        .and_then(|n| BACKOFF.get(n))
        .unwrap_or(&BACKOFF[BACKOFF.len() - 1]);
    sqlx::query(
        "UPDATE external_task SET status = ?, retry_count = ?, last_error = ?, next_retry_at = ?, failed_at = ?,
                updated_at = ?
          WHERE id = ?",
    )
    .bind(if dead { "DEAD" } else { "PENDING" })
    .bind(tries)
    .bind(error.chars().take(2000).collect::<String>())
    .bind((!dead).then(|| now + TimeDelta::seconds(*wait)))
    .bind(dead.then_some(now))
    .bind(now)
    .bind(&task.id)
    .execute(pool)
    .await?;
    Ok(())
}

fn text<'a>(payload: &'a Value, name: &str) -> Option<&'a str> {
    payload.get(name).and_then(Value::as_str)
}

fn needed<'a>(payload: &'a Value, name: &str, message: &str) -> Result<&'a str, String> {
    text(payload, name)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| message.to_owned())
}

async fn endpoint(pool: &MySqlPool, payload: &Value, missing: &str) -> Result<Endpoint, String> {
    let router = needed(payload, "routerId", missing)?;
    router_access::endpoint(pool, router)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "router of a queued task not read");
            "Database query failed".to_owned()
        })?
        .ok_or_else(|| "Router not found or missing credentials".to_owned())
}

fn account(payload: &Value) -> sync::Account<'_> {
    sync::Account {
        username: text(payload, "username").unwrap_or_default(),
        password: text(payload, "password"),
        profile: text(payload, "profile"),
        address: text(payload, "ipAddress"),
        disabled: payload
            .get("disabled")
            .and_then(Value::as_bool)
            .unwrap_or_default(),
        comment: text(payload, "comment"),
    }
}

/// The customer may have been cut off or restored since the task was queued; the current status wins.
async fn ppp_secret(pool: &MySqlPool, payload: &Value) -> Result<String, String> {
    const MISSING: &str = "Missing routerId or username in payload";
    let username = needed(payload, "username", MISSING)?;
    let router = endpoint(pool, payload, MISSING).await?;
    let mut secret = account(payload);
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM pppoe_users WHERE username = ? LIMIT 1")
            .bind(username)
            .fetch_optional(pool)
            .await
            .unwrap_or_default();
    match status.as_deref() {
        Some("isolated") => {
            secret.profile = Some("isolir");
            secret.disabled = false;
        }
        Some("stop" | "blocked") => secret.disabled = true,
        _ => {}
    }
    sync::put_ppp_secret(&router, &secret)
        .await
        .map(|message| format!("MikroTik create for {username}: {message}"))
        .map_err(|error| error.to_string())
}

async fn ppp_delete(pool: &MySqlPool, payload: &Value) -> Result<String, String> {
    const MISSING: &str = "Missing routerId or username in payload";
    let username = needed(payload, "username", MISSING)?;
    let router = endpoint(pool, payload, MISSING).await?;
    sync::delete_ppp_secret(&router, username, text(payload, "requireCommentPrefix"))
        .await
        .map(|message| format!("MikroTik delete for {username}: {message}"))
        .map_err(|error| error.to_string())
}

async fn arp(pool: &MySqlPool, payload: &Value, action: &str) -> Result<String, String> {
    let address = text(payload, "ipAddress")
        .or_else(|| text(payload, "newIpAddress"))
        .unwrap_or_default();
    // The update task carries `newIpAddress`; the legacy worker asks for `ipAddress` and so never applies it.
    if action != "delete" && address.is_empty() {
        return Err("Missing ipAddress in ARP payload".to_owned());
    }
    let router = endpoint(pool, payload, "Missing routerId in ARP payload").await?;
    let old = text(payload, "oldIpAddress");
    let done = if action == "delete" {
        sync::delete_arp(&router, address).await
    } else {
        sync::put_arp(
            &router,
            address,
            text(payload, "macAddress"),
            text(payload, "comment"),
            action == "update",
            old,
        )
        .await
    };
    done.map(|message| format!("MikroTik ARP {action} for {address}: {message}"))
        .map_err(|error| error.to_string())
}

async fn hotspot(pool: &MySqlPool, payload: &Value, action: &str) -> Result<String, String> {
    const MISSING: &str = "Missing routerId or username in hotspot payload";
    // The update task names the user `newUsername`; the legacy worker asks for `username` and so never applies it.
    let username = text(payload, "username")
        .or_else(|| text(payload, "newUsername"))
        .filter(|v| !v.is_empty())
        .ok_or(MISSING)?;
    let router = endpoint(pool, payload, MISSING).await?;
    let user = sync::Account {
        username,
        ..account(payload)
    };
    let done = match action {
        "delete" => sync::delete_hotspot_user(&router, username).await,
        _ => {
            sync::put_hotspot_user(
                &router,
                &user,
                action == "update",
                text(payload, "oldUsername"),
            )
            .await
        }
    };
    done.map(|message| format!("MikroTik Hotspot {action} for {username}: {message}"))
        .map_err(|error| error.to_string())
}

async fn execute(state: &AppState, task: &Task) -> Result<String, String> {
    let pool = &state.pool;
    let payload = &task.payload;
    match task.operation.as_str() {
        // The list of routers FreeRADIUS accepts is kept up to date by the check the installer schedules.
        "reload_radius" => Ok("Left to the router list check".to_owned()),
        "coa_disconnect" => {
            let username = needed(payload, "username", "Missing username in payload")?;
            router_access::try_disconnect(pool, username)
                .await
                .map_err(|error| {
                    tracing::warn!(%error, username, "queued disconnect failed");
                    "Database query failed".to_owned()
                })?;
            Ok(format!("CoA disconnect sent for {username}"))
        }
        "sync_mikrotik_create" => ppp_secret(pool, payload).await,
        "sync_mikrotik_delete" => ppp_delete(pool, payload).await,
        "sync_mikrotik_arp_create" => arp(pool, payload, "create").await,
        "sync_mikrotik_arp_update" => arp(pool, payload, "update").await,
        "sync_mikrotik_arp_delete" => arp(pool, payload, "delete").await,
        "sync_mikrotik_hotspot_create" => hotspot(pool, payload, "create").await,
        "sync_mikrotik_hotspot_update" => hotspot(pool, payload, "update").await,
        "sync_mikrotik_hotspot_delete" => hotspot(pool, payload, "delete").await,
        other => Err(format!("Unknown operation: {other}")),
    }
}

/// Runs up to twenty due tasks, one after another. The result has the legacy shape.
pub(crate) async fn run(state: &AppState) -> Result<Value, sqlx::Error> {
    let (mut succeeded_count, mut failed_count) = (0u32, 0u32);
    for _ in 0..PER_RUN {
        let Some(task) = claim(&state.pool, now_ms()).await? else {
            break;
        };
        match execute(state, &task).await {
            Ok(result) => {
                succeeded(&state.pool, &task, &result).await?;
                succeeded_count += 1;
            }
            Err(error) => {
                tracing::warn!(task = %task.operation, %error, "queued task failed");
                retry_later(&state.pool, &task, &error).await?;
                failed_count += 1;
            }
        }
    }
    Ok(json!({
        "processed": succeeded_count + failed_count,
        "succeeded": succeeded_count,
        "failed": failed_count,
        "errors": [],
    }))
}

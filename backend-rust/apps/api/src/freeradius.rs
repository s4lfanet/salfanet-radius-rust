//! `/api/freeradius/{status,start,stop,restart,cleanup-stale}`: the service page of the panel.

use std::{sync::Arc, time::Duration};

use axum::{Json, extract::State, http::HeaderMap};
use chrono::{DateTime, Utc};
use salfanet_integrations::systemd::{self, UnitState};
use serde_json::{Value, json};
use sqlx::MySqlPool;

use crate::{AppState, admin::require, error::ApiError};

const UNIT: &str = "freeradius";

// No traffic and no session time for ten minutes: the login never became a session.
const STALE: &str = "acctstoptime IS NULL
    AND (acctsessiontime = 0 OR acctsessiontime IS NULL)
    AND (acctinputoctets = 0 OR acctinputoctets IS NULL)
    AND (acctoutputoctets = 0 OR acctoutputoctets IS NULL)
    AND acctstarttime < DATE_SUB(NOW(), INTERVAL 10 MINUTE)";

async fn running() -> bool {
    systemd::unit_state(UNIT).await == UnitState::Active
}

/// The legacy text, days labelled `h` and all.
fn uptime(seconds: i64) -> String {
    let (days, hours) = (seconds / 86_400, seconds % 86_400 / 3_600);
    let (minutes, rest) = (seconds % 3_600 / 60, seconds % 60);
    if days > 0 {
        format!("{days}h {hours:02}m {rest:02}s")
    } else {
        format!("{hours:02}h {minutes:02}m {rest:02}s")
    }
}

/// A number as JavaScript prints it: no `.0` on a whole one.
fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        #[allow(clippy::cast_possible_truncation)] // integral and in range
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

#[derive(Default)]
struct Counts {
    active: i64,
    stale: i64,
    auth: i64,
    acct: i64,
}

async fn count(pool: &MySqlPool, sql: String) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .fetch_one(pool)
        .await
}

/// Like the legacy route, a failing count leaves it and the ones after it at zero.
async fn counts(pool: &MySqlPool) -> Counts {
    let mut counts = Counts::default();
    let read = async {
        counts.active = count(
            pool,
            "SELECT COUNT(*) FROM radacct WHERE acctstoptime IS NULL AND NOT (
                (acctsessiontime = 0 OR acctsessiontime IS NULL)
                AND (acctinputoctets = 0 OR acctinputoctets IS NULL)
                AND (acctoutputoctets = 0 OR acctoutputoctets IS NULL)
                AND acctstarttime < DATE_SUB(NOW(), INTERVAL 10 MINUTE))"
                .to_owned(),
        )
        .await?;
        counts.stale = count(pool, format!("SELECT COUNT(*) FROM radacct WHERE {STALE}"))
            .await
            .unwrap_or(0);
        counts.auth = count(pool, "SELECT COUNT(*) FROM radpostauth".to_owned())
            .await
            .unwrap_or(0);
        counts.acct = count(pool, "SELECT COUNT(*) FROM radacct".to_owned()).await?;
        Ok::<_, sqlx::Error>(())
    }
    .await;
    if let Err(error) = read {
        tracing::warn!(%error, "radacct statistics not read");
    }
    counts
}

pub async fn status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["settings.view"]).await?;
    let up = running().await;
    let process = if up {
        systemd::process(UNIT).await
    } else {
        systemd::Process::default()
    };
    let started: Option<DateTime<Utc>> = process
        .since
        .and_then(|seconds| DateTime::from_timestamp(seconds, 0));
    let start_time = started.map_or_else(String::new, |at| {
        at.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
    });
    let version = systemd::freeradius_version().await;
    let counts = counts(&state.pool).await;
    Ok(Json(json!({
        "success": true,
        "status": {
            "running": up,
            "pid": process.pid,
            "uptime": started.map_or_else(String::new, |at| uptime((Utc::now() - at).num_seconds().max(0))),
            "cpu": number(process.cpu),
            "memory": number(process.memory),
            "memoryMB": number(process.memory_mb),
            "version": version,
            "startTime": start_time,
            "activeConnections": counts.active,
            "staleSessions": counts.stale,
            "totalAuthRequests": counts.auth,
            "totalAcctRequests": counts.acct,
            "lastRestart": start_time,
        }
    })))
}

/// Runs the command, waits as long as the legacy route and asks what state the service is in.
async fn change(
    state: &AppState,
    headers: &HeaderMap,
    action: &str,
    wait: u64,
    want_running: bool,
    done: &'static str,
    failed: &'static str,
) -> Result<Json<Value>, ApiError> {
    require(state, headers, &["settings.edit"]).await?;
    systemd::control(action, UNIT).await;
    tokio::time::sleep(Duration::from_secs(wait)).await;
    if running().await != want_running {
        return Err(ApiError::Unsuccessful(failed));
    }
    Ok(Json(json!({ "success": true, "message": done })))
}

pub async fn start(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let done = "FreeRADIUS started successfully";
    change(
        &state,
        &headers,
        "start",
        2,
        true,
        done,
        "Service failed to start",
    )
    .await
}

pub async fn stop(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let done = "FreeRADIUS stopped successfully";
    change(
        &state,
        &headers,
        "stop",
        1,
        false,
        done,
        "Service failed to stop",
    )
    .await
}

pub async fn restart(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let done = "FreeRADIUS restarted successfully";
    change(
        &state,
        &headers,
        "restart",
        2,
        true,
        done,
        "Service failed to restart",
    )
    .await
}

pub async fn cleanup_stale(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["settings.edit"]).await?;
    let close = |cause: &str, condition: &str| {
        format!(
            "UPDATE radacct SET acctstoptime = NOW(), acctterminatecause = '{cause}' WHERE {condition}"
        )
    };
    let run = async {
        let stale = sqlx::query(sqlx::AssertSqlSafe(close("Stale-Session-Cleanup", STALE)))
            .execute(&state.pool)
            .await?
            .rows_affected();
        // Very old sessions close regardless of traffic: the router may have restarted and forgotten them.
        let old = sqlx::query(sqlx::AssertSqlSafe(close(
            "NAS-Reboot-Cleanup",
            "acctstoptime IS NULL AND acctupdatetime < DATE_SUB(NOW(), INTERVAL 7 DAY)",
        )))
        .execute(&state.pool)
        .await?
        .rows_affected();
        Ok::<_, sqlx::Error>((stale, old))
    };
    let (stale, old) = run.await.map_err(|error| {
        tracing::error!(%error, "stale session cleanup failed");
        ApiError::Failed("Cleanup failed")
    })?;
    let total = stale + old;
    Ok(Json(json!({
        "success": true,
        "message": format!("Cleanup selesai: {total} stale session ditutup"),
        "cleanedStale": stale,
        "cleanedOld": old,
        "total": total,
    })))
}

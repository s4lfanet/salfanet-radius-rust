//! `POST /api/cron`: runs one scheduled job, for the cron runner (`x-cron-secret`) or a super admin.
//!
//! Only `pppoe_auto_isolir`, `auto_stop`, `invoice_status_update`, `invoice_auto_cancel`, `invoice_generate`,
//! `invoice_reminder`, `auto_renewal`, `external_task_processor`, `hotspot_voucher_sync`,
//! `hotspot_sync`, `pppoe_session_sync` and the five cleanup jobs are in Rust so far; every other job of the legacy list is answered with 501, never with
//! a success it did not earn. Nothing runs unless `RUST_CRON_ENABLED=true`, as the legacy backend runs
//! the same jobs; the jobs that cut a customer off also need `RUST_ROUTER_ACCESS_ENABLED=true`, because doing it in the
//! database alone would leave the router open.

use std::{sync::Arc, time::Duration};

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use chrono::Utc;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::MySqlPool;

use crate::{
    AppState, admin, auto_isolir, auto_renewal, auto_stop, cleanup, collector_setoran::now_ms,
    error::ApiError, external_tasks, hotspot_status, hotspot_sync, invoice_generate, invoice_jobs,
    invoice_reminder, pppoe_session_sync,
};

const INTERNAL: &str = "Internal server error";
const LOCK_TTL: Duration = Duration::from_secs(30 * 60);

/// `CRON_JOB_DEFS`: the job types the legacy backend knows.
const JOBS: [&str; 32] = [
    "hotspot_sync",
    "pppoe_auto_isolir",
    "agent_sales",
    "invoice_generate",
    "invoice_reminder",
    "invoice_status_update",
    "invoice_auto_cancel",
    "notification_check",
    "session_monitor",
    "disconnect_sessions",
    "auto_renewal",
    "activity_log_cleanup",
    "webhook_log_cleanup",
    "freeradius_health",
    "pppoe_session_sync",
    "suspend_check",
    "tracking_cleanup",
    "cron_history_cleanup",
    "radius_sync_retry",
    "radius_reconciliation",
    "external_task_processor",
    "financial_reconciliation",
    "hotspot_voucher_sync",
    "olt_poll",
    "radpostauth_cleanup",
    "telegram_backup",
    "acs_alert",
    "network_incidents",
    "connectivity_monitor",
    "pppoe_event_flush",
    "rx_anomaly",
    "auto_stop",
];

fn known(job: &str) -> bool {
    JOBS.contains(&job)
}

/// The jobs this backend runs.
#[derive(Clone, Copy)]
enum Job {
    Isolir,
    Stop,
    InvoiceStatus,
    InvoiceAutoCancel,
    InvoiceGenerate,
    InvoiceReminder,
    AutoRenewal,
    ActivityLogCleanup,
    WebhookLogCleanup,
    CronHistoryCleanup,
    RadpostauthCleanup,
    TrackingCleanup,
    ExternalTasks,
    VoucherStatus,
    SessionSync,
    HotspotSync,
}

impl Job {
    fn parse(job: &str) -> Option<Self> {
        match job {
            "pppoe_auto_isolir" => Some(Self::Isolir),
            "auto_stop" => Some(Self::Stop),
            "invoice_status_update" => Some(Self::InvoiceStatus),
            "invoice_auto_cancel" => Some(Self::InvoiceAutoCancel),
            "invoice_generate" => Some(Self::InvoiceGenerate),
            "invoice_reminder" => Some(Self::InvoiceReminder),
            "auto_renewal" => Some(Self::AutoRenewal),
            "activity_log_cleanup" => Some(Self::ActivityLogCleanup),
            "webhook_log_cleanup" => Some(Self::WebhookLogCleanup),
            "cron_history_cleanup" => Some(Self::CronHistoryCleanup),
            "radpostauth_cleanup" => Some(Self::RadpostauthCleanup),
            "tracking_cleanup" => Some(Self::TrackingCleanup),
            "external_task_processor" => Some(Self::ExternalTasks),
            "hotspot_voucher_sync" => Some(Self::VoucherStatus),
            "pppoe_session_sync" => Some(Self::SessionSync),
            "hotspot_sync" => Some(Self::HotspotSync),
            _ => None,
        }
    }

    /// Whether the job changes router accounts.
    fn needs_router(self) -> bool {
        matches!(
            self,
            Self::Isolir | Self::Stop | Self::AutoRenewal | Self::ExternalTasks
        )
    }

    /// `manual`: started by an admin, not by the cron runner.
    async fn run(self, state: &AppState, manual: bool) -> Result<Done, sqlx::Error> {
        Ok(match self {
            Self::Isolir => {
                let outcome = auto_isolir::run(state).await?;
                Done {
                    label: "Auto Isolir PPPoE",
                    result: outcome.json(),
                }
            }
            Self::Stop => {
                let outcome = auto_stop::run(state).await?;
                Done {
                    label: "Auto Stop",
                    result: outcome.json(),
                }
            }
            Self::InvoiceStatus => Done {
                label: "Invoice Status Update",
                result: invoice_jobs::mark_overdue(&state.pool).await?,
            },
            Self::InvoiceAutoCancel => Done {
                label: "Invoice Auto-Cancel",
                result: invoice_jobs::cancel_stale(&state.pool, state.fallback_timezone).await?,
            },
            Self::InvoiceGenerate => {
                let outcome = invoice_generate::run(state, manual).await?;
                Done {
                    label: "Invoice Generate",
                    result: outcome.json(),
                }
            }
            Self::InvoiceReminder => Done {
                label: "Invoice Reminder",
                result: invoice_reminder::run(state, manual).await?.json(),
            },
            Self::AutoRenewal => Done {
                label: "Auto Renewal",
                result: auto_renewal::run(state).await?.json(),
            },
            Self::ActivityLogCleanup => Done {
                label: "Activity Log Cleanup",
                result: cleanup::activity_logs(&state.pool).await?,
            },
            Self::WebhookLogCleanup => Done {
                label: "Webhook Log Cleanup",
                result: cleanup::webhook_logs(&state.pool).await?,
            },
            Self::CronHistoryCleanup => Done {
                label: "History Cleanup",
                result: cleanup::cron_history(&state.pool).await?,
            },
            Self::RadpostauthCleanup => Done {
                label: "RADIUS Auth Log Cleanup",
                result: cleanup::radpostauth(&state.pool).await?,
            },
            Self::ExternalTasks => Done {
                label: "External Task Processor",
                result: external_tasks::run(state).await?,
            },
            Self::VoucherStatus => Done {
                label: "Hotspot Voucher Sync",
                result: hotspot_status::job(state).await?,
            },
            Self::SessionSync => Done {
                label: "PPPoE Session Sync",
                result: pppoe_session_sync::run(state).await,
            },
            Self::HotspotSync => Done {
                label: "Hotspot Sync",
                result: hotspot_sync::run(state).await,
            },
            Self::TrackingCleanup => Done {
                label: "Tracking Cleanup",
                result: cleanup::location_pings(&state.pool).await?,
            },
        })
    }
}

struct Done {
    label: &'static str,
    result: Value,
}

fn refused(status: StatusCode, message: &str) -> (StatusCode, Json<Value>) {
    (status, Json(json!({ "success": false, "error": message })))
}

/// Compares the digests, so that the time taken says nothing about the secret.
fn same_secret(given: &str, expected: &str) -> bool {
    !given.is_empty()
        && !expected.is_empty()
        && Sha256::digest(given.as_bytes()) == Sha256::digest(expected.as_bytes())
}

pub async fn run(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let by_secret = state.cron_secret.as_ref().is_some_and(|secret| {
        let given = headers
            .get("x-cron-secret")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        same_secret(given, secret.expose_secret())
    });
    if !by_secret {
        // This route's refusal is `{ error }` alone.
        let denied = || ApiError::Rejected(StatusCode::UNAUTHORIZED, "Unauthorized".to_owned());
        match admin::admin_session(&state, &headers).await {
            Ok(admin) if admin.role == "SUPER_ADMIN" => {}
            Ok(_) | Err(ApiError::Unauthorized) => return Err(denied()),
            Err(error) => return Err(error),
        }
    }

    // A body that is not JSON counts as empty.
    let asked: Value = serde_json::from_slice(&body).unwrap_or_default();
    let job = match asked.get("type") {
        Some(Value::String(job)) if !job.is_empty() => job.clone(),
        None | Some(Value::Null | Value::Bool(false) | Value::String(_)) => {
            "pppoe_auto_isolir".to_owned()
        }
        Some(other) => other.to_string(),
    };
    if !known(&job) {
        return Ok(refused(
            StatusCode::BAD_REQUEST,
            &format!("Unknown job type: {job}"),
        ));
    }
    let Some(runner) = Job::parse(&job) else {
        return Ok(refused(
            StatusCode::NOT_IMPLEMENTED,
            &format!("Job {job} belum ada di backend Rust"),
        ));
    };
    if !state.cron_enabled || (runner.needs_router() && !state.router_access) {
        return Ok(refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "Cron belum diaktifkan di backend Rust",
        ));
    }

    // In its own task: a caller that gives up (the cron runner's own limit, a closed tab, a proxy) drops the
    // request, and that must not stop the job halfway through its customers.
    tokio::spawn(execute(state, job, runner, by_secret))
        .await
        .map_err(|error| {
            tracing::error!(%error, "cron job task failed");
            ApiError::Unsuccessful(INTERNAL)
        })?
}

async fn execute(
    state: Arc<AppState>,
    job: String,
    runner: Job,
    by_secret: bool,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    // The cron runner holds its own lock and writes its own history row.
    if by_secret {
        let result = runner.run(&state, false).await.map_err(failed)?;
        return Ok(completed(&result));
    }
    let Some(owner) = acquire(&state.pool, &job).await.map_err(failed)? else {
        return Ok(refused(
            StatusCode::CONFLICT,
            &format!("Job {job} is already running (lock held)"),
        ));
    };
    let outcome = recorded(&state, &job, runner, true).await;
    release(&state.pool, &job, &owner).await;
    Ok(completed(&outcome.map_err(failed)?))
}

fn failed(error: sqlx::Error) -> ApiError {
    tracing::error!(%error, "cron job failed");
    ApiError::Unsuccessful(INTERNAL)
}

/// One line for the admin's toast, so that a run that did nothing says so.
fn summarize(result: &Value) -> String {
    let mut parts = Vec::new();
    let number = |key: &str| result.get(key).filter(|v| v.is_number());
    if let (Some(sent), Some(total)) = (number("sent"), number("total")) {
        parts.push(format!("terkirim {sent} dari {total}"));
    }
    if let Some(errors) = result
        .get("errors")
        .and_then(Value::as_array)
        .filter(|e| !e.is_empty())
    {
        parts.push(format!("{} error", errors.len()));
    }
    if let Some(note) = result
        .get("note")
        .and_then(Value::as_str)
        .filter(|n| !n.is_empty())
    {
        parts.push(note.to_owned());
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(": {}", parts.join("; "))
    }
}

fn completed(done: &Done) -> (StatusCode, Json<Value>) {
    (
        StatusCode::OK,
        Json(json!({
            "success": true,
            "message": format!("{} completed{}", done.label, summarize(&done.result)),
            "result": done.result,
        })),
    )
}

/// A run by the scheduler: under the job's lock, with its history row. Jobs that are switched off here are left.
pub(crate) async fn scheduled(state: Arc<AppState>, job: &'static str) {
    let Some(runner) = Job::parse(job) else {
        return;
    };
    if runner.needs_router() && !state.router_access {
        return;
    }
    let owner = match acquire(&state.pool, job).await {
        Ok(Some(owner)) => owner,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(%error, job, "cron lock not taken");
            return;
        }
    };
    if let Err(error) = recorded(&state, job, runner, false).await {
        tracing::error!(%error, job, "scheduled job failed");
    }
    release(&state.pool, job, &owner).await;
}

/// A run with its `cron_history` row.
async fn recorded(
    state: &AppState,
    job: &str,
    runner: Job,
    manual: bool,
) -> Result<Done, sqlx::Error> {
    let started = now_ms();
    let interrupted = sqlx::query(
        "UPDATE cron_history SET status = 'error', completedAt = ?,
                error = 'Interrupted (process restarted before job finished)'
          WHERE jobType = ? AND status = 'running' AND startedAt < ?",
    )
    .bind(started)
    .bind(job)
    .bind(started - chrono::Duration::minutes(3))
    .execute(&state.pool)
    .await;
    if let Err(error) = interrupted {
        tracing::warn!(%error, job, "interrupted cron runs not closed");
    }
    let id = format!(
        "cron_{}_{}",
        Utc::now().timestamp_millis(),
        uuid::Uuid::new_v4()
            .simple()
            .to_string()
            .get(..7)
            .unwrap_or_default()
    );
    sqlx::query(
        "INSERT INTO cron_history (id, jobType, status, startedAt) VALUES (?, ?, 'running', ?)",
    )
    .bind(&id)
    .bind(job)
    .bind(started)
    .execute(&state.pool)
    .await?;
    let outcome = runner.run(state, manual).await;
    let ended = now_ms();
    let (status, result, error) = match &outcome {
        Ok(done) => (
            "success",
            Some(
                done.result
                    .to_string()
                    .chars()
                    .take(1000)
                    .collect::<String>(),
            ),
            None,
        ),
        Err(_) => ("error", None, Some("Job failed")),
    };
    sqlx::query(
        "UPDATE cron_history SET status = ?, completedAt = ?, duration = ?, result = ?, error = ? WHERE id = ?",
    )
    .bind(status)
    .bind(ended)
    .bind((ended - started).num_milliseconds())
    .bind(result)
    .bind(error)
    .bind(&id)
    .execute(&state.pool)
    .await?;
    outcome
}

/// `acquireCronLock`: the table both backends take their job locks from.
async fn acquire(pool: &MySqlPool, job: &str) -> Result<Option<String>, sqlx::Error> {
    let now = now_ms();
    sqlx::query("DELETE FROM cron_lock WHERE job_key = ? AND expires_at < ?")
        .bind(job)
        .bind(now)
        .execute(pool)
        .await?;
    let owner = uuid::Uuid::new_v4().to_string();
    let taken = sqlx::query(
        "INSERT INTO cron_lock (job_key, owner_token, acquired_at, expires_at) VALUES (?, ?, ?, ?)",
    )
    .bind(job)
    .bind(&owner)
    .bind(now)
    .bind(now + LOCK_TTL)
    .execute(pool)
    .await;
    match taken {
        Ok(_) => Ok(Some(owner)),
        Err(sqlx::Error::Database(error)) if error.is_unique_violation() => Ok(None),
        Err(error) => Err(error),
    }
}

async fn release(pool: &MySqlPool, job: &str, owner: &str) {
    let released = sqlx::query("DELETE FROM cron_lock WHERE job_key = ? AND owner_token = ?")
        .bind(job)
        .bind(owner)
        .execute(pool)
        .await;
    if let Err(error) = released {
        tracing::warn!(%error, job, "cron lock not released; it expires by itself");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_job_or_secret_never_matches() {
        assert!(!known(""));
        assert!(known("auto_stop"));
        assert!(!same_secret("", ""));
        assert!(!same_secret("a", ""));
        assert!(same_secret("a", "a"));
    }
}

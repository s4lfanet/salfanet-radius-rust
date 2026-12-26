//! QRIS Mandiri payments an admin confirms: an unmatched notification (`POST
//! /api/payment-gateway/qris-mandiri/unmatched/{id}`) and the simulation (`POST /api/payment/qris-test`). Both settle
//! through the same path as a gateway callback.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::NaiveDateTime;
use serde_json::{Value, json};
use sqlx::{Row, mysql::MySqlRow};

use crate::{
    AppState, admin::require_admin, collector::iso, collector_pay::text, collector_setoran::now_ms,
    error::ApiError, gateway_callback::Callback, payment_webhook::settle_order,
    webhook_balance::Failure,
};

const PERMISSION: [&str; 1] = ["settings.payment"];

fn answer(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn refused(status: StatusCode, message: &str) -> Response {
    answer(status, json!({ "error": message }))
}

fn done() -> Response {
    Json(json!({ "success": true })).into_response()
}

/// A waiting QR.
pub(crate) struct Pending {
    pub(crate) id: String,
    pub(crate) order_id: String,
    pub(crate) invoice_id: Option<String>,
    pub(crate) base: i32,
    pub(crate) unique: i32,
    status: String,
    expires: NaiveDateTime,
    paid: Option<NaiveDateTime>,
}

pub(crate) const PENDING: &str =
    "SELECT id, orderId, invoiceId, baseAmount, uniqueAmount, status, expiresAt, paidAt
  FROM qris_pending WHERE ";

impl Pending {
    pub(crate) fn read(row: &MySqlRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: row.try_get("id")?,
            order_id: row.try_get("orderId")?,
            invoice_id: row.try_get("invoiceId")?,
            base: row.try_get("baseAmount")?,
            unique: row.try_get("uniqueAmount")?,
            status: row.try_get("status")?,
            expires: row.try_get("expiresAt")?,
            paid: row.try_get("paidAt")?,
        })
    }
}

async fn pending_by(
    state: &AppState,
    column: &'static str,
    value: &str,
) -> Result<Option<Pending>, sqlx::Error> {
    // `column` is one of this module's own names, never the request's.
    sqlx::query(sqlx::AssertSqlSafe(format!("{PENDING}{column} = ?")))
        .bind(value)
        .fetch_optional(&state.pool)
        .await?
        .as_ref()
        .map(Pending::read)
        .transpose()
}

/// Marks a waiting QR paid. `false` when someone else did it first.
pub(crate) async fn claim(
    state: &AppState,
    id: &str,
    source: &str,
    now: NaiveDateTime,
) -> Result<bool, sqlx::Error> {
    let claimed = sqlx::query(
        "UPDATE qris_pending SET status = 'paid', sourceApp = ?, paidAt = ?, updatedAt = ?
          WHERE id = ? AND status = 'pending'",
    )
    .bind(source)
    .bind(now)
    .bind(now)
    .bind(id)
    .execute(&state.pool)
    .await?;
    Ok(claimed.rows_affected() > 0)
}

pub(crate) async fn settle(
    state: &AppState,
    pending: &Pending,
    payment_type: &str,
    paid_at: NaiveDateTime,
) -> Result<(), Failure> {
    let callback = Callback::qris_own(
        pending.order_id.clone(),
        payment_type,
        pending.id.clone(),
        i64::from(pending.base),
        paid_at.and_utc(),
    );
    settle_order(state, &callback, Some(i64::from(pending.base))).await
}

/// What an admin may read of a settlement that failed: never a database error.
pub(crate) fn reason(failure: &Failure) -> String {
    match failure {
        Failure::Database(_) => "Unknown error".to_owned(),
        other => other.to_string(),
    }
}

pub async fn handle_unmatched(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    let (admin, _) = require_admin(&state, &headers, &PERMISSION).await?;
    let body = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
    Ok(match act(&state, &admin.id, &id, &body).await {
        Ok(response) => response,
        Err(failure) => {
            tracing::error!(%failure, "QRIS unmatched action error");
            refused(StatusCode::INTERNAL_SERVER_ERROR, "Gagal memproses")
        }
    })
}

/// Closes a notification that is still open.
async fn close(state: &AppState, id: &str, status: &str, note: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE webhook_logs SET status = ?, success = ?, errorMessage = ?
          WHERE id = ? AND status IN ('unmatched', 'ambiguous', 'error')",
    )
    .bind(status)
    .bind(status == "resolved")
    .bind(note)
    .bind(id)
    .execute(&state.pool)
    .await?;
    Ok(())
}

async fn act(state: &AppState, admin: &str, id: &str, body: &Value) -> Result<Response, Failure> {
    let log = sqlx::query("SELECT gateway, status, orderId, amount FROM webhook_logs WHERE id = ?")
        .bind(id)
        .fetch_optional(&state.pool)
        .await?;
    let open = match &log {
        Some(log) => {
            let status = text(log, "status").unwrap_or_default();
            (text(log, "gateway").as_deref() == Some("qris_own")
                && ["unmatched", "ambiguous", "error"].contains(&status.as_str()))
            .then_some((log, status))
        }
        None => None,
    };
    let Some((log, status)) = open else {
        return Ok(refused(
            StatusCode::NOT_FOUND,
            "Notifikasi tidak ditemukan atau sudah ditangani",
        ));
    };
    let by = format!("oleh admin {admin}");
    let not_found = || refused(StatusCode::NOT_FOUND, "Pesanan QRIS tidak ditemukan");
    let taken = || refused(StatusCode::CONFLICT, "Pesanan QRIS ini sudah dibayar");

    match body.get("action").and_then(Value::as_str) {
        Some("dismiss") => {
            close(state, id, "dismissed", &format!("Diabaikan {by}")).await?;
            Ok(done())
        }
        Some("retry") => {
            if status != "error" {
                return Ok(refused(
                    StatusCode::BAD_REQUEST,
                    "Hanya untuk pembayaran yang gagal diproses",
                ));
            }
            let order = text(log, "orderId").unwrap_or_default();
            let Some(pending) = pending_by(state, "orderId", &order).await? else {
                return Ok(not_found());
            };
            let paid_at = pending.paid.unwrap_or_else(now_ms);
            settle(state, &pending, "manual_retry", paid_at).await?;
            close(state, id, "resolved", &format!("Diproses ulang {by}")).await?;
            Ok(done())
        }
        Some("settle") => {
            if status == "error" {
                return Ok(refused(
                    StatusCode::BAD_REQUEST,
                    "Gunakan Proses ulang untuk pembayaran yang gagal",
                ));
            }
            let chosen = body
                .get("pendingId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let pending = match chosen {
                "" => None,
                chosen => pending_by(state, "id", chosen).await?,
            };
            let Some(pending) = pending else {
                return Ok(not_found());
            };
            if pending.status != "pending" {
                return Ok(taken());
            }
            if log.try_get::<Option<i32>, _>("amount")? != Some(pending.unique) {
                return Ok(refused(
                    StatusCode::BAD_REQUEST,
                    "Nominal notifikasi tidak sama dengan nominal QR pesanan ini",
                ));
            }
            // Claim first so two admins cannot settle the same QR twice.
            let now = now_ms();
            if !claim(state, &pending.id, "manual", now).await? {
                return Ok(taken());
            }
            if let Err(failure) = settle(state, &pending, "manual_reconcile", now).await {
                // The notification stays open, so it can be tried again.
                tracing::error!(%failure, order = pending.order_id, "QRIS settlement failed");
                sqlx::query(
                    "UPDATE webhook_logs SET status = 'error', orderId = ?, errorMessage = ? WHERE id = ?",
                )
                .bind(&pending.order_id)
                .bind(reason(&failure))
                .bind(id)
                .execute(&state.pool)
                .await?;
                return Ok(refused(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Gagal memproses pembayaran; bisa dicoba lagi lewat Proses ulang",
                ));
            }
            let note = format!("Dicocokkan manual ke {} {by}", pending.order_id);
            close(state, id, "resolved", &note).await?;
            Ok(done())
        }
        _ => Ok(refused(StatusCode::BAD_REQUEST, "Aksi tidak dikenal")),
    }
}

pub async fn simulate(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require_admin(&state, &headers, &PERMISSION).await?;
    Ok(match simulated(&state, &bytes).await {
        Ok(response) => response,
        Err(failure) => {
            tracing::error!(%failure, "QRIS simulation failed");
            simulation_failed(&reason(&failure))
        }
    })
}

fn simulation_failed(details: &str) -> Response {
    answer(
        StatusCode::INTERNAL_SERVER_ERROR,
        json!({ "error": "Failed to simulate QRIS payment", "details": details }),
    )
}

async fn simulated(state: &AppState, bytes: &[u8]) -> Result<Response, Failure> {
    let Ok(Value::Object(body)) = serde_json::from_slice::<Value>(bytes) else {
        return Ok(simulation_failed("Unknown error"));
    };
    let order = body
        .get("orderId")
        .and_then(Value::as_str)
        .filter(|o| !o.is_empty());
    let amount = body
        .get("uniqueAmount")
        .and_then(Value::as_i64)
        .filter(|a| *a > 0);
    let found = match (order, amount) {
        (Some(order), _) => {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "{PENDING}status = 'pending' AND orderId = ?"
            )))
            .bind(order)
            .fetch_optional(&state.pool)
            .await?
        }
        (None, Some(amount)) => {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "{PENDING}status = 'pending' AND uniqueAmount = ? LIMIT 1"
            )))
            .bind(amount)
            .fetch_optional(&state.pool)
            .await?
        }
        (None, None) => {
            return Ok(refused(
                StatusCode::BAD_REQUEST,
                "orderId atau uniqueAmount wajib diisi",
            ));
        }
    };
    let Some(pending) = found.as_ref().map(Pending::read).transpose()? else {
        return Ok(answer(
            StatusCode::NOT_FOUND,
            json!({ "success": false, "error": "Tidak ada QRIS pending yang cocok. Pastikan invoice belum expired." }),
        ));
    };
    let now = now_ms();
    if now > pending.expires {
        return Ok(answer(
            StatusCode::BAD_REQUEST,
            json!({ "success": false, "error": "QRIS pending sudah expired", "expiredAt": iso(Some(pending.expires)) }),
        ));
    }
    let source = match body.get("sourceApp") {
        Some(Value::String(source)) if !source.is_empty() => source,
        _ => "test.simulation",
    };
    if !claim(state, &pending.id, source, now).await? {
        return Ok(Json(json!({
            "success": true,
            "message": "Sudah diproses sebelumnya",
            "invoiceId": pending.invoice_id,
        }))
        .into_response());
    }
    settle(state, &pending, "simulation", now).await?;
    Ok(Json(json!({
        "success": true,
        "message": "Simulasi pembayaran QRIS berhasil",
        "invoiceId": pending.invoice_id,
        "amount": pending.unique,
        "paidAt": iso(Some(now)),
    }))
    .into_response())
}

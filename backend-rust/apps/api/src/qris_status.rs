//! `GET /api/payment/qris-status`: what the pay page polls. Public, as in legacy.

use std::sync::Arc;

use axum::{
    Json,
    extract::{RawQuery, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use sqlx::Row;

use crate::{
    AppState,
    collector::iso,
    collector_pay::{text, when},
    collector_setoran::now_ms,
    qr_image,
    query::Params,
};

fn refused(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

pub async fn status(State(state): State<Arc<AppState>>, RawQuery(raw): RawQuery) -> Response {
    let params = Params::parse(raw.as_deref());
    let (column, value) = match (params.non_empty("orderId"), params.non_empty("invoiceId")) {
        (Some(order), _) => ("orderId", order),
        (None, Some(invoice)) => ("invoiceId", invoice),
        (None, None) => {
            return refused(
                StatusCode::BAD_REQUEST,
                "orderId atau invoiceId wajib diisi",
            );
        }
    };
    match found(&state, column, &value).await {
        Ok(Some(body)) => Json(body).into_response(),
        Ok(None) => refused(StatusCode::NOT_FOUND, "QRIS pending not found"),
        Err(error) => {
            tracing::error!(%error, "QRIS status not read");
            refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to check QRIS status",
            )
        }
    }
}

async fn found(
    state: &AppState,
    column: &'static str,
    value: &str,
) -> Result<Option<Value>, sqlx::Error> {
    // `column` is one of the two names above, never the request's.
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT invoiceId, orderId, baseAmount, uniqueAmount, qrString, status, expiresAt, paidAt, sourceApp
           FROM qris_pending WHERE {column} = ? ORDER BY createdAt DESC LIMIT 1"
    )))
    .bind(value)
    .fetch_optional(&state.pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let status: String = row.try_get("status")?;
    let expires = when(&row, "expiresAt");
    let waiting = status == "pending";
    let payable = waiting && expires.is_some_and(|at| at > now_ms());
    // The image is drawn here, so the payment payload goes to no third-party service.
    let code = payable.then(|| text(&row, "qrString")).flatten();
    let image = match &code {
        Some(code) => Some(
            qr_image::data_url(code)
                .ok_or_else(|| sqlx::Error::Decode("QR code not drawn".into()))?,
        ),
        None => None,
    };
    Ok(Some(json!({
        "success": true,
        "status": if waiting && !payable { "expired" } else { &status },
        "qrString": code,
        "qrImage": image,
        "invoiceId": text(&row, "invoiceId"),
        "orderId": text(&row, "orderId"),
        "baseAmount": row.try_get::<i32, _>("baseAmount")?,
        "uniqueAmount": row.try_get::<i32, _>("uniqueAmount")?,
        "expiresAt": iso(expires),
        "paidAt": iso(when(&row, "paidAt")),
        "sourceApp": text(&row, "sourceApp"),
    })))
}

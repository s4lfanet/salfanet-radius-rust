//! Payment gateway admin routes.

use std::sync::Arc;

use axum::{Json, extract::State, http::HeaderMap};
use salfanet_domain::qris;
use serde_json::Value;

use crate::{AppState, admin::require, error::ApiError};

const FAILED: &str = "Gagal memuat notifikasi QRIS";

/// `GET /api/payment-gateway/qris-mandiri/unmatched`
pub async fn qris_unmatched(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["settings.payment"]).await?;
    match qris::unmatched(&state.pool).await {
        Ok(Ok(body)) => Ok(Json(body)),
        Ok(Err(())) => Err(ApiError::Failed(FAILED)),
        Err(error) => {
            tracing::error!(%error, "qris unmatched failed");
            Err(ApiError::Failed(FAILED))
        }
    }
}

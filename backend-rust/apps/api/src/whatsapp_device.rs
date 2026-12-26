//! `GET /api/whatsapp/providers/{id}/qr` and `POST .../restart`: linking a device to a gateway. Nothing is contacted
//! without `RUST_WHATSAPP_ENABLED=true`.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use salfanet_integrations::whatsapp::{Provider, Qr};
use serde_json::{Value, json};
use sqlx::Row;

use crate::{AppState, admin::require, error::ApiError, whatsapp::provider_of};

const DISABLED: &str = "Pengiriman WhatsApp belum diaktifkan di backend ini. Hubungi admin.";

fn reply(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn problem(status: StatusCode, message: &str) -> Response {
    reply(status, json!({ "error": message }))
}

/// The provider and whether it is active.
async fn find(
    state: &AppState,
    id: &str,
    failure: &str,
) -> Result<(Provider, bool), Box<Response>> {
    let row = sqlx::query(
        "SELECT name, type, apiKey, apiUrl, senderNumber, templateName, templateLang, isActive
           FROM whatsapp_providers WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await;
    match row {
        Ok(Some(row)) => Ok((
            provider_of(&row),
            row.try_get::<bool, _>("isActive").unwrap_or(false),
        )),
        Ok(None) => Err(Box::new(problem(
            StatusCode::NOT_FOUND,
            "Provider not found",
        ))),
        Err(error) => {
            tracing::error!(%error, "could not read a WhatsApp provider");
            Err(Box::new(problem(
                StatusCode::INTERNAL_SERVER_ERROR,
                failure,
            )))
        }
    }
}

pub async fn qr(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["whatsapp.providers"]).await?;
    let (provider, active) = match find(&state, &id, "Failed to fetch QR code").await {
        Ok(found) => found,
        Err(response) => return Ok(*response),
    };
    if !active {
        return Ok(problem(StatusCode::BAD_REQUEST, "Provider is not active"));
    }
    let Some(client) = state.whatsapp.as_ref() else {
        return Ok(problem(StatusCode::SERVICE_UNAVAILABLE, DISABLED));
    };
    Ok(match client.qr(&provider).await {
        Ok(Qr::Png(image)) => ([(header::CONTENT_TYPE, "image/png")], image).into_response(),
        Ok(Qr::Json(status, body)) => reply(
            StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            body,
        ),
        Err(details) => reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": "Failed to fetch QR code from provider", "details": details }),
        ),
    })
}

pub async fn restart(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["whatsapp.providers"]).await?;
    let (provider, _) = match find(&state, &id, "Failed to restart session").await {
        Ok(found) => found,
        Err(response) => return Ok(*response),
    };
    if !matches!(provider.kind.as_str(), "waha" | "gowa" | "baileys") {
        return Ok(problem(
            StatusCode::BAD_REQUEST,
            "Restart only supported for WAHA, GOWA, and Baileys providers",
        ));
    }
    if state.whatsapp.is_none() {
        return Ok(problem(StatusCode::SERVICE_UNAVAILABLE, DISABLED));
    }
    let task = state.clone();
    // On its own task, so that a client that hangs up does not leave the session logged out.
    let done = tokio::spawn(async move {
        match task.whatsapp.as_ref() {
            Some(client) => Some(client.restart(&provider).await),
            None => None,
        }
    })
    .await;
    Ok(match done {
        Ok(Some(Ok(()))) => reply(
            StatusCode::OK,
            json!({ "success": true, "message": "Session restarted successfully. Please scan QR code." }),
        ),
        Ok(Some(Err(details))) => reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": "Failed to restart session", "details": details }),
        ),
        _ => problem(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to restart session",
        ),
    })
}

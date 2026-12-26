//! `POST /api/whatsapp/send`, `POST /api/whatsapp/providers/{id}/test` and `GET .../status`: the routes of the
//! WhatsApp pages that reach a gateway. Nothing is contacted without `RUST_WHATSAPP_ENABLED=true`.
//!
//! Meant to differ from the legacy routes: a phone or message that is not text is refused, and the certificate of
//! an `mpwa` gateway is checked.

use std::{net::SocketAddr, sync::Arc};

use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, Path, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use chrono::{Datelike, NaiveDateTime, Utc};
use salfanet_domain::period::CompanyClock;
use salfanet_integrations::whatsapp::Tested;
use serde_json::{Map, Value, json};
use sqlx::MySqlPool;

use crate::{
    AppState,
    admin::require,
    collector_setoran::now_ms,
    error::ApiError,
    qris_settings::truthy,
    rate_limit::{self, Preset},
    whatsapp::{provider_of, send_reported},
};

const LIMIT: Preset = Preset {
    max: 20,
    window_ms: 60_000,
};
const DISABLED: &str = "Pengiriman WhatsApp belum diaktifkan di backend ini. Hubungi admin.";

fn reply(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn refused(status: StatusCode, message: &str) -> Response {
    reply(status, json!({ "success": false, "error": message }))
}

pub async fn send(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["whatsapp.send"]).await?;
    if state.limiter.limited(
        &headers,
        Some(peer.ip()),
        uri.path(),
        LIMIT,
        rate_limit::now_ms(),
    ) {
        return Ok(refused(
            StatusCode::TOO_MANY_REQUESTS,
            "Rate limit exceeded. Max 20 messages/minute.",
        ));
    }
    let failed = || refused(StatusCode::INTERNAL_SERVER_ERROR, "Failed to send message");
    let Some(body) = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(|b| !b.is_null())
    else {
        return Ok(failed());
    };
    if !truthy(body.get("phone")) || !truthy(body.get("message")) {
        return Ok(refused(
            StatusCode::BAD_REQUEST,
            "Phone and message are required",
        ));
    }
    let word = |name: &str| body.get(name).and_then(Value::as_str).map(str::to_owned);
    let (Some(phone), Some(message)) = (word("phone"), word("message")) else {
        return Ok(failed());
    };
    if state.whatsapp.is_none() {
        return Ok(refused(StatusCode::SERVICE_UNAVAILABLE, DISABLED));
    }
    let task = state.clone();
    // On its own task, so that a client that hangs up does not stop a message halfway.
    let sent = tokio::spawn(async move {
        match task.whatsapp.as_ref() {
            Some(client) => Some(send_reported(&task.pool, client, &phone, &message).await),
            None => None,
        }
    })
    .await;
    Ok(match sent {
        Ok(Some(Ok(sent))) => reply(
            StatusCode::OK,
            json!({ "success": true, "provider": sent.provider, "attempts": sent.attempts, "response": sent.response }),
        ),
        Ok(Some(Err(failure))) if failure.attempts.is_empty() => {
            refused(StatusCode::INTERNAL_SERVER_ERROR, &failure.message)
        }
        Ok(Some(Err(failure))) => {
            // Each provider and why it failed.
            let details = failure
                .attempts
                .iter()
                .map(|a| {
                    let word = |name: &str| a[name].as_str().unwrap_or_default();
                    let error = Some(word("error")).filter(|e| !e.is_empty());
                    format!(
                        "{} ({}): {}",
                        word("provider"),
                        word("type"),
                        error.unwrap_or("unknown error")
                    )
                })
                .collect::<Vec<_>>()
                .join(" | ");
            reply(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({ "success": false, "error": details, "detail": failure.message, "attempts": failure.attempts }),
            )
        }
        _ => failed(),
    })
}

/// `POST /api/whatsapp/providers/{id}/test`: a fixed message through one provider, active or not.
pub async fn test(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["whatsapp.providers"]).await?;
    let failed = || refused(StatusCode::INTERNAL_SERVER_ERROR, "Failed to test provider");
    let Some(body) = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(|b| !b.is_null())
    else {
        return Ok(failed());
    };
    if !truthy(body.get("phone")) {
        return Ok(refused(StatusCode::BAD_REQUEST, "Phone number required"));
    }
    let Some(phone) = body.get("phone").and_then(Value::as_str).map(str::to_owned) else {
        return Ok(failed());
    };
    let row = sqlx::query(
        "SELECT name, type, apiKey, apiUrl, senderNumber, templateName, templateLang
           FROM whatsapp_providers WHERE id = ?",
    )
    .bind(&id)
    .fetch_optional(&state.pool)
    .await;
    let provider = match row {
        Ok(Some(row)) => provider_of(&row),
        Ok(None) => return Ok(refused(StatusCode::NOT_FOUND, "Provider not found")),
        Err(error) => {
            tracing::error!(%error, "could not read a WhatsApp provider");
            return Ok(failed());
        }
    };
    if state.whatsapp.is_none() {
        return Ok(refused(StatusCode::SERVICE_UNAVAILABLE, DISABLED));
    }
    let clock = match CompanyClock::load(&state.pool, state.fallback_timezone).await {
        Ok(clock) => clock,
        Err(error) => {
            tracing::error!(%error, "could not read the company timezone");
            return Ok(failed());
        }
    };
    let message = test_message(&provider.name, &provider.kind, clock.local(Utc::now()));
    let task = state.clone();
    // On its own task, so that a client that hangs up does not stop a message halfway.
    let tested = tokio::spawn(async move {
        let client = task.whatsapp.as_ref()?;
        let tested = client.test(&provider, &phone, &message).await;
        record(&task.pool, &provider.name, &phone, &message, &tested).await;
        Some((provider, tested))
    })
    .await;
    let Ok(Some((provider, tested))) = tested else {
        return Ok(failed());
    };
    let mut answer = Map::new();
    answer.insert("success".to_owned(), json!(tested.success));
    answer.insert("error".to_owned(), json!(tested.error));
    if let Some(response) = tested.response {
        answer.insert("response".to_owned(), response);
    }
    answer.insert(
        "provider".to_owned(),
        json!({ "id": id, "name": provider.name, "type": provider.kind }),
    );
    Ok(reply(StatusCode::OK, Value::Object(answer)))
}

fn test_message(name: &str, kind: &str, now: NaiveDateTime) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "Mei", "Jun", "Jul", "Agt", "Sep", "Okt", "Nov", "Des",
    ];
    let month = MONTHS.get(now.month0() as usize).copied().unwrap_or("");
    format!(
        "🧪 *Test Message from SALFANET RADIUS*\n\nThis is a test message from WhatsApp Provider: *{name}*\n\nProvider Type: {}\nTest Time: {:02} {month} {} {}\n\nIf you receive this message, the provider is working correctly! ✅",
        kind.to_uppercase(),
        now.day(),
        now.year(),
        now.format("%H:%M"),
    )
}

/// A row that cannot be written never changes the answer.
async fn record(pool: &MySqlPool, name: &str, phone: &str, message: &str, tested: &Tested) {
    let mut response = Map::new();
    response.insert("provider".to_owned(), json!(name));
    if let Some(data) = &tested.response {
        response.insert("responseData".to_owned(), data.clone());
    }
    response.insert("errorMessage".to_owned(), json!(tested.error));
    let stored = sqlx::query(
        "INSERT INTO whatsapp_history (id, phone, message, status, response, sentAt)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(phone)
    .bind(message)
    .bind(if tested.success { "sent" } else { "failed" })
    .bind(Value::Object(response).to_string())
    .bind(now_ms())
    .execute(pool)
    .await;
    if let Err(error) = stored {
        tracing::warn!(%error, "could not store the WhatsApp history row");
    }
}

pub async fn status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["whatsapp.providers"]).await?;
    let row = sqlx::query(
        "SELECT name, type, apiKey, apiUrl, senderNumber, templateName, templateLang
           FROM whatsapp_providers WHERE id = ?",
    )
    .bind(&id)
    .fetch_optional(&state.pool)
    .await;
    let problem = |status, message: &str| reply(status, json!({ "error": message }));
    Ok(match row {
        Err(error) => {
            tracing::error!(%error, "could not read a WhatsApp provider");
            problem(StatusCode::INTERNAL_SERVER_ERROR, "Failed to check status")
        }
        Ok(None) => problem(StatusCode::NOT_FOUND, "Provider not found"),
        Ok(Some(row)) => match state.whatsapp.as_ref() {
            Some(client) => reply(StatusCode::OK, client.status(&provider_of(&row)).await),
            None => problem(StatusCode::SERVICE_UNAVAILABLE, DISABLED),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_test_message_carries_the_company_time() {
        let now = chrono::NaiveDate::from_ymd_opt(2026, 8, 5)
            .and_then(|d| d.and_hms_opt(7, 3, 59))
            .unwrap_or_default();
        let message = test_message("Utama", "mpwa", now);
        assert!(message.contains("Provider: *Utama*\n\nProvider Type: MPWA\n"));
        assert!(message.contains("Test Time: 05 Agt 2026 07:03\n"));
    }
}

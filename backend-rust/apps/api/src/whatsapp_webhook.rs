//! `/api/whatsapp/webhook`: messages that a gateway passes on. Open, as in the legacy backend: the gateways send no
//! credential. A POST is always answered 200, so that a gateway does not switch the webhook off.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{RawQuery, State},
    http::header,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use crate::{AppState, collector_setoran::now_ms, qris_settings::truthy, query::Params};

struct Incoming<'a> {
    from: &'a str,
    message: &'a str,
    kind: &'static str,
    name: &'static str,
}

pub async fn receive(State(state): State<Arc<AppState>>, bytes: Bytes) -> Response {
    let received = Json(json!({ "received": true })).into_response();
    let Ok(body) = serde_json::from_slice::<Value>(&bytes) else {
        return received;
    };
    let Some(incoming) = read(&body) else {
        return received;
    };
    let random = uuid::Uuid::new_v4().simple().to_string();
    let id = format!(
        "in_{}_{}",
        chrono::Utc::now().timestamp_millis(),
        random.get(..6).unwrap_or_default()
    );
    let stored = sqlx::query(
        "INSERT INTO whatsapp_history (id, phone, message, status, response, providerName, providerType, sentAt)
         VALUES (?, ?, ?, 'incoming', ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(incoming.from)
    .bind(incoming.message)
    .bind(json!({ "raw": body }).to_string())
    .bind(incoming.name)
    .bind(incoming.kind)
    .bind(now_ms())
    .execute(&state.pool)
    .await;
    if let Err(error) = stored {
        tracing::warn!(%error, "could not store an incoming WhatsApp message");
    }
    received
}

/// The first of the fields that holds something, as `a || b || ''`; `None` when that is not text.
fn first<'a>(values: [Option<&'a Value>; 2]) -> Option<&'a str> {
    match values.into_iter().flatten().find(|v| truthy(Some(v))) {
        Some(value) => value.as_str(),
        None => Some(""),
    }
}

/// The gateway is told apart by the shape of what it sends. `None` for a shape that is not known, and for a sender
/// or text that is not text, which the legacy database layer refuses.
fn read(body: &Value) -> Option<Incoming<'_>> {
    let has = |name: &str| truthy(body.get(name));
    let (kind, name, from, message) = if has("user_code") || has("device_id") {
        if !has("from") && !has("sender") {
            return None;
        }
        let from = first([body.get("from"), body.get("sender")]);
        let message = first([body.get("message"), body.get("text")]);
        ("kirimi", "Kirimi.id", from, message)
    } else if has("deviceId") || has("pushName") {
        if !has("phone") {
            return None;
        }
        let from = first([body.get("phone"), None]);
        ("wablas", "Wablas", from, first([body.get("message"), None]))
    } else if has("device") && has("sender") {
        let from = first([body.get("sender"), None]);
        ("fonnte", "Fonnte", from, first([body.get("message"), None]))
    } else if has("session") && has("payload") {
        let payload = &body["payload"];
        let from = first([payload.get("from"), payload["id"].get("remote")]);
        ("waha", "WAHA", from, first([payload.get("body"), None]))
    } else {
        return None;
    };
    Some(Incoming {
        from: from?,
        message: message?,
        kind,
        name,
    })
}

/// Some gateways ask with a GET first and expect their challenge back.
pub async fn verify(RawQuery(query): RawQuery) -> Response {
    let params = Params::parse(query.as_deref());
    match params
        .non_empty("challenge")
        .or_else(|| params.non_empty("hub.challenge"))
    {
        Some(challenge) => (
            [(header::CONTENT_TYPE, "text/plain;charset=UTF-8")],
            challenge.to_owned(),
        )
            .into_response(),
        None => {
            Json(json!({ "status": "ok", "endpoint": "/api/whatsapp/webhook" })).into_response()
        }
    }
}
